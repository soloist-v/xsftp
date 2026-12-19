use serde::{Deserialize, Serialize};

pub const LOCAL_SESSION_ID: &str = "00000000-0000-0000-0000-000000000001";

pub const PROTOCOL_LOCAL: &str = "local";
pub const PROTOCOL_FTP: &str = "ftp";
pub const PROTOCOL_SFTP: &str = "sftp";

pub const AUTH_NONE: &str = "none";
pub const AUTH_PASSWORD: &str = "password";
pub const AUTH_PRIVATE_KEY: &str = "private_key";

pub const TAB_BROWSER: &str = "browser";
pub const TAB_SESSIONS: &str = "sessions";
pub const TAB_SETTINGS: &str = "settings";
/// A remote shell. Never saved: a connection cannot be resumed after a restart.
pub const TAB_TERMINAL: &str = "terminal";

pub const TASK_QUEUED: &str = "queued";
pub const TASK_RUNNING: &str = "running";
pub const TASK_PAUSED: &str = "paused";
pub const TASK_COMPLETED: &str = "completed";
pub const TASK_FAILED: &str = "failed";
pub const TASK_CANCELLED: &str = "cancelled";
/// A task is waiting for the user to answer a question (see `Prompt`).
pub const TASK_AWAITING: &str = "awaiting";
/// What `TASK_AWAITING` was called in older databases.
pub const TASK_AWAITING_LEGACY: &str = "conflict";
pub const TASK_SKIPPED: &str = "skipped";

/// A task that will not run again by itself: done, failed, cancelled or skipped.
/// "Clear list" removes exactly these; queued, running, paused and waiting tasks stay.
pub fn task_is_finished(status: &str) -> bool {
    matches!(status, TASK_COMPLETED | TASK_FAILED | TASK_CANCELLED | TASK_SKIPPED)
}

pub const OP_COPY: &str = "copy";
pub const OP_MOVE: &str = "move";
pub const OP_OVERWRITE: &str = "overwrite";
pub const OP_DELETE: &str = "delete";
pub const OP_COMPRESS: &str = "compress";
pub const OP_EXTRACT: &str = "extract";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostKeyInfo {
    pub host: String,
    pub port: u16,
    pub key_type: String,
    pub fingerprint: String,
    pub public_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub auth_kind: String,
    pub key_path: Option<String>,
    pub keyring_id: Option<String>,
    pub secret_blob: Option<String>,
    pub ftp_passive: bool,
    pub ftp_explicit_tls: bool,
    pub home_dir: String,
}

impl Session {
    pub fn is_local(&self) -> bool {
        self.protocol == PROTOCOL_LOCAL
    }

    pub fn endpoint(&self) -> String {
        match (self.host.as_deref(), self.port) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_string(),
            _ => self.name.clone(),
        }
    }

    fn effective_port(&self) -> Option<u16> {
        self.port.or(match self.protocol.as_str() {
            PROTOCOL_SFTP => Some(22),
            PROTOCOL_FTP => Some(21),
            _ => None,
        })
    }

    /// The connection address, including the protocol's default port when omitted.
    pub fn host_port(&self) -> Option<String> {
        if self.is_local() {
            return None;
        }
        let host = self.host.as_deref()?.trim();
        if host.is_empty() {
            return None;
        }
        let port = self.effective_port()?;
        Some(if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        })
    }

    pub fn has_saved_password(&self) -> bool {
        !self.is_local() && self.auth_kind == AUTH_PASSWORD
            && (self.keyring_id.is_some() || self.secret_blob.is_some())
    }

    /// True when both sessions reach the same file system: the same session,
    /// two local ones, or the same user on the same host and port. This permits
    /// rename-based moves and identifies aliases before copying file data.
    pub fn same_endpoint(&self, other: &Session) -> bool {
        if self.id == other.id {
            return true;
        }
        if self.protocol != other.protocol {
            return false;
        }
        if self.is_local() {
            return true;
        }
        let host = |session: &Session| {
            session
                .host
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| value.to_ascii_lowercase())
        };
        let user = |session: &Session| {
            session
                .username
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        host(self).is_some() && host(self) == host(other) && self.effective_port() == other.effective_port() && user(self) == user(other)
    }
}

/// One step in the session list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveDirection {
    Up,
    Down,
}

/// Puts the local session first and keeps every other session in its given order.
pub fn local_first(sessions: &mut [Session]) {
    sessions.sort_by_key(|session| session.id != LOCAL_SESSION_ID);
}

/// Session ids after moving `id` one step, or `None` when nothing would change:
/// the id is unknown, it is the local session (always first), or it already sits
/// at the edge of the list or right below the local session.
/// `ids` is the current order, local session first.
pub fn moved_order(ids: &[String], id: &str, direction: MoveDirection) -> Option<Vec<String>> {
    if id == LOCAL_SESSION_ID {
        return None;
    }
    let index = ids.iter().position(|candidate| candidate == id)?;
    let neighbour = match direction {
        MoveDirection::Up => index.checked_sub(1)?,
        MoveDirection::Down => index.checked_add(1).filter(|next| *next < ids.len())?,
    };
    if ids[neighbour] == LOCAL_SESSION_ID {
        return None;
    }
    let mut order = ids.to_vec();
    order.swap(index, neighbour);
    Some(order)
}

#[derive(Clone, Debug)]
pub struct NewSession {
    pub name: String,
    pub protocol: String,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub auth_kind: String,
    pub key_path: Option<String>,
    pub secret: Option<String>,
    pub ftp_passive: bool,
    pub ftp_explicit_tls: bool,
    pub home_dir: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileStat {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: Option<String>,
    pub accessed: Option<String>,
    pub protocol: String,
    pub mode: Option<u32>,
    pub owner: Option<String>,
    pub group: Option<String>,
}

/// Id of the built-in theme every new installation starts with.
pub const DEFAULT_THEME_ID: &str = "dark";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ThemeTokens {
    pub bg: String,
    pub surface: String,
    pub text: String,
    pub muted: String,
    pub accent: String,
    pub border: String,
    pub danger: String,
    pub titlebar: String,
    pub hover: String,
    pub selection: String,
    pub taskbar: String,
}

impl ThemeTokens {
    pub fn light() -> Self {
        Self {
            bg: "#f3f4f6".into(),
            surface: "#ffffff".into(),
            text: "#1f2933".into(),
            muted: "#627084".into(),
            accent: "#1d4ed8".into(),
            border: "#e2e6ee".into(),
            danger: "#c2410c".into(),
            titlebar: "#e7ebf2".into(),
            hover: "#eef2f7".into(),
            selection: "#dbe7ff".into(),
            taskbar: "#f8fafc".into(),
        }
    }

    pub fn dark() -> Self {
        Self {
            bg: "#1b1e24".into(),
            surface: "#242830".into(),
            text: "#e7ebf2".into(),
            muted: "#9aa3b2".into(),
            accent: "#6ea8fe".into(),
            border: "#343a46".into(),
            danger: "#f0a07a".into(),
            titlebar: "#15181d".into(),
            hover: "#2d333d".into(),
            selection: "#2c4066".into(),
            taskbar: "#14171c".into(),
        }
    }

    /// Whether the theme is dark, so native widgets (scrollbars, drop-down lists,
    /// form controls) can be drawn to match. Light text means a dark theme,
    /// falling back to the background when the text is not a `#hex` colour.
    pub fn is_dark(&self) -> bool {
        if let Some(luma) = hex_luma(&self.text) {
            return luma > 0.5;
        }
        hex_luma(&self.bg).is_some_and(|luma| luma < 0.5)
    }

    pub fn css_vars(&self) -> String {
        format!(
            "--bg:{bg};--surface:{surface};--text:{text};--muted:{muted};--accent:{accent};--border:{border};--danger:{danger};--titlebar:{titlebar};--hover:{hover};--selection:{selection};--taskbar:{taskbar};",
            bg = self.bg,
            surface = self.surface,
            text = self.text,
            muted = self.muted,
            accent = self.accent,
            border = self.border,
            danger = self.danger,
            titlebar = self.titlebar,
            hover = self.hover,
            selection = self.selection,
            taskbar = self.taskbar,
        )
    }
}

/// Perceived brightness (0 black … 1 white) of a `#rgb` or `#rrggbb` colour.
fn hex_luma(color: &str) -> Option<f64> {
    let digits = color.trim().strip_prefix('#')?;
    if !digits.is_ascii() {
        return None;
    }
    let channel = |at: usize, width: usize| -> Option<f64> {
        let part = digits.get(at..at + width)?;
        let value = u8::from_str_radix(part, 16).ok()?;
        // A single digit stands for both halves: #f -> #ff.
        let value = if width == 1 { value * 17 } else { value };
        Some(f64::from(value) / 255.0)
    };
    let width = match digits.len() {
        3 => 1,
        6 => 2,
        _ => return None,
    };
    let (red, green, blue) = (channel(0, width)?, channel(width, width)?, channel(2 * width, width)?);
    Some(0.2126 * red + 0.7152 * green + 0.0722 * blue)
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub id: String,
    pub name: String,
    pub builtin: bool,
    pub tokens: ThemeTokens,
}

#[derive(Clone, Debug)]
pub struct Settings {
    /// A BCP 47 language tag, or "system" to follow the desktop's language.
    pub language: String,
    pub theme_id: String,
    pub concurrent_transfers: u32,
    pub confirm_delete: bool,
    pub auto_resume: bool,
    pub temp_cleanup_days: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabModel {
    pub id: String,
    pub window_id: String,
    pub kind: String,
    pub session_id: Option<String>,
    pub path: Option<String>,
    pub sort_index: i32,
    pub active: bool,
    pub pane: String,
}

pub const PANE_LEFT: &str = "0";

/// Column identity stored on a tab. Older databases used `left` and `right`.
pub fn normalize_pane(pane: &str) -> String {
    match pane {
        "left" | "0" | "" => "0".into(),
        "right" => "1".into(),
        other => match other.parse::<u32>() {
            Ok(index) => index.to_string(),
            Err(_) => "0".into(),
        },
    }
}

pub fn pane_index(pane: &str) -> u32 {
    normalize_pane(pane).parse().unwrap_or(0)
}

#[derive(Clone, Debug)]
pub struct WindowModel {
    pub id: String,
    pub pos_x: Option<i32>,
    pub pos_y: Option<i32>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub sort_index: i32,
    pub tabs: Vec<TabModel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipOp {
    Copy,
    Cut,
}

impl ClipOp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Copy => OP_COPY,
            Self::Cut => OP_MOVE,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipItem {
    pub session_id: String,
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Clipboard {
    pub op: ClipOp,
    pub items: Vec<ClipItem>,
}

impl Clipboard {
    pub fn empty() -> Self {
        Self {
            op: ClipOp::Copy,
            items: Vec::new(),
        }
    }
}

/// An answer a task can be given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Overwrite,
    Skip,
    Rename,
    Proceed,
    Decline,
}

/// A question a task asks the user and waits for.
///
/// Any task may ask, for any reason. The engine queues questions, shows the
/// oldest, and an answer can settle every similar question of the same user
/// action (`batchable`). The UI draws `options` as they come and knows nothing
/// about why the question was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub task_id: String,
    /// Tasks that came from one user action share a batch; "apply to all"
    /// answers every waiting and future question of the batch that offers
    /// the same reply.
    pub batch_id: String,
    pub title: String,
    /// What the question is about, usually a path.
    pub subject: String,
    /// Optional second line, already worded for the user (e.g. "来源：/a/b").
    pub context: Option<String>,
    pub options: Vec<Reply>,
    pub batchable: bool,
}

/// A question as the asking task writes it; the engine adds task and batch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptSpec {
    pub title: String,
    pub subject: String,
    pub context: Option<String>,
    pub options: Vec<Reply>,
    pub batchable: bool,
}

impl PromptSpec {
    /// "The destination already exists": replace it, leave it, or pick a new name.
    pub fn exists(title: &str, destination: &str, source: Option<&str>) -> Self {
        Self {
            title: title.to_string(),
            subject: destination.to_string(),
            context: source.map(|source| format!("来源：{source}")),
            options: vec![Reply::Skip, Reply::Rename, Reply::Overwrite],
            batchable: true,
        }
    }

    /// A yes/no question about going on with something risky.
    pub fn confirm(title: &str, subject: &str) -> Self {
        Self {
            title: title.to_string(),
            subject: subject.to_string(),
            context: None,
            options: vec![Reply::Decline, Reply::Proceed],
            batchable: true,
        }
    }
}

/// A task that ended in failure, kept briefly so every window can show a toast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskFailure {
    pub seq: u64,
    pub op: String,
    pub name: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskView {
    pub id: String,
    pub parent_id: Option<String>,
    pub op: String,
    pub source_session_id: String,
    pub source_name: String,
    pub source_path: String,
    pub dest_session_id: String,
    pub dest_name: String,
    pub dest_path: String,
    pub is_dir: bool,
    pub total_bytes: Option<u64>,
    pub cached_bytes: u64,
    pub written_bytes: u64,
    pub speed_bps: u64,
    pub status: String,
    pub error: Option<String>,
}

impl TaskView {
    pub fn delivered(&self) -> u64 {
        self.written_bytes
    }
}

#[derive(Clone, Debug)]
pub struct NewTask {
    pub parent_id: Option<String>,
    pub op: String,
    pub source_session_id: String,
    pub source_name: String,
    pub source_path: String,
    pub dest_session_id: String,
    pub dest_name: String,
    pub dest_path: String,
    pub is_dir: bool,
    pub total_bytes: Option<u64>,
    pub cache_path: Option<String>,
    pub payload: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{
        local_first, moved_order, normalize_pane, pane_index, task_is_finished, MoveDirection, Session, ThemeTokens,
        LOCAL_SESSION_ID, PROTOCOL_FTP, PROTOCOL_LOCAL, PROTOCOL_SFTP,
    };

    #[test]
    fn only_tasks_that_will_not_run_again_count_as_finished() {
        for status in ["completed", "failed", "cancelled", "skipped"] {
            assert!(task_is_finished(status), "{status}");
        }
        for status in ["queued", "running", "paused", "awaiting", "conflict", "unknown"] {
            assert!(!task_is_finished(status), "{status}");
        }
    }

    #[test]
    fn built_in_themes_know_whether_they_are_dark() {
        assert!(ThemeTokens::dark().is_dark());
        assert!(!ThemeTokens::light().is_dark());
    }

    #[test]
    fn saved_theme_tokens_ignore_retired_fields() {
        let original = ThemeTokens::dark();
        let mut saved = serde_json::to_value(&original).expect("serialize");
        saved["glass"] = true.into();
        let loaded: ThemeTokens = serde_json::from_value(saved).expect("old theme tokens");
        assert_eq!(loaded, original);
    }

    #[test]
    fn a_custom_theme_is_judged_by_its_text_colour_then_its_background() {
        let mut tokens = ThemeTokens::light();
        tokens.text = "#fff".into();
        assert!(tokens.is_dark(), "white text means a dark theme");
        tokens.text = "rgb(0,0,0)".into();
        tokens.bg = "#101010".into();
        assert!(tokens.is_dark(), "text is not hex: the background decides");
        tokens.bg = "linear-gradient(red, blue)".into();
        assert!(!tokens.is_dark(), "nothing to judge by: light");
        tokens.text = "#zzzzzz".into();
        assert!(!tokens.is_dark());
        tokens.text = "#é1".into();
        assert!(!tokens.is_dark(), "multi-byte input must not panic");
    }

    fn session(id: &str, protocol: &str, host: Option<&str>, port: Option<u16>, user: Option<&str>) -> Session {
        Session {
            id: id.into(),
            name: id.into(),
            protocol: protocol.into(),
            host: host.map(str::to_string),
            port,
            username: user.map(str::to_string),
            auth_kind: "none".into(),
            key_path: None,
            keyring_id: None,
            secret_blob: None,
            ftp_passive: true,
            ftp_explicit_tls: false,
            home_dir: "~".into(),
        }
    }

    #[test]
    fn host_port_uses_connection_defaults_and_brackets_ipv6_once() {
        let mut ssh = session("ssh", PROTOCOL_SFTP, Some("box.example"), None, Some("me"));
        assert_eq!(ssh.host_port().as_deref(), Some("box.example:22"));
        ssh.host = Some("192.0.2.1".into());
        ssh.port = Some(2222);
        assert_eq!(ssh.host_port().as_deref(), Some("192.0.2.1:2222"));
        for host in ["2001:db8::1", "[2001:db8::1]"] {
            ssh.host = Some(host.into());
            assert_eq!(ssh.host_port().as_deref(), Some("[2001:db8::1]:2222"));
        }
        let ftp = session("ftp", PROTOCOL_FTP, Some("ftp.example"), None, Some("me"));
        assert_eq!(ftp.host_port().as_deref(), Some("ftp.example:21"));
        assert_eq!(session("local", PROTOCOL_LOCAL, None, None, None).host_port(), None);
        assert_eq!(session("blank", PROTOCOL_SFTP, Some(" "), None, None).host_port(), None);
    }

    #[test]
    fn saved_password_excludes_key_passphrases_and_local_sessions() {
        let mut remote = session("ssh", PROTOCOL_SFTP, Some("host"), None, Some("me"));
        remote.auth_kind = super::AUTH_PASSWORD.into();
        assert!(!remote.has_saved_password());
        remote.keyring_id = Some("keyring:ssh".into());
        assert!(remote.has_saved_password());
        remote.keyring_id = None;
        remote.secret_blob = Some("encrypted".into());
        assert!(remote.has_saved_password());
        remote.auth_kind = super::AUTH_PRIVATE_KEY.into();
        assert!(!remote.has_saved_password());
        remote.auth_kind = super::AUTH_PASSWORD.into();
        remote.protocol = PROTOCOL_LOCAL.into();
        assert!(!remote.has_saved_password());
    }

    #[test]
    fn endpoints_match_by_account_not_by_session_row() {
        let a = session("a", PROTOCOL_SFTP, Some("Host.example"), None, Some("me"));
        let b = session("b", PROTOCOL_SFTP, Some("host.example"), Some(22), Some("me"));
        let other_user = session("c", PROTOCOL_SFTP, Some("host.example"), Some(22), Some("you"));
        let other_port = session("d", PROTOCOL_SFTP, Some("host.example"), Some(2222), Some("me"));
        let ftp = session("e", PROTOCOL_FTP, Some("host.example"), Some(22), Some("me"));
        assert!(a.same_endpoint(&a));
        assert!(a.same_endpoint(&b));
        assert!(!a.same_endpoint(&other_user));
        assert!(!a.same_endpoint(&other_port));
        assert!(!a.same_endpoint(&ftp));
        let local_a = session("l1", PROTOCOL_LOCAL, None, None, None);
        let local_b = session("l2", PROTOCOL_LOCAL, None, None, None);
        assert!(local_a.same_endpoint(&local_b));
        assert!(!local_a.same_endpoint(&a));
        let blank = session("x", PROTOCOL_SFTP, None, None, None);
        let blank_too = session("y", PROTOCOL_SFTP, None, None, None);
        assert!(!blank.same_endpoint(&blank_too));
    }

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn local_session_is_always_first_and_the_rest_keep_their_order() {
        let mut sessions = vec![
            session("b", PROTOCOL_SFTP, Some("h"), None, Some("u")),
            session(LOCAL_SESSION_ID, PROTOCOL_LOCAL, None, None, None),
            session("a", PROTOCOL_SFTP, Some("h"), None, Some("u")),
        ];
        local_first(&mut sessions);
        let order: Vec<&str> = sessions.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(order, [LOCAL_SESSION_ID, "b", "a"]);
    }

    #[test]
    fn moving_a_session_swaps_it_with_its_neighbour() {
        let list = ids(&[LOCAL_SESSION_ID, "a", "b", "c"]);
        assert_eq!(moved_order(&list, "b", MoveDirection::Up), Some(ids(&[LOCAL_SESSION_ID, "b", "a", "c"])));
        assert_eq!(moved_order(&list, "b", MoveDirection::Down), Some(ids(&[LOCAL_SESSION_ID, "a", "c", "b"])));
    }

    #[test]
    fn nothing_moves_past_the_local_session_or_the_ends_of_the_list() {
        let list = ids(&[LOCAL_SESSION_ID, "a", "b"]);
        assert_eq!(moved_order(&list, "a", MoveDirection::Up), None);
        assert_eq!(moved_order(&list, "b", MoveDirection::Down), None);
        assert_eq!(moved_order(&list, LOCAL_SESSION_ID, MoveDirection::Down), None);
        assert_eq!(moved_order(&list, LOCAL_SESSION_ID, MoveDirection::Up), None);
        assert_eq!(moved_order(&list, "missing", MoveDirection::Up), None);
        assert_eq!(moved_order(&[], "a", MoveDirection::Down), None);
    }

    #[test]
    fn legacy_pane_names_become_indexes() {
        assert_eq!(normalize_pane("left"), "0");
        assert_eq!(normalize_pane("right"), "1");
        assert_eq!(normalize_pane("2"), "2");
        assert_eq!(pane_index("right"), 1);
    }
}
