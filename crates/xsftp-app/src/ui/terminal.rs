//! Terminal tabs: an SSH shell shown in a tab of the pane it was opened from.

use dioxus::prelude::*;
use dioxus_terminal::{Color, Input, Labels, Terminal, TerminalBackend, TerminalLink, Theme as TerminalTheme};
use xsftp_core::{TabModel, TermChannel, TermEvent, TermInput, TermRequest, PROTOCOL_SFTP, TAB_TERMINAL};

use super::state::{host_key_requests, persist_tabs, show_error, show_toast, spawn_core, Shell, TerminalHostKey};
use crate::i18n::t;
use crate::runtime::{core, runtime};

#[component]
pub fn TerminalTab(tab_id: String) -> Element {
    let shell = use_context::<Shell>();
    let link = shell.terminals.read().get(&tab_id).cloned();
    let theme = if shell.theme.read().is_dark() {
        TerminalTheme::new(Color::new(14, 16, 28), Color::new(220, 224, 236))
    } else {
        TerminalTheme::light()
    };
    match link {
        Some(link) => rsx! {
            div { class: "terminal-tab",
                Terminal {
                    link, theme, labels: labels(), class: "terminal-view",
                    on_export: move |text| export_terminal(shell, text),
                }
            }
        },
        None => rsx! {
            div { class: "empty", {t("terminal.lost")} }
        },
    }
}

fn labels() -> Labels {
    Labels {
        copy: t("terminal.menu_copy").into(),
        copy_all: t("terminal.menu_copy_all").into(),
        paste: t("terminal.menu_paste").into(),
        find: t("terminal.menu_find").into(),
        find_placeholder: t("terminal.find_placeholder").into(),
        find_none: t("terminal.find_none").into(),
        find_previous: t("terminal.find_previous").into(),
        find_next: t("terminal.find_next").into(),
        find_close: t("terminal.find_close").into(),
        scrollback: t("terminal.scrollback").into(),
        export: t("terminal.menu_export").into(),
    }
}

fn export_terminal(shell: Shell, text: String) {
    // Own the snapshot before opening the dialog: output can continue, and the
    // originating tab may close while the user chooses a destination.
    spawn_core(async move {
        let picked = crate::platform::save_file(t("terminal.export_title"), "terminal.txt").await;
        write_export(text, picked).await
    }, move |result| match result {
        Ok(Some(path)) => show_toast(shell, format!("{} {}", t("terminal.export_saved"), path.display()), 4),
        Ok(None) => {},
        Err(error) => show_error(shell, format!("{}：{error}", t("terminal.export_failed"))),
    });
}

async fn write_export(text: String, picked: crate::platform::Picked) -> crate::platform::Picked {
    let Some(path) = picked? else { return Ok(None); };
    tokio::task::spawn_blocking(move || {
        std::fs::write(&path, text.as_bytes())
            .map_err(|error| format!("{}：{error}", path.display()))?;
        Ok(Some(path))
    }).await.map_err(|error| error.to_string())?
}

/// Opens a shell in the source tab's pane, or the focused pane when opened from
/// the session manager. The shell starts in dir; startup is typed once ready.
pub fn open_terminal(mut shell: Shell, from_tab: Option<&str>, session_id: &str, dir: &str, startup: Option<String>) {
    let is_ssh = shell
        .sessions
        .peek()
        .iter()
        .any(|session| session.id == session_id && session.protocol == PROTOCOL_SFTP);
    if !is_ssh {
        show_error(shell, t("terminal.only_ssh"));
        return;
    }
    let pane = from_tab
        .and_then(|id| shell.tabs.peek().iter().find(|tab| tab.id == id).map(|tab| tab.pane.clone()))
        .unwrap_or_else(|| shell.focus.peek().clone());
    shell.pane_collapsed.write().remove(&xsftp_core::pane_index(&pane));
    shell.focus.set(pane.clone());
    let tab_id = format!(
        "terminal-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default()
    );

    let (link, backend) = TerminalLink::pair(INITIAL_ROWS, INITIAL_COLS);
    shell.terminals.write().insert(tab_id.clone(), link);
    let window_id = shell.window_id.peek().clone();
    shell.tabs.with_mut(|tabs| {
        let position = from_tab
            .and_then(|id| tabs.iter().position(|tab| tab.id == id))
            .map_or(tabs.len(), |position| position + 1);
        for tab in tabs.iter_mut().filter(|tab| tab.pane == pane) {
            tab.active = false;
        }
        tabs.insert(position, TabModel {
            id: tab_id.clone(),
            window_id,
            kind: TAB_TERMINAL.into(),
            session_id: Some(session_id.to_string()),
            path: Some(dir.to_string()),
            sort_index: i32::try_from(tabs.len()).unwrap_or(i32::MAX),
            active: true,
            pane: pane.clone(),
        });
    });
    persist_tabs(shell);

    let session_id = session_id.to_string();
    let dir = dir.to_string();
    let host_tx = host_key_requests(shell);
    runtime().spawn(run_terminal(session_id, dir, startup, backend, host_tx));
}

const INITIAL_ROWS: u16 = 24;
const INITIAL_COLS: u16 = 80;

/// What became of one connection.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// Every view of the terminal is gone (its tab was closed): nothing more to do.
    Hangup,
    /// The connection ended or never came up; the text says why and how to go on.
    Ended(String),
}

/// Connects and relays between the screen and the shell. When the connection ends for any
/// reason (`exit`, a network failure, a refused login) the screen is kept as it is and
/// pressing R connects again below it; nothing is cleared.
/// Everything the user needs to know is written on the terminal's own screen.
async fn run_terminal(
    session_id: String, dir: String, startup: Option<String>, mut backend: TerminalBackend,
    host_keys: tokio::sync::mpsc::UnboundedSender<TerminalHostKey>,
) {
    backend.feed(format!("{}\r\n", t("terminal.connecting")).as_bytes());
    // The shell is started at the size the widget really has; one that starts at a guess
    // and is resized a moment later redraws its prompt again.
    let Some(mut early) = wait_for_first_size(&mut backend).await else {
        return;
    };
    let mut startup = startup;
    loop {
        let outcome = connect_once(&session_id, &dir, startup.take(), std::mem::take(&mut early), &mut backend, &host_keys).await;
        let Outcome::Ended(text) = outcome else {
            return;
        };
        // Appended below everything the old connection showed: the line is the boundary
        // between what came before and what the new connection shows.
        backend.feed(LEAVE_MODES.as_bytes());
        backend.feed_below_content(notice(&text).as_bytes());
        if !wait_for_retry(&mut backend).await {
            return;
        }
        backend.feed_below_content(format!("{}\r\n", t("terminal.reconnecting")).as_bytes());
    }
}

async fn connect_once(
    session_id: &str,
    dir: &str,
    startup: Option<String>,
    early: Vec<Input>,
    backend: &mut TerminalBackend,
    host_keys: &tokio::sync::mpsc::UnboundedSender<TerminalHostKey>,
) -> Outcome {
    let (rows, cols) = backend.size().unwrap_or((INITIAL_ROWS, INITIAL_COLS));
    let channel = loop {
        let request = TermRequest { rows, cols, work_dir: Some(dir.to_string()), startup: startup.clone() };
        match core().open_terminal(session_id, request).await {
            Err(xsftp_core::Error::HostKeyUntrusted(info)) => {
                let (reply, answer) = tokio::sync::oneshot::channel();
                if host_keys.send(TerminalHostKey { info, reply }).is_err() || !answer.await.unwrap_or(false) {
                    return Outcome::Ended(format!("{}。{}", t("terminal.cancelled"), t("terminal.retry")));
                }
            }
            result => break result,
        }
    };
    match channel {
        Ok(channel) => {
            // What was typed while connecting goes in first.
            for input in early {
                if channel.input.send(to_remote(input)).is_err() {
                    return Outcome::Ended(closed_text(None));
                }
            }
            relay(channel, backend).await
        }
        Err(err) => Outcome::Ended(format!("{}：{err}。{}", t("terminal.failed"), t("terminal.retry"))),
    }
}

/// How long the widget gets to report its size before the shell starts at the default.
const FIRST_SIZE_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

/// Waits for the widget's first size report, collecting what is typed meanwhile.
/// `None` when the terminal was closed in the meantime.
async fn wait_for_first_size(backend: &mut TerminalBackend) -> Option<Vec<Input>> {
    let deadline = tokio::time::Instant::now() + FIRST_SIZE_WAIT;
    let mut early = Vec::new();
    loop {
        match tokio::time::timeout_at(deadline, backend.next_input()).await {
            Ok(Some(Input::Resize { .. })) | Err(_) => return Some(early),
            Ok(Some(data)) => early.push(data),
            Ok(None) => return None,
        }
    }
}

/// Waits until the user presses R. `false` when the terminal was closed instead.
async fn wait_for_retry(backend: &mut TerminalBackend) -> bool {
    loop {
        match backend.next_input().await {
            Some(Input::Data(bytes)) if is_retry_key(&bytes) => return true,
            Some(_) => {}
            None => return false,
        }
    }
}

fn is_retry_key(bytes: &[u8]) -> bool {
    matches!(bytes, b"r" | b"R")
}

async fn relay(mut channel: TermChannel, backend: &mut TerminalBackend) -> Outcome {
    loop {
        tokio::select! {
            event = channel.events.recv() => match event {
                Some(TermEvent::Data(bytes)) => {
                    if !backend.feed(&bytes) {
                        return Outcome::Hangup;
                    }
                }
                Some(TermEvent::Closed(reason)) => return Outcome::Ended(closed_text(reason.as_deref())),
                None => return Outcome::Ended(closed_text(None)),
            },
            input = backend.next_input() => match input {
                Some(input) => {
                    if channel.input.send(to_remote(input)).is_err() {
                        return Outcome::Ended(closed_text(None));
                    }
                }
                None => return Outcome::Hangup,
            },
        }
    }
}

fn to_remote(input: Input) -> TermInput {
    match input {
        Input::Data(bytes) => TermInput::Data(bytes),
        Input::Resize { rows, cols } => TermInput::Resize { rows, cols },
    }
}

fn closed_text(reason: Option<&str>) -> String {
    match reason {
        Some(reason) if !reason.is_empty() => format!("{}：{reason}。{}", t("terminal.closed"), t("terminal.retry")),
        _ => format!("{}。{}", t("terminal.closed"), t("terminal.retry")),
    }
}

/// Leaves whatever mode the dead program had put the screen in (a full-screen editor,
/// a hidden cursor, bracketed paste, mouse reporting), so the notice and the next shell start clean.
const LEAVE_MODES: &str = "\x1b[?1049l\x1b[?25h\x1b[?2004l\x1b[?1l\x1b[?1000l\x1b[?1006l\x1b[0m";

/// A line of our own, in dim color; it ends the row so what follows starts on the next.
fn notice(text: &str) -> String {
    format!("\x1b[2;33m[{text}]\x1b[0m\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ExportDir(std::path::PathBuf);

    impl Drop for ExportDir {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }

    fn export_dir() -> ExportDir {
        let dir = std::env::temp_dir().join(format!("xsftp-export-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        ExportDir(dir)
    }

    #[test]
    fn exporting_writes_a_utf8_history_snapshot_to_the_chosen_path() {
        let dir = export_dir();
        let path = dir.0.join("终端导出 with spaces.txt");
        let (link, backend) = TerminalLink::pair(2, 80);
        backend.feed("\x1b[31m红色🙂\x1b[0m\r\nline two\r\nline three".as_bytes());
        link.scroll_to(usize::MAX);
        let before = link.scroll_state();
        let snapshot = link.all_text();
        assert_eq!(link.scroll_state(), before, "exporting must not scroll the terminal");
        backend.feed(b"\r\noutput after the dialog opened");
        let saved = runtime()
            .block_on(write_export(snapshot, Ok(Some(path.clone()))))
            .unwrap();
        assert_eq!(saved, Some(path.clone()));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "红色🙂\nline two\nline three");
    }

    #[test]
    fn cancelling_or_failing_an_export_does_not_report_success() {
        let dir = export_dir();
        let existing = dir.0.join("keep.txt");
        std::fs::write(&existing, "keep original").unwrap();
        assert_eq!(runtime().block_on(write_export("cancelled".into(), Ok(None))).unwrap(), None);
        assert!(runtime().block_on(write_export("cancelled".into(), Err("dialog unavailable".into()))).is_err());
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "keep original");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
        // A directory cannot be overwritten as a text file, regardless of permissions.
        assert!(runtime().block_on(write_export("text".into(), Ok(Some(dir.0.clone())))).is_err());
    }

    #[test]
    fn user_input_maps_to_remote_input() {
        assert_eq!(to_remote(Input::Data(b"ls".to_vec())), TermInput::Data(b"ls".to_vec()));
        assert_eq!(to_remote(Input::Resize { rows: 5, cols: 6 }), TermInput::Resize { rows: 5, cols: 6 });
    }

    #[test]
    fn the_close_notice_names_the_reason_only_when_there_is_one() {
        assert_eq!(closed_text(None), closed_text(Some("")));
        assert!(closed_text(Some("boom")).contains("boom"));
        assert!(closed_text(None).ends_with(t("terminal.retry")));
        assert!(closed_text(Some("boom")).ends_with(t("terminal.retry")));
    }

    #[test]
    fn only_a_lone_r_reconnects() {
        assert!(is_retry_key(b"r"));
        assert!(is_retry_key(b"R"));
        assert!(!is_retry_key(b"rr"));
        assert!(!is_retry_key(b"\r"));
        assert!(!is_retry_key(b"x"));
    }

    #[test]
    fn notices_are_one_line_that_ends_its_row() {
        let text = notice("x");
        assert!(text.contains("[x]"));
        assert!(text.ends_with("\r\n"));
        assert!(!text.starts_with("\r\n"), "the row is chosen by the screen, not by a leading break");
    }
}
