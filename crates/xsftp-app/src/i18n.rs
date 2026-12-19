//! Shared interface translations. Catalog keys are English source messages.
//! Views subscribe to the active language without replacing the windows they belong to.
use std::{
    collections::BTreeMap,
    sync::{LazyLock, OnceLock},
};

#[cfg(feature = "native")]
use zgui::reactive::{prelude::*, ArcRwSignal};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Language {
    Chinese,
    English,
    Japanese,
    Korean,
    French,
    Spanish,
}

impl Language {
    pub const ALL: [Self; 6] = [
        Self::Chinese,
        Self::English,
        Self::Japanese,
        Self::Korean,
        Self::French,
        Self::Spanish,
    ];
    pub const fn code(self) -> &'static str {
        match self {
            Self::Chinese => "zh-CN",
            Self::English => "en",
            Self::Japanese => "ja",
            Self::Korean => "ko",
            Self::French => "fr",
            Self::Spanish => "es",
        }
    }
    pub const fn native_name(self) -> &'static str {
        match self {
            Self::Chinese => "简体中文",
            Self::English => "English",
            Self::Japanese => "日本語",
            Self::Korean => "한국어",
            Self::French => "Français",
            Self::Spanish => "Español",
        }
    }
    fn from_tag(tag: &str) -> Option<Self> {
        match tag
            .trim()
            .split(['-', '_', '.', '@'])
            .next()?
            .to_ascii_lowercase()
            .as_str()
        {
            "zh" => Some(Self::Chinese),
            "en" => Some(Self::English),
            "ja" => Some(Self::Japanese),
            "ko" => Some(Self::Korean),
            "fr" => Some(Self::French),
            "es" => Some(Self::Spanish),
            _ => None,
        }
    }
}

#[cfg(feature = "native")]
static LANGUAGE: LazyLock<ArcRwSignal<Language>> =
    LazyLock::new(|| ArcRwSignal::new(Language::English));

#[cfg(all(feature = "legacy", not(feature = "native")))]
static LANGUAGE: LazyLock<tokio::sync::watch::Sender<Language>> =
    LazyLock::new(|| tokio::sync::watch::channel(Language::English).0);

const CATALOGS: [&str; 6] = [
    include_str!("../locales/zh-CN.json"),
    include_str!("../locales/en.json"),
    include_str!("../locales/ja.json"),
    include_str!("../locales/ko.json"),
    include_str!("../locales/fr.json"),
    include_str!("../locales/es.json"),
];
fn catalogs() -> &'static [BTreeMap<String, String>; 6] {
    static CATALOG: OnceLock<[BTreeMap<String, String>; 6]> = OnceLock::new();
    CATALOG.get_or_init(|| {
        CATALOGS.map(|catalog| {
            serde_json::from_str(catalog).expect("valid embedded translation catalog")
        })
    })
}
fn resolve(preference: &str, system: Option<&str>) -> Language {
    if preference != "system" && !preference.is_empty() {
        return Language::from_tag(preference).unwrap_or(Language::English);
    }
    system
        .and_then(|languages| languages.split(':').find_map(Language::from_tag))
        .unwrap_or(Language::English)
}
fn system_language() -> Option<String> {
    for variable in ["LC_ALL", "LANGUAGE", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(variable) {
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
        let mut name = [0u16; 85];
        let count = unsafe {
            LCIDToLocaleName(
                u32::from(GetUserDefaultUILanguage()),
                name.as_mut_ptr(),
                name.len() as i32,
                0,
            )
        };
        if count > 1 {
            return Some(String::from_utf16_lossy(&name[..count as usize - 1]));
        }
    }
    None
}
/// Publish only the effective language, after the settings have been saved.
pub fn apply_language(preference: &str) {
    let next = resolve(preference, system_language().as_deref());
    #[cfg(feature = "native")]
    if LANGUAGE.get_untracked() != next {
        LANGUAGE.set(next);
    }
    #[cfg(all(feature = "legacy", not(feature = "native")))]
    LANGUAGE.send_if_modified(|current| {
        let changed = *current != next;
        *current = next;
        changed
    });
}

// Keep ordinary lookups usable in background work and event handlers. Only
// subscribe the view that renders a label, not its stateful parent component.
#[cfg(feature = "native")]
fn language() -> Language {
    LANGUAGE.get_untracked()
}

#[cfg(feature = "native")]
pub fn localized<T>(render: impl Fn() -> T) -> impl Fn() -> T {
    move || {
        LANGUAGE.track();
        render()
    }
}

#[cfg(feature = "native")]
pub fn live(source: &'static str) -> impl Fn() -> &'static str + Copy {
    move || translated(LANGUAGE.get(), source)
}

#[cfg(feature = "native")]
pub fn live_title(source: &'static str) -> impl Fn() -> Option<String> {
    move || Some(translated(LANGUAGE.get(), source).to_owned())
}

#[cfg(all(feature = "legacy", not(feature = "native")))]
pub fn use_language() {
    use dioxus::prelude::*;
    let mut active = use_context_provider(|| Signal::new(*LANGUAGE.borrow()));
    use_future(move || async move {
        let mut changes = LANGUAGE.subscribe();
        loop {
            active.set(*changes.borrow_and_update());
            if changes.changed().await.is_err() {
                break;
            }
        }
    });
}

#[cfg(all(feature = "legacy", not(feature = "native")))]
fn language() -> Language {
    use dioxus::prelude::*;
    // Each desktop window has its own Dioxus runtime and reactive scopes.
    if let Some(active) = dioxus_core::Runtime::try_current().and_then(|rt| {
        rt.consume_context_from_scope::<Signal<Language>>(rt.try_current_scope_id()?)
    }) {
        return *active.read();
    }
    *LANGUAGE.borrow()
}

fn translated(language: Language, source: &'static str) -> &'static str {
    catalogs()[language as usize]
        .get(source)
        .or_else(|| catalogs()[Language::English as usize].get(source))
        .map(String::as_str)
        .unwrap_or(source)
}
pub fn tr(source: &'static str) -> &'static str {
    translated(language(), source)
}

/// Localizes recognized application errors and prompt titles. Callers keep
/// filenames, subjects and process output outside this function.
pub fn message(message: &str) -> String {
    let source = match message {
        "session name is required" => Some("Enter a session name"),
        "host is required" | "sftp host is required" => Some("Enter a host"),
        "username is required" | "sftp username is required" => Some("Enter a username"),
        "a private key file is required" => Some("Choose a private key file"),
        "file name is empty" => Some("Enter a file name"),
        "file name cannot contain path separators" => {
            Some("A file name cannot contain path separators")
        }
        _ => catalogs()[Language::Chinese as usize]
            .iter()
            .find(|(_, value)| value.as_str() == message)
            .map(|(key, _)| key.as_str()),
    };
    if let Some(source) = source {
        return translated(language(), source).to_owned();
    }
    if let Some(path) = message.strip_prefix("目录不存在：") {
        return tf("Directory does not exist: {path}", &[("path", path.into())]);
    }
    if let Some(code) = message
        .strip_prefix("本地终端已退出（")
        .and_then(|value| value.strip_suffix('）'))
    {
        if code.parse::<u32>().is_ok() {
            return tf("Local terminal exited ({code})", &[("code", code.into())]);
        }
    }
    message.to_owned()
}

pub fn prompt_context(context: &str) -> String {
    if let Some(path) = context.strip_prefix("来源：") {
        tf("Source: {path}", &[("path", path.into())])
    } else {
        context.to_owned()
    }
}

/// Substitutes named fields once. User filenames and terminal data are never translated
/// or interpreted as placeholders, even if they contain braces.
pub fn tf(source: &'static str, values: &[(&str, String)]) -> String {
    substitute(tr(source), values)
}
fn substitute(template: &str, values: &[(&str, String)]) -> String {
    let mut output = String::with_capacity(template.len());
    let mut remaining = template;
    while let Some((prefix, tail)) = remaining.split_once('{') {
        output.push_str(prefix);
        let Some((name, rest)) = tail.split_once('}') else {
            output.push('{');
            output.push_str(tail);
            return output;
        };
        if let Some((_, value)) = values.iter().find(|(key, _)| *key == name) {
            output.push_str(value);
        } else {
            output.push('{');
            output.push_str(name);
            output.push('}');
        }
        remaining = rest;
    }
    output.push_str(remaining);
    output
}

pub fn theme_name(theme: &xsftp_core::Theme) -> &str {
    if theme.builtin {
        match theme.id.as_str() {
            "dark" => tr("Dark"),
            "light" => tr("Light"),
            _ => &theme.name,
        }
    } else {
        &theme.name
    }
}
pub fn session_name(session: &xsftp_core::Session) -> &str {
    if session.is_local() && session.name == "本地" {
        tr("Local")
    } else {
        &session.name
    }
}

const STRINGS: &[(&str, &str)] = &[
    ("app.name", "xsftp"),
    ("menu.main", "Menu"),
    ("menu.sessions", "Sessions"),
    ("menu.settings", "Settings"),
    ("pane.add", "Add a pane on the right"),
    ("pane.add_move", "Move this tab to a new pane on the right"),
    ("pane.add_copy", "Duplicate this tab in a new pane on the right"),
    ("pane.ghost", "Pane"),
    ("pane.collapse", "Collapse pane"),
    ("pane.expand", "Expand pane"),
    ("menu.theme", "Theme"),
    ("tab.settings", "Settings"),
    ("tab.terminal", "Terminal"),
    ("tab.menu", "Tab menu"),
    ("tab.open_files", "Open file browser"),
    ("tab.duplicate", "Duplicate tab"),
    ("tab.split", "Pane"),
    ("tab.copy_ip", "Copy IP"),
    ("browser.open_terminal", "Open terminal here"),
    ("browser.terminal", "Open terminal"),
    ("monitor.title", "Server monitor"),
    ("monitor.open", "Open server monitor"),
    ("monitor.close", "Close monitor"),
    ("monitor.collapse", "Collapse monitor"),
    ("monitor.expand", "Expand monitor"),
    ("monitor.retry", "Sample now"),
    ("monitor.connecting", "Connecting…"),
    ("monitor.live", "Connected"),
    ("monitor.sampling", "Waiting for the next sample…"),
    ("monitor.stale", "Data is outdated"),
    ("monitor.interval", "Refresh interval"),
    ("monitor.cpu", "CPU"),
    ("monitor.ram", "Memory"),
    ("monitor.disk", "Disk capacity"),
    ("monitor.network", "Network interfaces (server)"),
    ("monitor.receive", "Receive ↓"),
    ("monitor.transmit", "Send ↑"),
    ("monitor.no_disk", "No disk information available"),
    ("monitor.no_network", "No network information available"),
    ("monitor.uptime", "Uptime"),
    ("browser.run", "Run"),
    ("browser.run_admin", "Run as administrator"),
    ("terminal.connecting", "Connecting…"),
    ("terminal.failed", "Unable to open terminal"),
    ("terminal.cancelled", "Connection cancelled"),
    ("terminal.closed", "Connection closed"),
    ("terminal.retry", "Press R to reconnect"),
    ("terminal.menu_copy", "Copy"),
    ("terminal.menu_copy_all", "Copy all"),
    ("terminal.menu_paste", "Paste"),
    ("terminal.menu_find", "Find"),
    ("terminal.menu_export", "Export to file"),
    ("terminal.export_title", "Export terminal contents"),
    ("terminal.export_saved", "Exported to"),
    ("terminal.export_failed", "Export failed"),
    ("terminal.export_no_dialog", "Cannot open the save dialog: install xdg-desktop-portal, zenity or kdialog"),
    ("terminal.find_placeholder", "Find in terminal"),
    ("terminal.find_none", "No results"),
    ("terminal.find_previous", "Previous"),
    ("terminal.find_next", "Next"),
    ("terminal.find_close", "Close"),
    ("terminal.scrollback", "Terminal scrollback"),
    ("terminal.reconnecting", "Reconnecting…"),
    ("terminal.only_ssh", "Only SFTP (SSH) sessions support terminals"),
    ("terminal.lost", "This terminal no longer exists"),
    ("tab.local", "Local"),
    ("browser.back", "Back"),
    ("browser.go", "Go"),
    ("browser.up", "Parent directory"),
    ("browser.root", "Root"),
    ("browser.this_pc", "This PC"),
    ("browser.refresh", "Refresh"),
    ("browser.mkdir", "New folder"),
    ("browser.new_file", "New file"),
    ("browser.new_dir", "New directory"),
    ("browser.rename", "Rename"),
    ("browser.delete", "Delete"),
    ("browser.properties", "Properties"),
    ("browser.copy", "Copy"),
    ("browser.copy_path", "Copy path"),
    ("browser.copy_name", "Copy name"),
    ("browser.clipboard_empty", "No files to paste in the clipboard"),
    ("browser.cut", "Move"),
    ("browser.compress", "Compress"),
    ("browser.paste", "Paste"),
    ("browser.extract", "Extract"),
    ("browser.open", "Open"),
    ("browser.open_text", "Open in text editor"),
    ("browser.open_with", "Open with"),
    ("browser.download", "Download"),
    ("browser.download_pick", "Choose destination folder"),
    ("browser.download_no_dialog", "Cannot open the folder dialog: install xdg-desktop-portal, zenity or kdialog"),
    ("browser.empty", "This folder is empty"),
    ("browser.loading", "Reading directory"),
    ("col.name", "Name"),
    ("col.size", "Size"),
    ("col.modified", "Modified"),
    ("sessions.title", "Session manager"),
    ("sessions.new", "New session"),
    ("sessions.save", "Save"),
    ("sessions.saving", "Saving…"),
    ("sessions.back", "Return"),
    ("sessions.close", "Close session manager"),
    ("sessions.terminal", "Open terminal"),
    ("sessions.auth", "Authentication method"),
    ("sessions.edit", "Edit"),
    ("sessions.delete", "Delete session"),
    ("sessions.new_title", "New session"),
    ("sessions.edit_title", "Edit session"),
    ("sessions.name", "Name"),
    ("sessions.protocol", "Protocol"),
    ("sessions.host", "Host"),
    ("sessions.port", "Port"),
    ("sessions.username", "Username"),
    ("sessions.home", "Home directory"),
    ("sessions.password", "Password"),
    ("sessions.password_keep", "Saved; leave blank to keep unchanged"),
    ("sessions.key", "Private key file"),
    ("sessions.pick_key", "Choose private key"),
    ("sessions.passive", "Passive mode"),
    ("sessions.ftps", "Explicit FTPS"),
    ("sessions.auth_password", "Password"),
    ("sessions.auth_key", "Private key"),
    ("sessions.local_hint", "The local session stays first. Edit its home directory here. SSH sessions support files and terminals."),
    ("sessions.edit_local_title", "Edit local session"),
    ("sessions.up", "Move up"),
    ("sessions.down", "Move down"),
    ("sessions.up_tip", "Move one position up"),
    ("sessions.down_tip", "Move one position down"),
    ("sessions.home_hint_local", "~ is your home directory. You can also use an absolute path or ~/subfolder. The directory must exist. New tabs and windows start here."),
    ("sessions.home_hint_remote", "~ opens the remote login user's home directory. Absolute paths and ~/subfolder are also supported."),
    ("sessions.open", "Browse files"),
    ("settings.theme", "Theme"),
    ("settings.concurrent", "Concurrent transfers"),
    ("settings.confirm_delete", "Confirm before deleting"),
    ("settings.auto_resume", "Resume transfers on startup"),
    ("settings.cleanup", "Days to keep temporary file copies"),
    ("settings.save", "Save settings"),
    ("settings.ios_note", "iOS limits background transfers. Tasks run while the app is in the foreground. Progress is saved locally and can resume next time."),
    ("settings.new_theme", "Save current colors as a new theme"),
    ("settings.theme_name", "Theme name"),
    ("tasks.title", "Tasks"),
    ("tasks.empty", "No tasks"),
    ("tasks.pause", "Pause"),
    ("tasks.resume", "Resume"),
    ("tasks.cancel", "Cancel"),
    ("tasks.retry", "Retry"),
    ("tasks.remove", "Remove"),
    ("tasks.clear", "Clear list"),
    ("tasks.clearing", "Clearing…"),
    ("tasks.clear_tip", "Clear finished tasks; active, paused, pending and dependent tasks are kept"),
    ("tasks.clear_retained", "These records are still needed by unfinished folder tasks"),
    ("tasks.from", "Source"),
    ("tasks.to", "Destination"),
    ("dialog.rename", "Rename"),
    ("dialog.mkdir", "New folder"),
    ("dialog.new_file", "New file"),
    ("dialog.delete", "Confirm deletion"),
    ("dialog.properties", "Properties"),
    ("prop.general", "General"),
    ("prop.permissions", "Permissions"),
    ("prop.details", "Details"),
    ("prop.type", "Type"),
    ("prop.folder", "Folder"),
    ("prop.file", "File"),
    ("prop.location", "Location"),
    ("prop.size", "Size"),
    ("prop.items", "Contents"),
    ("prop.modified", "Modified"),
    ("prop.accessed", "Accessed"),
    ("prop.mode", "Permission bits"),
    ("prop.protocol", "Protocol"),
    ("perm.access", "Access permissions"),
    ("perm.owner", "Owner"),
    ("perm.group", "Group"),
    ("perm.other", "Others"),
    ("perm.none", "No permissions"),
    ("perm.custom", "Current"),
    ("perm.enter", "Enter only"),
    ("perm.view_dir", "View contents"),
    ("perm.modify_dir", "View and modify contents"),
    ("perm.view_file", "Read only"),
    ("perm.modify_file", "Read and write"),
    ("perm.sticky", "Only owners may delete or rename"),
    ("perm.executable", "Executable"),
    ("perm.user", "User"),
    ("perm.group_name", "User group"),
    ("perm.recursive", "Apply to all subfolders and their contents"),
    ("perm.loading", "Reading permissions"),
    ("perm.unavailable", "Unable to read Unix permissions"),
    ("perm.ftp", "FTP cannot change Unix permissions"),
    ("dialog.compress", "Compress"),
    ("dialog.compress_name", "Archive name"),
    ("dialog.compress_format", "Format"),
    ("dialog.compress_dest", "Save to"),
    ("dialog.extract", "Extract"),
    ("dialog.extract_dest", "Extract to"),
    ("dialog.extract_overwrite", "Overwrite existing files"),
    ("dialog.cancel", "Cancel"),
    ("dialog.ok", "OK"),
    ("dialog.trust", "Trust and connect"),
    ("dialog.reject", "Reject"),
    ("dialog.host_key", "First connection: verify the server host key"),
    ("dialog.overwrite", "Overwrite"),
    ("dialog.skip", "Skip"),
    ("dialog.rename_auto", "Rename automatically"),
    ("dialog.proceed", "Resume"),
    ("dialog.decline", "Decline"),
    ("dialog.apply_all", "Apply this choice to remaining conflicts"),
    ("dialog.open_with", "Choose application"),
    ("open.downloading", "Downloading to a temporary folder"),
    ("open.cancel", "Cancel opening"),
    ("status.queued", "Queued"),
    ("status.running", "Running"),
    ("status.paused", "Paused"),
    ("status.completed", "Completed"),
    ("status.failed", "Failed"),
    ("status.cancelled", "Cancelled"),
    ("status.awaiting", "Awaiting confirmation"),
    ("status.skipped", "Skipped"),
    ("op.copy", "Copy"),
    ("op.move", "Move"),
    ("op.delete", "Delete"),
    ("op.compress", "Compress"),
    ("op.extract", "Extract"),
    ("op.overwrite", "Save"),
    ("op.other", "Tasks"),
    ("editor.save", "Save"),
    ("editor.close", "Close"),
    ("editor.fullscreen", "Fullscreen"),
    ("editor.restore", "Restore"),
    ("editor.saving", "Saving, please wait…"),
    ("editor.saved", "Saved"),
    ("editor.save_failed", "Save failed"),
    ("editor.save_cancelled", "Save cancelled"),
    ("editor.undo", "Undo"),
    ("editor.redo", "Redo"),
    ("editor.cut", "Cut"),
    ("editor.copy", "Copy"),
    ("editor.paste", "Paste"),
    ("editor.select_all", "Select all"),
    ("editor.find", "Search"),
    ("editor.find_placeholder", "Search text…"),
    ("editor.find_none", "No matches"),
    ("editor.find_case", "Case sensitive"),
    ("editor.find_previous", "Previous match (Shift+Enter)"),
    ("editor.find_next", "Next match (Enter)"),
    ("editor.find_close", "Close search (Esc)"),
    ("window.min", "Minimize"),
    ("window.max", "Maximize"),
    ("window.restore", "Restore"),
    ("window.close", "Close"),
];

pub fn t(key: &str) -> &'static str {
    STRINGS
        .iter()
        .find(|(name, _)| *name == key)
        .map(|(_, source)| tr(source))
        .unwrap_or("…")
}

/// Button text for a reply a task offered.
pub fn reply_label(reply: xsftp_core::Reply) -> &'static str {
    use xsftp_core::Reply;
    match reply {
        Reply::Overwrite => t("dialog.overwrite"),
        Reply::Skip => t("dialog.skip"),
        Reply::Rename => t("dialog.rename_auto"),
        Reply::Proceed => t("dialog.proceed"),
        Reply::Decline => t("dialog.decline"),
    }
}

/// What a task does, for the task list and failure messages.
pub fn op_label(op: &str) -> &'static str {
    match op {
        "copy" => t("op.copy"),
        "move" => t("op.move"),
        "delete" => t("op.delete"),
        "compress" => t("op.compress"),
        "extract" => t("op.extract"),
        "overwrite" => t("op.overwrite"),
        _ => t("op.other"),
    }
}

pub fn status_label(status: &str) -> &'static str {
    match status {
        "queued" => t("status.queued"),
        "running" => t("status.running"),
        "paused" => t("status.paused"),
        "completed" => t("status.completed"),
        "failed" => t("status.failed"),
        "cancelled" => t("status.cancelled"),
        "awaiting" | "conflict" => t("status.awaiting"),
        "skipped" => t("status.skipped"),
        _ => t("status.queued"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn fields(mut value: &str) -> BTreeSet<&str> {
        let mut result = BTreeSet::new();
        while let Some((_, tail)) = value.split_once('{') {
            let (name, rest) = tail
                .split_once('}')
                .expect("closed translation placeholder");
            assert!(
                !name.is_empty()
                    && name
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
            );
            result.insert(name);
            value = rest;
        }
        result
    }

    #[test]
    fn all_six_catalogs_have_the_same_messages_and_placeholders() {
        let base = &catalogs()[Language::English as usize];
        assert!(base.len() >= 400);
        for language in Language::ALL {
            let catalog = &catalogs()[language as usize];
            assert_eq!(
                catalog.keys().collect::<Vec<_>>(),
                base.keys().collect::<Vec<_>>(),
                "{}",
                language.code()
            );
            for (key, value) in catalog {
                assert!(!value.trim().is_empty(), "{}: {key}", language.code());
                assert_eq!(fields(key), fields(value), "{}: {key}", language.code());
            }
        }
        for (key, source) in STRINGS {
            assert!(base.contains_key(*source), "legacy key {key}");
        }
    }

    #[test]
    fn language_tags_and_preferences_resolve_without_changing_settings() {
        for (tag, expected) in [
            ("zh_CN.UTF-8", Language::Chinese),
            ("EN-gb", Language::English),
            ("ja_JP.UTF-8", Language::Japanese),
            ("ko-KR", Language::Korean),
            ("fr_CA@euro", Language::French),
            ("es-MX", Language::Spanish),
        ] {
            assert_eq!(resolve("system", Some(tag)), expected);
            assert_eq!(resolve(tag, Some("en-US")), expected);
        }
        assert_eq!(resolve("es", Some("zh-CN")), Language::Spanish);
        assert_eq!(resolve("system", Some("C.UTF-8")), Language::English);
        assert_eq!(resolve("system", Some("pt-BR")), Language::English);
        assert_eq!(
            resolve("system", Some("de_DE:ko_KR:en_US")),
            Language::Korean
        );
        assert_eq!(resolve("system", None), Language::English);
        assert_eq!(
            resolve("unknown-future-language", Some("ja-JP")),
            Language::English
        );
        assert_eq!(
            translated(Language::French, "Missing future message"),
            "Missing future message"
        );
    }

    #[cfg(feature = "native")]
    #[test]
    #[ignore = "changes the process-wide language, run separately from English formatting tests"]
    fn mounted_labels_follow_saved_language() {
        use zgui::reactive::{flush, install, Mounted, RenderEffect, RwSignal};

        install().unwrap();
        let root = Mounted::new();
        let settings = live("Settings");
        let sessions = localized(|| t("menu.sessions"));
        let (labels, _effect) = root.with(|| {
            let labels = RwSignal::new(("", ""));
            let effect = RenderEffect::new(move |_| labels.set((settings(), sessions())));
            (labels, effect)
        });
        assert_eq!(labels.get_untracked(), ("Settings", "Sessions"));
        apply_language("zh-CN");
        flush();
        assert_eq!(labels.get_untracked(), ("设置", "会话"));
        apply_language("en");
        flush();
        assert_eq!(labels.get_untracked(), ("Settings", "Sessions"));
    }

    #[test]
    fn filenames_and_paths_are_substituted_once_and_kept_literal() {
        let filename = "文件 {count} '日本語' 한국어";
        for language in Language::ALL {
            let text = substitute(
                translated(language, "Delete {count} items: {names}{more}"),
                &[
                    ("count", "3".into()),
                    ("names", filename.into()),
                    ("more", "".into()),
                ],
            );
            assert!(text.contains(filename), "{}: {text}", language.code());
            assert!(!text.contains("{names}"));
        }
        assert_eq!(
            substitute("{b} / {a}", &[("a", "{b}".into()), ("b", "x".into())]),
            "x / {b}"
        );
    }

    #[test]
    fn backend_prompts_and_errors_keep_embedded_paths_literal() {
        assert_eq!(message("session name is required"), "Enter a session name");
        assert_eq!(message("目标已存在"), "Destination already exists");
        assert_eq!(
            message("本地终端已退出（17）"),
            "Local terminal exited (17)"
        );
        assert_eq!(
            message("目录不存在：/日本語/{path}"),
            "Directory does not exist: /日本語/{path}"
        );
        assert_eq!(
            prompt_context("来源：/한국어/{path}"),
            "Source: /한국어/{path}"
        );
        assert_eq!(message("external error: 日本語"), "external error: 日本語");
    }

    #[test]
    fn native_interface_and_platform_dialogs_only_reference_catalog_messages() {
        for source in [
            include_str!("native/browser.rs"),
            include_str!("native/dialogs.rs"),
            include_str!("native/editor.rs"),
            include_str!("native/mod.rs"),
            include_str!("native/monitor.rs"),
            include_str!("native/sessions.rs"),
            include_str!("native/settings.rs"),
            include_str!("native/state.rs"),
            include_str!("native/tasks.rs"),
            include_str!("native/terminal.rs"),
            include_str!("native/workspace.rs"),
            include_str!("format.rs"),
            include_str!("platform/desktop.rs"),
        ] {
            for marker in ["tr(", "tf(", "live(", "live_title("] {
                for (index, _) in source.match_indices(marker) {
                    if source[..index]
                        .chars()
                        .next_back()
                        .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                    {
                        continue;
                    }
                    let tail = &source[index + marker.len()..];
                    let message = serde_json::Deserializer::from_str(tail.trim_start())
                        .into_iter::<String>()
                        .next()
                        .unwrap()
                        .unwrap();
                    assert!(
                        catalogs()[Language::English as usize].contains_key(&message),
                        "missing: {message}"
                    );
                }
            }
        }
    }
}
