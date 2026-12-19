use std::collections::{HashMap, HashSet};
use std::future::Future;

use dioxus::prelude::*;
use dioxus_core::spawn_forever;
use xsftp_core::archive::ArchiveFormat;
use xsftp_core::{Prompt, Settings, TabModel, TaskView, Theme, ThemeTokens};

use crate::runtime::{self, core};

#[derive(Clone)]
pub struct OpenJob {
    pub name: String,
    pub progress: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub total: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub cancel: tokio_util::sync::CancellationToken,
}

#[derive(Clone, PartialEq, Eq)]
pub struct EditorDoc {
    pub session_id: String,
    pub listing_dir: String,
    pub path: String,
    pub name: String,
    pub text: String,
}

/// An SSH connection waiting for the user's decision on a server's host key.
pub struct TerminalHostKey {
    pub info: xsftp_core::HostKeyInfo,
    pub reply: tokio::sync::oneshot::Sender<bool>,
}

#[derive(Clone)]
pub enum Dialog {
    Rename {
        session_id: String,
        path: String,
        name: String,
        dir: String,
    },
    Mkdir {
        session_id: String,
        parent: String,
        name: String,
    },
    NewFile {
        session_id: String,
        parent: String,
    },
    Delete {
        session_id: String,
        label: String,
        paths: Vec<(String, bool)>,
    },
    Compress {
        session_id: String,
        dir: String,
        names: Vec<String>,
        archive_name: String,
        dest_dir: String,
        format: ArchiveFormat,
    },
    Extract {
        session_id: String,
        archive_path: String,
        archive_name: String,
        dest_dir: String,
    },
    Properties {
        session_id: String,
        listing_dir: String,
        path: String,
        name: String,
        is_dir: bool,
    },
}

#[derive(Clone, Copy)]
pub struct Shell {
    pub window_id: Signal<String>,
    pub tabs: Signal<Vec<TabModel>>,
    pub focus: Signal<String>,
    pub sessions: Signal<Vec<xsftp_core::Session>>,
    pub tasks: Signal<Vec<TaskView>>,
    pub theme: Signal<ThemeTokens>,
    pub themes: Signal<Vec<Theme>>,
    pub settings: Signal<Settings>,
    pub menu: Signal<bool>,
    pub tab_menu: Signal<Option<super::tab_menu::TabMenu>>,
    pub session_manager: Signal<bool>,
    pub dialog: Signal<Option<Dialog>>,
    pub editor: Signal<Option<EditorDoc>>,
    pub host_key: Signal<Option<xsftp_core::HostKeyInfo>>,
    pub terminal_host_key: Signal<Option<TerminalHostKey>>,
    pub opening: Signal<Option<OpenJob>>,
    pub prompt: Signal<Option<Prompt>>,
    pub clip_count: Signal<usize>,
    pub browse_reload: Signal<(u64, ReloadScope)>,
    pub drag_over: Signal<Option<String>>,
    /// A tab or pane being dragged to a new place in the tab layout.
    pub layout_drag: Signal<Option<super::layout_drag::LayoutDrag>>,
    /// Flex weights of the panes, left to right (see [`super::pane_widths`]); empty
    /// while they share the window equally.
    pub pane_widths: Signal<Vec<f64>>,
    /// Collapsed panes keep their normal flex weights and mounted contents.
    pub pane_collapsed: Signal<HashSet<u32>>,
    /// Whether a pane divider is being dragged.
    pub pane_resizing: Signal<bool>,
    /// Sort order and column widths per browser tab; removed when the tab closes.
    pub views: Signal<HashMap<String, super::listing::ListingView>>,
    /// Column widths of the transfer task list (kept for the life of the window).
    pub task_columns: Signal<super::columns::TaskColumns>,
    /// Height of the task dock in pixels; `None` keeps the stylesheet default.
    pub task_height: Signal<Option<f64>>,
    /// Folders each browser tab has left, for the back button; removed when the tab closes.
    pub nav: Signal<HashMap<String, super::history::NavHistory>>,
    /// The entry a browser tab should select and scroll to once its next listing
    /// arrives (the folder just left, after going up or back).
    pub reveal: Signal<HashMap<String, String>>,
    /// The open terminal of each terminal tab. They live here, not in the tab's
    /// component, so a tab moved to another pane keeps its screen and connection.
    pub terminals: Signal<HashMap<String, dioxus_terminal::TerminalLink>>,
    /// One non-modal monitor per remote session; independent of browser tabs.
    pub monitors: Signal<Vec<String>>,
    /// What each browser tab last listed; see [`super::listing_cache`].
    pub listings: Signal<super::listing_cache::ListingCache>,
    pub toast: Signal<Option<String>>,
    pub toast_gen: Signal<u64>,
    pub tick: Signal<u64>,
}

/// Which file lists should fetch again. Navigation does not use this: the
/// browser for that tab is remounted with the new path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReloadScope {
    All,
    Tab(String),
    Dirs(Vec<(String, String)>),
}

impl ReloadScope {
    pub fn matches(&self, tab_id: &str, session_id: &str, path: &str) -> bool {
        match self {
            Self::All => true,
            Self::Tab(id) => id == tab_id,
            Self::Dirs(dirs) => dirs.iter().any(|(session, dir)| session == session_id && dir == path),
        }
    }
}

pub fn reload_browsers(mut shell: Shell, scope: ReloadScope) {
    let next = shell.browse_reload.peek().0.wrapping_add(1);
    shell.browse_reload.set((next, scope));
}

/// Lets file lists that re-mount right now (after a layout change) reuse what
/// they already show instead of listing again.
pub fn keep_listings(mut shell: Shell) {
    shell.listings.write().keep(std::time::Instant::now());
}

pub fn set_alive<T: 'static>(mut signal: Signal<T>, value: T) {
    if let Ok(mut slot) = signal.try_write() {
        *slot = value;
    }
}

pub fn host_key_requests(mut shell: Shell) -> tokio::sync::mpsc::UnboundedSender<TerminalHostKey> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TerminalHostKey>();
    spawn_forever(async move {
        while let Some(challenge) = rx.recv().await {
            loop {
                if challenge.reply.is_closed() { break; }
                let occupied = match shell.terminal_host_key.try_read() {
                    Ok(pending) => pending.is_some(),
                    Err(_) => return,
                };
                if !occupied {
                    shell.terminal_host_key.set(Some(challenge));
                    break;
                }
                futures_timer::Delay::new(std::time::Duration::from_millis(100)).await;
            }
        }
    });
    tx
}

pub fn spawn_core<T, F, U>(work: F, mut apply: U)
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
    U: FnMut(T) + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    runtime::runtime().spawn(async move {
        let _ = tx.send(work.await);
    });
    spawn_forever(async move {
        if let Ok(value) = rx.await {
            apply(value);
        }
    });
}

pub fn spawn_core_cancellable<T, F, U>(work: F, mut apply: U) -> tokio_util::sync::CancellationToken
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
    U: FnMut(T) + 'static,
{
    let cancel = tokio_util::sync::CancellationToken::new();
    let pending = cancel.clone();
    let completed = cancel.clone();
    spawn_core(async move {
        tokio::select! {
            biased;
            _ = pending.cancelled() => None,
            result = work => Some(result),
        }
    }, move |result| {
        if !completed.is_cancelled() {
            if let Some(result) = result { apply(result); }
        }
    });
    cancel
}

pub fn persist_tabs(mut shell: Shell) {
    let id = shell.window_id.read().clone();
    let mut tabs = shell.tabs.read().clone();
    let mut order = HashMap::<String, i32>::new();
    for tab in tabs.iter_mut() {
        tab.window_id = id.clone();
        tab.pane = xsftp_core::normalize_pane(&tab.pane);
        let slot = order.entry(tab.pane.clone()).or_insert(0);
        tab.sort_index = *slot;
        *slot += 1;
    }
    shell.tabs.set(tabs.clone());
    let saved = super::layout::persistable(&tabs);
    spawn_core(
        async move { core().save_tabs(&id, &saved).await },
        |_| {},
    );
}

const TOAST_SECS: u64 = 4;

pub fn show_error(shell: Shell, text: impl Into<String>) {
    show_toast(shell, text, TOAST_SECS);
}

pub fn copy_text(shell: Shell, text: String) {
    if text.is_empty() { return; }
    finish_copy(shell, crate::platform::clipboard::write_text(text));
}

pub fn finish_copy(mut shell: Shell, request: crate::platform::clipboard::Request<()>) {
    // Copying text replaces a previous file selection, as it does in the OS.
    core().set_clipboard(xsftp_core::ClipOp::Copy, Vec::new());
    shell.clip_count.set(0);
    spawn_core(async move { crate::platform::clipboard::receive(request).await }, move |result| {
        match result {
            Ok(()) => show_toast(shell, crate::i18n::tr("Copied to clipboard"), TOAST_SECS),
            Err(error) => show_error(shell, error),
        }
    });
}

/// Shows `text` in the toast for `secs` seconds; a newer toast replaces it.
pub fn show_toast(mut shell: Shell, text: impl Into<String>, secs: u64) {
    let generation = shell.toast_gen.peek().wrapping_add(1);
    shell.toast_gen.set(generation);
    shell.toast.set(Some(text.into()));
    spawn_forever(async move {
        futures_timer::Delay::new(std::time::Duration::from_secs(secs)).await;
        if *shell.toast_gen.peek() == generation {
            shell.toast.set(None);
        }
    });
}
