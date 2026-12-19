use crate::i18n::{live, live_title, localized, tf, tr};
use std::collections::BTreeSet;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;
use xsftp_core::{
    engine::DirectoryWatch, paths, ClipItem, ClipOp, DirEntry, Error, Session, LOCAL_SESSION_ID,
    PROTOCOL_FTP, PROTOCOL_SFTP,
};
use zgui::geom::{Css, CssPx, Rect};
use zgui::prelude::*;
use zgui::reactive::ArcRwSignal;
use zgui::vocab::PointerButton;
use zgui_ui::prelude::*;
use zgui_ui_icons::prelude::*;
use zgui_ui_icons::set::{
    arrow::{ARROW_DOWN, ARROW_LEFT, ARROW_RIGHT, ARROW_UP},
    mark::CROSS,
    ui::SEARCH,
};
use zgui_ui_primitives::Binding;

use super::{
    dialogs::{copy_text, FileAction, FileDialog},
    editor::{self, EditRequest},
    file_icon::glyph,
    history::{entry_left_behind, NavHistory},
    state::{verify_host, Tab, Workbench},
};
use crate::file_icon::{kind_for, FileIconKind};
use crate::platform::{
    self,
    clipboard::{self, Contents},
    Opener,
};

mod columns;
mod drag;
mod marquee;
use columns::{ColumnHeaderProps, ColumnWidths};
pub(super) use drag::FileDrag;
pub(super) use marquee::Marquee;

const ROW_HEIGHT: f32 = 32.0;
const DRAG_DISTANCE: f32 = 4.0;
const COPY: zgui_ui_icons::IconData = zgui_ui_icons::IconData::new(
    "copy",
    24.0,
    "M8 7H21V22H8Z M10 9V20H19V9Z M3 2H16V5H14V4H5V15H6V17H3Z",
);
pub const COPY_ICON: zgui_ui_icons::IconData = COPY;
const RELOAD: zgui_ui_icons::IconData = zgui_ui_icons::IconData::new(
    "reload",
    24.0,
    "M19 7V3H21V11H13V9H17.8A7 7 0 1 0 18 15H20.2A9 9 0 1 1 19 7Z",
);
const FOLDER_ADD: IconData = IconData::new(
    "folder-add",
    24.0,
    "M2 5H10L12 7H22V20H2Z M11 9V12H8V14H11V17H13V14H16V12H13V9Z",
);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Name,
    Size,
    Modified,
}

#[derive(Clone, PartialEq, Eq)]
enum Navigation {
    Go(String),
    Back(String),
    Reload,
    Reconnect,
}

struct TransferRefresh {
    watch: DirectoryWatch,
    earliest: Instant,
}

/// Directory state belongs to the tab. Its viewport can be rebuilt in a different pane.
#[derive(Clone)]
pub(super) struct BrowserState {
    address: ArcRwSignal<String>,
    history: ArcRwSignal<NavHistory>,
    listing: ArcRwSignal<Option<(u64, Vec<DirEntry>)>>,
    transfers: ArcRwSignal<Option<TransferRefresh>>,
    chosen: ArcRwSignal<BTreeSet<String>>,
    anchor: ArcRwSignal<Option<usize>>,
    order: ArcRwSignal<(Sort, bool)>,
    columns: ArcRwSignal<ColumnWidths>,
    scroll: ArcRwSignal<f32>,
    mounted: ArcRwSignal<Option<Browser>>,
}

impl BrowserState {
    pub(super) fn new(path: &str) -> Self {
        Self {
            address: ArcRwSignal::new(path.to_owned()),
            history: ArcRwSignal::new(NavHistory::default()),
            listing: ArcRwSignal::new(None),
            transfers: ArcRwSignal::new(None),
            chosen: ArcRwSignal::new(BTreeSet::new()),
            anchor: ArcRwSignal::new(None),
            order: ArcRwSignal::new((Sort::Name, true)),
            columns: ArcRwSignal::new(ColumnWidths::default()),
            scroll: ArcRwSignal::new(0.0),
            mounted: ArcRwSignal::new(None),
        }
    }

    pub(super) fn refresh_transfers(&self, now: Instant) {
        let due = self.transfers.with_untracked(|refresh| {
            refresh
                .as_ref()
                .is_some_and(|r| r.watch.has_changed() && now >= r.earliest)
        });
        if due {
            if let Some(browser) = self.mounted.get_untracked() {
                browser.refresh_listing(now);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Browser {
    app: Workbench,
    tab: StoredValue<Tab, LocalStorage>,
    session: StoredValue<Session, LocalStorage>,
    address: RwSignal<String>,
    history: RwSignal<NavHistory>,
    listing: RwSignal<Option<(u64, Vec<DirEntry>)>>,
    transfers: RwSignal<Option<TransferRefresh>>,
    chosen: RwSignal<BTreeSet<String>>,
    anchor: RwSignal<Option<usize>>,
    order: RwSignal<(Sort, bool)>,
    columns: RwSignal<ColumnWidths>,
    scroll: RwSignal<f32>,
    filter: RwSignal<String, LocalStorage>,
    filter_open: RwSignal<bool>,
    filter_input: NodeRef,
    sort_rows: Memo<Vec<usize>>,
    requested: RwSignal<(u64, Navigation), LocalStorage>,

    ticket: StoredValue<Option<CancellationToken>, LocalStorage>,
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>, LocalStorage>,
    viewport: NodeRef,
    viewport_focus: NodeRef,
    drag: FileDrag,
    marquee: Marquee,
    marquee_box: RwSignal<Option<Rect<CssPx, Css>>>,
}

impl Browser {
    fn new(app: Workbench, tab: Tab, session: Session) -> Self {
        let initial = tab.path.get_untracked();
        let saved = tab.browser.clone().expect("browser tab state");
        let mounted = saved.mounted;
        let listing = RwSignal::from(saved.listing);
        let order = RwSignal::from(saved.order);
        let filter = RwSignal::new_local(String::new());
        let filter_open = RwSignal::new(false);
        let filter_input = NodeRef::new();
        let sort_rows = Memo::new(move |_| {
            let (sort, ascending) = order.get();
            let needle = filter.with(|value| value.trim().to_lowercase());
            listing.with(|listing| {
                let Some((_, items)) = listing else {
                    return Vec::new();
                };
                let mut indexes: Vec<_> = (0..items.len())
                    .filter(|&i| {
                        needle.is_empty() || items[i].name.to_lowercase().contains(&needle)
                    })
                    .collect();
                indexes.sort_by(|&a, &b| {
                    let (a, b) = (&items[a], &items[b]);
                    b.is_dir.cmp(&a.is_dir).then_with(|| {
                        let order = match sort {
                            Sort::Name => a.name.cmp(&b.name),
                            Sort::Size => a.size.cmp(&b.size),
                            Sort::Modified => a.modified.cmp(&b.modified),
                        };
                        (if ascending { order } else { order.reverse() })
                            .then_with(|| a.name.cmp(&b.name))
                    })
                });
                indexes
            })
        });
        let state = Self {
            app,
            listing,
            transfers: saved.transfers.into(),
            order,
            columns: saved.columns.into(),
            filter,
            filter_open,
            filter_input,
            sort_rows,
            tab: StoredValue::new_local(tab),
            session: StoredValue::new_local(session),
            address: saved.address.into(),
            history: saved.history.into(),
            chosen: saved.chosen.into(),
            anchor: saved.anchor.into(),
            scroll: saved.scroll.into(),
            requested: RwSignal::new_local((0, Navigation::Go(initial))),

            ticket: StoredValue::new_local(None),
            busy: RwSignal::new(false),
            error: RwSignal::new_local(None),
            viewport: NodeRef::new(),
            viewport_focus: NodeRef::new(),
            drag: FileDrag::current(),
            marquee: Marquee::current(),
            marquee_box: RwSignal::new(None),
        };
        let (pane, id) = state.tab.with_value(|tab| (tab.pane, tab.id.clone()));
        let cached_revision = state
            .listing
            .with_untracked(|listing| listing.as_ref().map(|(revision, _)| *revision));
        let mut restore_scroll = Some(state.scroll.get_untracked());
        // Keep the asynchronous owner independent of the render effect: rebuilding the
        // effect also cleans up resources created by its previous run.
        let (load, mut pending) = tokio::sync::watch::channel(None);
        super::track(move || {
            let (sequence, navigation) = state.requested.get();
            let revision = app.revision.get();
            let visible =
                app.selected(pane, &id) && !app.collapsed.with(|panes| panes.contains(&pane));
            let mounted = state.viewport.get().is_some();
            if visible && mounted {
                load.send_replace(Some((sequence, revision, navigation, state.busy.get())));
            } else {
                state.marquee.finish_browser(state);
            }
        });
        spawn_local(async move {
            let (mut request_seen, mut revision_seen) =
                (cached_revision.map(|_| 0), cached_revision);
            loop {
                let next = pending.borrow_and_update().clone();
                if let Some((sequence, revision, nav, loading)) = next {
                    if let Some(offset) = restore_scroll.take().filter(|offset| *offset > 0.0) {
                        state.scroll_to(offset);
                    }
                    let new = request_seen != Some(sequence);
                    if new || (!loading && revision_seen != Some(revision)) {
                        request_seen = Some(sequence);
                        revision_seen = Some(revision);
                        state.fetch(if new { nav } else { Navigation::Reload }, revision);
                    }
                }
                if pending.changed().await.is_err() {
                    break;
                }
            }
        });
        mounted.set(Some(state));
        on_cleanup_local(move || {
            state.marquee.finish_browser(state);
            // Moving a tab can mount its new viewport before disposing of the old one.
            mounted.update(|current| {
                if current.is_some_and(|browser| browser.viewport == state.viewport) {
                    *current = None;
                }
            });
            state.ticket.try_update_value(|slot| {
                if let Some(token) = slot.take() {
                    token.cancel();
                }
            });
        });
        state
    }

    fn request(self, navigation: Navigation) {
        if matches!(navigation, Navigation::Go(_) | Navigation::Back(_)) {
            self.filter.set(String::new());
            self.filter_open.set(false);
        }
        self.requested.update(|(sequence, request)| {
            *sequence = sequence.wrapping_add(1);
            *request = navigation;
        });
    }

    fn show_filter(self) {
        self.filter_open.set(true);
        let input = self.filter_input;
        spawn_local(async move {
            tokio::time::sleep(Duration::from_millis(24)).await;
            input.focus();
        });
    }

    fn close_filter(self) {
        self.filter.set(String::new());
        self.filter_open.set(false);
        self.viewport_focus.focus();
    }

    fn path(self) -> String {
        self.tab.with_value(|tab| tab.path.get_untracked())
    }

    fn begin_read(self) -> CancellationToken {
        let token = CancellationToken::new();
        self.ticket.update_value(|slot| {
            if let Some(old) = slot.replace(token.clone()) {
                old.cancel();
            }
        });
        token
    }

    fn finish_read(self, token: &CancellationToken) -> bool {
        if token.is_cancelled() {
            return false;
        }
        self.ticket.try_update_value(|slot| *slot = None).is_some()
    }

    fn fetch(self, navigation: Navigation, revision: u64) {
        let token = self.begin_read();
        self.error.set(None);
        self.busy.set(true);
        let session = self.session.get_value();
        let current = self.path();
        let target = match &navigation {
            Navigation::Go(path) | Navigation::Back(path) => path.clone(),
            _ => current.clone(),
        };
        let reconnect = navigation == Navigation::Reconnect;
        let core = self.app.core();
        let hosts = self.app.hosts.get_value();
        let caller = token.clone();
        self.app.scope(async move {
            let protocol = session.protocol.clone();
            let typed = self.address.get_untracked();
            let result = background(async move {
                if reconnect {
                    core.registry.invalidate(&session.id);
                }
                tokio::select! {
                    _ = token.cancelled() => Err(Error::Cancelled),
                    result = verify_host(&core, &hosts, || async {
                        let path = if session.is_local() && paths::is_windows_drive_list(&target) {
                            target.clone()
                        } else {
                            core.resolve_home(&session.id, &target).await?
                        };
                        let watch = core.engine.watch_directory(&session, &path);
                        let entries = core.list_dir(&session.id, &path).await?;
                        Ok((path, entries, watch))
                    }) => result,
                }
            })
            .await;
            if !self.finish_read(&caller) {
                return;
            }
            self.busy.set(false);
            match result {
                Ok((path, entries, watch)) => {
                    self.transfers.set(Some(TransferRefresh {
                        watch,
                        earliest: Instant::now(),
                    }));
                    self.marquee.finish_browser(self);
                    let moved = path != current;
                    let left = if moved {
                        self.history.update(|history| match navigation {
                            Navigation::Back(_) => {
                                history.back();
                            }
                            _ => history.leave(&current),
                        });
                        self.tab.with_value(|tab| tab.path.set(path.clone()));
                        let left = entry_left_behind(&protocol, &current, &path);
                        self.chosen.set(left.clone().into_iter().collect());
                        self.anchor.set(None);
                        self.app.persist();
                        left
                    } else {
                        self.retain_selection(&entries);
                        None
                    };
                    if self.address.with_untracked(|address| address == &typed) {
                        self.address.set(path);
                    }
                    self.listing.set(Some((revision, entries)));
                    if moved {
                        let offset = left.and_then(|path| self.row_for_path(&path)).unwrap_or(0)
                            as f32
                            * ROW_HEIGHT;
                        self.scroll.set(offset);
                        self.scroll_to(offset);
                    }
                }
                Err(Error::Cancelled) => {
                    self.error.set(Some({ tr("Connection cancelled") }.into()))
                }
                Err(error) => self
                    .error
                    .set(Some(crate::i18n::message(&error.to_string()))),
            }
        });
    }

    fn row_for_path(self, path: &str) -> Option<usize> {
        self.sort_rows.with_untracked(|indexes| {
            self.with_entries_untracked(|items| indexes.iter().position(|&i| items[i].path == path))
        })
    }

    fn retain_selection(self, entries: &[DirEntry]) {
        if !self.chosen.with_untracked(BTreeSet::is_empty) {
            let present: BTreeSet<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
            self.chosen
                .update(|chosen| chosen.retain(|path| present.contains(path.as_str())));
        }
    }

    fn interacting(self) -> bool {
        self.drag.in_progress() || self.marquee.in_progress(self)
    }

    // Never enter the foreground loading state for a transfer. Explicit navigation
    // cancels this read just like any other, and gets exclusive use of the address bar.
    fn refresh_listing(self, now: Instant) {
        if self.ticket.with_value(Option::is_some) || self.interacting() {
            return;
        }
        let core = self.app.core();
        let path = self.path();
        let (id, watch) = self.session.with_value(|session| {
            (
                session.id.clone(),
                core.engine.watch_directory(session, &path),
            )
        });
        let token = self.begin_read();
        let caller = token.clone();
        self.app.scope(async move {
            let result = background(async move {
                tokio::select! {
                    _ = token.cancelled() => Err(Error::Cancelled),
                    result = core.list_dir(&id, &path) => result,
                }
            })
            .await;
            // A gesture may have started while the server was answering. Leave the
            // old watch dirty so the next tick retries after the button is released.
            if !self.finish_read(&caller) || self.interacting() {
                return;
            }
            // Show the first change promptly, then batch sustained writes per directory.
            self.transfers.set(Some(TransferRefresh {
                watch,
                earliest: now + Duration::from_secs(1),
            }));
            let entries = match result {
                Ok(entries) => entries,
                Err(error) => {
                    tracing::warn!(%error, "could not refresh directory after transfer");
                    return;
                }
            };
            if self.with_entries_untracked(|old| old == entries) {
                return;
            }
            let anchor = self
                .anchor
                .get_untracked()
                .and_then(|i| self.item_untracked(i));
            self.retain_selection(&entries);
            self.listing.update(|listing| {
                if let Some((_, items)) = listing {
                    *items = entries;
                }
            });
            self.anchor
                .set(anchor.and_then(|entry| self.row_for_path(&entry.path)));
        });
    }

    fn scroll_to(self, y: f32) {
        use zgui::geom::{DevicePx, Point};
        self.viewport.scroll_to(
            ScrollTarget::Offset(Point::new(
                DevicePx(0.0),
                DevicePx(y * self.viewport.scale()),
            )),
            ScrollBehavior::Instant,
        );
    }

    fn with_entries<T>(self, read: impl FnOnce(&[DirEntry]) -> T) -> T {
        self.listing.with(|listing| {
            read(
                listing
                    .as_ref()
                    .map_or(&[], |(_, entries)| entries.as_slice()),
            )
        })
    }

    fn with_entries_untracked<T>(self, read: impl FnOnce(&[DirEntry]) -> T) -> T {
        self.listing.with_untracked(|listing| {
            read(
                listing
                    .as_ref()
                    .map_or(&[], |(_, entries)| entries.as_slice()),
            )
        })
    }

    fn go_address(self) {
        let path = self.address.get_untracked().trim().to_owned();
        let proto = self.session.with_value(|session| session.protocol.clone());
        let target = address_target(&proto, &self.path(), &path);
        self.request(Navigation::Go(target));
    }

    fn back(self) {
        let previous = self
            .history
            .with_untracked(|history| history.clone().back());
        if let Some(path) = previous {
            self.request(Navigation::Back(path));
        }
    }

    fn up(self) {
        let path = self.path();
        if let Some(parent) = self
            .session
            .with_value(|session| paths::parent(&session.protocol, &path))
        {
            self.request(Navigation::Go(parent));
        }
    }

    fn item(self, index: usize) -> Option<DirEntry> {
        self.sort_rows.with(|indices| {
            indices
                .get(index)
                .and_then(|&index| self.with_entries(|items| items.get(index).cloned()))
        })
    }

    fn item_untracked(self, index: usize) -> Option<DirEntry> {
        self.sort_rows.with_untracked(|indices| {
            indices
                .get(index)
                .and_then(|&index| self.with_entries_untracked(|items| items.get(index).cloned()))
        })
    }

    fn pick(self, index: usize, range: bool, additive: bool, secondary: bool) -> bool {
        let Some(entry) = self.item_untracked(index) else {
            return false;
        };
        self.viewport_focus.focus();
        let path = entry.path;
        if secondary && self.chosen.with_untracked(|paths| paths.contains(&path)) {
            return true;
        }
        if let Some(anchor) = self.anchor.get_untracked().filter(|_| range) {
            let paths = self.sort_rows.with_untracked(|indexes| {
                self.with_entries_untracked(|items| {
                    (index.min(anchor)..=index.max(anchor))
                        .filter_map(|index| indexes.get(index))
                        .filter_map(|&index| items.get(index))
                        .map(|entry| entry.path.clone())
                        .collect::<Vec<_>>()
                })
            });
            self.chosen.update(|chosen| {
                if !additive {
                    chosen.clear();
                }
                chosen.extend(paths);
            });
        } else {
            self.chosen.update(|chosen| {
                if additive && !secondary {
                    if !chosen.remove(&path) {
                        chosen.insert(path);
                    }
                } else {
                    chosen.clear();
                    chosen.insert(path);
                }
            });
            self.anchor.set(Some(index));
        }
        true
    }

    fn select_all(self) {
        self.chosen.set(self.with_entries_untracked(|entries| {
            entries.iter().map(|entry| entry.path.clone()).collect()
        }));
    }

    fn selected(self) -> Vec<DirEntry> {
        self.chosen.with_untracked(|chosen| {
            self.with_entries_untracked(|entries| {
                entries
                    .iter()
                    .filter(|entry| chosen.contains(&entry.path))
                    .cloned()
                    .collect()
            })
        })
    }

    fn copy(self, op: ClipOp) {
        let entries = self.selected();
        if entries.is_empty() {
            return;
        }
        let id = self.session.with_value(|session| session.id.clone());
        let clipboard = clipboard::claim_internal(
            entries
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        );
        self.app.core().set_clipboard(op, clip_items(&id, &entries));
        self.app.scope(async move {
            if let Err(error) = clipboard::receive(clipboard).await {
                self.app.error(error);
            }
        });
    }

    fn paste(self, folder: Option<String>) {
        let request = clipboard::read();
        let core = self.app.core();
        let id = self.session.with_value(|session| session.id.clone());
        let dir = folder.unwrap_or_else(|| self.path());
        self.app.run(
            async move {
                match clipboard::receive(request).await.map_err(Error::message)? {
                    Contents::Files(paths) => {
                        core.import_local_paths(&paths, &id, &dir).await?;
                    }
                    Contents::Internal => core.paste(&id, &dir).await?,
                    Contents::Empty => return Err(Error::message(tr("No files in the clipboard"))),
                }
                Ok(())
            },
            move |()| self.app.refresh_tasks(),
        );
    }

    fn import(self, files: Vec<std::path::PathBuf>) {
        if files.is_empty() {
            return;
        }
        let core = self.app.core();
        let id = self.session.with_value(|session| session.id.clone());
        let dir = self.path();
        self.app.run(
            async move { core.import_local_paths(&files, &id, &dir).await },
            move |_| self.app.refresh_tasks(),
        );
    }

    fn command(self, action: FileAction) {
        self.app.command.set(Some(FileDialog {
            action,
            session: self.session.get_value(),
            directory: self.path(),
            entries: match action {
                FileAction::Mkdir | FileAction::Create => Vec::new(),
                _ => self.selected(),
            },
        }));
    }

    fn open(self, entry: DirEntry, opener: Opener) {
        if entry.is_dir {
            self.request(Navigation::Go(entry.path));
            return;
        }
        if opener == Opener::Default && xsftp_core::text::is_recognized_text(&entry.name) {
            self.edit(entry);
            return;
        }
        let session = self.session.get_value();
        let core = self.app.core();
        let hosts = self.app.hosts.get_value();
        let name = paths::sanitize_file_name(&entry.name);
        let path = entry.path;
        self.app.run(
            async move {
                let opener = if opener == Opener::Chooser && !platform::uses_system_chooser() {
                    let Some(program) = platform::pick_program().await.map_err(Error::message)?
                    else {
                        return Ok(());
                    };
                    Opener::Program(program)
                } else {
                    opener
                };
                let local = if session.is_local() {
                    path.into()
                } else {
                    let folder = core
                        .data_dir
                        .join("open")
                        .join(uuid::Uuid::new_v4().to_string());
                    tokio::fs::create_dir_all(&folder).await?;
                    let local = folder.join(name);
                    verify_host(&core, &hosts, || async {
                        core.download_open(
                            &session.id,
                            &path,
                            &local,
                            &AtomicU64::new(0),
                            &AtomicU64::new(0),
                            &CancellationToken::new(),
                        )
                        .await
                    })
                    .await?;
                    local
                };
                platform::open(&opener, &local).map_err(Error::message)
            },
            |_| {},
        );
    }

    fn open_terminal(self, startup: Option<String>) {
        let session = self.session.get_value();
        let pane = self.tab.with_value(|tab| tab.pane);
        self.app.open_terminal(pane, &session, self.path(), startup);
    }

    fn edit(self, entry: DirEntry) {
        if !entry.is_dir {
            editor::open(
                self.app,
                EditRequest {
                    session: self.session.with_value(|session| session.id.clone()),
                    path: entry.path,
                },
            );
        }
    }

    fn download(self) {
        let items = clip_items(
            &self.session.with_value(|session| session.id.clone()),
            &self.selected(),
        );
        if items.is_empty() {
            return;
        }
        let core = self.app.core();
        self.app.run(
            async move {
                let Some(dir) = platform::pick_folder(tr("Choose download location"))
                    .await
                    .map_err(Error::message)?
                else {
                    return Ok(());
                };
                core.transfer(
                    ClipOp::Copy,
                    &items,
                    LOCAL_SESSION_ID,
                    &dir.to_string_lossy(),
                )
                .await
            },
            move |_| self.app.refresh_tasks(),
        );
    }

    fn delete(self) {
        let items: Vec<_> = self
            .selected()
            .into_iter()
            .map(|entry| (entry.path, entry.is_dir))
            .collect();
        if items.is_empty() {
            return;
        }
        if self
            .app
            .app
            .settings
            .with_untracked(|settings| settings.confirm_delete)
        {
            self.command(FileAction::Delete);
        } else {
            let session = self.session.with_value(|session| session.id.clone());
            let core = self.app.core();
            self.app.run(
                async move { core.delete_paths(&session, &items).await },
                move |_| self.app.refresh_tasks(),
            );
        }
    }

    fn key(self, event: &mut EventCx<'_, zgui::view::events::KeyDown>) {
        let key = event
            .key_without_modifiers
            .as_str()
            .or_else(|| event.key.as_str())
            .unwrap_or("");
        let primary = event.modifiers.control() || event.modifiers.meta();
        if primary && key.eq_ignore_ascii_case("a") {
            self.select_all();
        } else if primary && key.eq_ignore_ascii_case("f") {
            self.show_filter();
        } else if primary && key.eq_ignore_ascii_case("c") {
            self.copy(ClipOp::Copy);
        } else if primary && key.eq_ignore_ascii_case("x") {
            self.copy(ClipOp::Cut);
        } else if primary && key.eq_ignore_ascii_case("v")
            || event.modifiers.shift() && key == "Insert"
        {
            self.paste(None);
        } else {
            match key {
                "Delete" => self.delete(),
                "F2" if self.selected().len() == 1 => self.command(FileAction::Rename),
                "F5" => self.request(Navigation::Reconnect),
                "Backspace" => self.back(),
                "Escape" => {
                    if self.filter_open.get_untracked()
                        || !self.filter.with_untracked(String::is_empty)
                    {
                        self.close_filter();
                    } else {
                        self.chosen.update(|chosen| chosen.clear());
                        self.anchor.set(None);
                    }
                }
                "Enter" => {
                    if let Some(entry) = self.selected().into_iter().next() {
                        self.open(entry, Opener::Default);
                    }
                }
                "ArrowDown" | "ArrowUp" => {
                    let count = self.sort_rows.with_untracked(Vec::len);
                    if count == 0 {
                        return;
                    }
                    let at = self.anchor.get_untracked();
                    let next = if key == "ArrowDown" {
                        at.map_or(0, |at| at.saturating_add(1)).min(count - 1)
                    } else {
                        at.unwrap_or(0).saturating_sub(1).min(count - 1)
                    };
                    self.pick(next, event.modifiers.shift(), primary, false);
                    let scale = self.viewport.scale();
                    if let Some(area) = self.viewport.window_bounds() {
                        let top = self.viewport.scroll_offset().y.0 / scale;
                        let bottom = top + area.size.height.0 / scale;
                        let row = next as f32 * ROW_HEIGHT;
                        if row < top {
                            self.scroll_to(row);
                        } else if row + ROW_HEIGHT > bottom {
                            self.scroll_to(top + (row + ROW_HEIGHT - bottom));
                        }
                    }
                }
                _ => return,
            }
        }
        event.prevent_default();
        event.stop_propagation();
    }
}

fn address_target(protocol: &str, current: &str, path: &str) -> String {
    if path.is_empty() {
        paths::root(protocol)
    } else if !matches!(paths::home_spec(path), paths::HomeSpec::Path(_))
        || if paths::is_remote(protocol) {
            path.starts_with('/')
        } else {
            std::path::Path::new(path).is_absolute()
        }
    {
        path.to_owned()
    } else {
        paths::join(protocol, current, path)
    }
}

fn clip_items(id: &str, entries: &[DirEntry]) -> Vec<ClipItem> {
    entries
        .iter()
        .map(|entry| ClipItem {
            session_id: id.into(),
            name: entry.name.clone(),
            path: entry.path.clone(),
            is_dir: entry.is_dir,
            size: entry.size,
        })
        .collect()
}

#[component]
pub fn Directory(tab: Tab) -> impl IntoView {
    let app = Workbench::current();
    let Some(session) = app.app.session(&tab.session) else {
        return AnyView::new(
            view! { box(class = "empty-state") { {tr("This session was deleted")} } },
        );
    };
    let pane = tab.pane;
    let browser = Browser::new(app, tab, session);
    let header_viewport = NodeRef::new();
    let position = browser.viewport.observe_scroll();
    super::track(move || {
        let position = position.get();
        if header_viewport.get().is_some() {
            header_viewport.scroll_to(
                ScrollTarget::Offset(zgui::geom::Point::new(
                    position.offset.x,
                    zgui::geom::DevicePx(0.0),
                )),
                ScrollBehavior::Instant,
            );
        }
    });
    let scrollbars = columns::ListScrollbars::new(browser.viewport);
    let column_styles = columns::styles(browser.columns);
    let count = Signal::derive_local(move || browser.sort_rows.with(Vec::len));
    let total_count = Signal::derive_local(move || {
        browser
            .listing
            .with(|listing| listing.as_ref().map_or(0, |(_, items)| items.len()))
    });
    let has_filter = move || !browser.filter.with(|value| value.trim().is_empty());
    let menu_on_name = RwSignal::new_local(false);
    let can_back = Signal::derive_local(move || !browser.history.with(NavHistory::can_go_back));
    let address = Binding::controlled(
        Signal::derive_local(move || browser.address.get()),
        move |value| browser.address.set(value),
    );
    AnyView::new(view! {
        column(class = "directory", {..column_styles},
            on:drop = move |event| {
                app.focused.set(pane);
                browser.import(event.paths.clone());
            }
        ) {
            row(class = "address-bar") {
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = live_title("Back"), a11y:label = live("Back"),
                    disabled = can_back, on:click = move |_| browser.back()
                ) { Icon(icon = ARROW_LEFT, size = IconSize::Sm) }
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = live_title("Up"), a11y:label = live("Up"),
                    on:click = move |_| browser.up()
                ) { Icon(icon = ARROW_UP, size = IconSize::Sm) }
                Input(value = address, label = {tr("Address")}, class = "address",
                    on:key_down = move |event| if matches!(event.key.as_str(), Some("Enter")) {
                        browser.go_address();
                        event.prevent_default();
                    }
                )
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Outline, attr:title = live_title("Go to address"), a11y:label = live("Go to address"),
                    on:click = move |_| browser.go_address()
                ) { Icon(icon = ARROW_RIGHT, size = IconSize::Sm) }
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = live_title("Filter current directory (Ctrl+F)"), a11y:label = live("Filter current directory"),
                    on:click = move |_| if browser.filter_open.get_untracked() { browser.close_filter() } else { browser.show_filter() }
                ) { Icon(icon = SEARCH, size = IconSize::Sm) }
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = live_title("New folder"), a11y:label = live("New folder"),
                    on:click = move |_| browser.command(FileAction::Mkdir)
                ) { Icon(icon = FOLDER_ADD, size = IconSize::Sm) }
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = live_title("Reconnect and refresh"), a11y:label = live("Refresh"),
                    on:click = move |_| browser.request(Navigation::Reconnect)
                ) { Icon(icon = RELOAD, size = IconSize::Sm) }
            }
            if move || browser.filter_open.get() {
                row(class = "file-filter-bar") {
                    {{localized(move || view! {
                        Input(value = browser.filter, node_ref = browser.filter_input,
                            label = {tr("Filter current directory")}, placeholder = {tr("Filter this folder by filename…")}, class = "address",
                            on:key_down = move |event| match event.key.as_str() {
                                Some("Escape") => { browser.close_filter(); event.prevent_default(); }
                                Some("Enter") => { browser.viewport_focus.focus(); event.prevent_default(); }
                                _ => {}
                            }
                        )
                    })}}
                    text(class = "muted") {{move || format!("{} / {}", count.get(), total_count.get())}}
                    Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = live_title("Close filter"), a11y:label = live("Close filter"),
                        on:click = move |_| browser.close_filter()
                    ) { Icon(icon = CROSS, size = IconSize::Sm) }
                }
            }
            box(class = "file-columns-viewport", node_ref = header_viewport,
                on:wheel = move |event| {
                    let delta = event.delta.to_pixels(zgui::geom::CssPx(ROW_HEIGHT));
                    let scale = browser.viewport.scale();
                    browser.viewport.scroll_to(
                        ScrollTarget::By(zgui::geom::Point::new(zgui::geom::DevicePx(delta.width.0 * scale), zgui::geom::DevicePx(delta.height.0 * scale))),
                        ScrollBehavior::Instant,
                    );
                    event.prevent_default();
                },
                style:width = move || {
                    let width = position.get().scrollport.width.0 / browser.viewport.scale().max(0.01);
                    Some(if width > 0.0 { format!("{width}px") } else { "100%".into() })
                }
            ) {
                {{localized(move || view! {
                    row(class = "file-columns") {
                        ColumnHeader(browser = browser, column = Sort::Name, label = {tr("Name")}, class = "file-name")
                        ColumnHeader(browser = browser, column = Sort::Size, label = {tr("Size")}, class = "file-size")
                        ColumnHeader(browser = browser, column = Sort::Modified, label = {tr("Modified")}, class = "file-date")
                    }
                })}}
            }
            if move || browser.busy.get() {
                box(class = "directory-loading-bar", a11y:hidden = true) {}
            }
            ContextMenu {
                ContextMenuTrigger(class = "files-region",
                    // Only a hit in a row's name cell opts into file actions.
                    on:pointer_down:capture = move |event| {
                        if event.button == Some(PointerButton::Secondary) { menu_on_name.set(false); }
                    },
                    on:context_menu:capture = move |_| menu_on_name.set(false)
                ) {
                    box(class = "file-focus", class:loading = move || browser.busy.get(),
                        node_ref = browser.viewport_focus, tabindex = Focus::Sequential,
                        on:key_down = move |event| browser.key(event)) {
                        VirtualList(count = count, row_size = ROW_HEIGHT, node_ref = browser.viewport, class = "file-list",
                            label = {tr("File list")},
                            on:pointer_down:capture = move |event| {
                                if scrollbars.press(event) {
                                    event.capture_pointer();
                                    event.prevent_default();
                                    event.stop_immediate_propagation();
                                }
                            },
                            on:pointer_move:capture = move |event| {
                                if scrollbars.advance(event) {
                                    event.prevent_default();
                                    event.stop_immediate_propagation();
                                }
                            },
                            on:pointer_up:capture = move |event| {
                                if scrollbars.finish(event.id) {
                                    event.release_pointer();
                                    event.prevent_default();
                                    event.stop_immediate_propagation();
                                }
                            },
                            on:pointer_cancel = move |event| {
                                if scrollbars.finish(event.id) { event.release_pointer(); }
                            },
                            on:pointer_down = move |event| {
                                browser.viewport_focus.focus();
                                browser.marquee.arm(browser, event, event.modifiers);
                            },
                            on:pointer_up = move |event| browser.drag.drop_on(browser, event, || None),
                            on:scroll = move |event| {
                                let offset = event.offset.y.0;
                                browser.scroll.set(offset);
                                browser.marquee.scrolled(browser, offset);
                            },
                            row = move |index: usize| view! { FileRow(browser = browser, index = index, menu_on_name = menu_on_name) }
                        )
                        if move || browser.marquee_box.with(Option::is_some) {
                            box(class = "file-selection-box", a11y:hidden = true,
                                style:left = move || browser.marquee_box.get().map(|rect| format!("{}px", rect.left().0)),
                                style:top = move || browser.marquee_box.get().map(|rect| format!("{}px", rect.top().0)),
                                style:width = move || browser.marquee_box.get().map(|rect| format!("{}px", rect.width().0.max(1.0))),
                                style:height = move || browser.marquee_box.get().map(|rect| format!("{}px", rect.height().0.max(1.0)))
                            )
                        }
                    }
                    if move || browser.error.with(Option::is_some) {
                        column(class = "file-message") {
                            text(class = "error-text") {{move || browser.error.get().unwrap_or_default()}}
                            Button(variant = ButtonVariant::Outline, size = ButtonSize::Sm,
                                on:click = move |_| browser.request(Navigation::Reconnect)
                            ) { {live("Reconnect")} }
                        }
                    } else {
                        if move || count.get() == 0 && !browser.busy.get() {
                            text(class = "file-message") {{localized(move || if has_filter() { tr("No matching files") } else { tr("Folder is empty") })}}
                        }
                    }
                }
                ContextMenuContent { FileMenu(browser = browser, use_selection = menu_on_name) }
            }
            row(class = "directory-footer") {
                text {{localized(move || if browser.busy.get() { {tr("Reading directory…")}.into() }
                    else {
                        let shown = count.get();
                        let total = total_count.get();
                        let selected = browser.chosen.with(BTreeSet::len);
                        let summary = if has_filter() {
                            tf("{shown} of {total} items", &[("shown", shown.to_string()), ("total", total.to_string())])
                        } else {
                            tf("Items: {total}", &[("total", total.to_string())])
                        };
                        if selected > 0 { tf("{summary} · Selected: {selected}", &[("summary", summary), ("selected", selected.to_string())]) } else { summary }
                    }
                )}}
                spacer()
                text {{localized(move || browser.session.with_value(|session| if session.is_local() { {tr("Local filesystem")}.into() }
                    else { format!("{} · {}", session.protocol.to_uppercase(), session.endpoint()) })
                )}}
            }
        }
    })
}

#[component]
fn FileRow(
    browser: Browser,
    index: usize,
    menu_on_name: RwSignal<bool, LocalStorage>,
) -> impl IntoView {
    let data = Memo::new(move |_| browser.item(index));
    let icon = Memo::new(move |_| {
        data.with(|entry| {
            glyph(entry.as_ref().map_or(FileIconKind::File, |entry| {
                kind_for(&entry.name, entry.is_dir)
            }))
        })
    });
    let tab_id = StoredValue::new_local(browser.tab.with_value(|tab| tab.id.clone()));
    let context = move || menu_on_name.set(browser.pick(index, false, false, true));
    view! {
        row(class = "file-row",
            class:folder = move || data.with(|entry| entry.as_ref().is_some_and(|entry| entry.is_dir)),
            class:chosen = move || data.with(|entry| entry.as_ref().is_some_and(|entry| browser.chosen.with(|chosen| chosen.contains(&entry.path)))),
            class:dragging = move || data.with(|entry| entry.as_ref().is_some_and(|entry| tab_id.with_value(|id| browser.drag.is_dragging_path(id, &entry.path)))),
            on:pointer_up = move |event| browser.drag.drop_on(browser, event, || {
                data.get_untracked().filter(|entry| entry.is_dir).map(|entry| entry.path)
            }),
            on:click = move |event| {
                if event.button == Some(PointerButton::Primary) {
                    browser.pick(index, event.modifiers.shift(), event.modifiers.control() || event.modifiers.meta(), false);
                }
            },
            on:double_click = move |_| if let Some(entry) = data.get_untracked() { browser.open(entry, Opener::Default); }
        ) {
            row(class = "file-name", on:context_menu = move |_| context(),
                on:pointer_down = move |event| {
                    match event.button {
                        Some(PointerButton::Primary) if event.primary => {
                            browser.viewport_focus.focus();
                            browser.drag.arm(browser, index, event);
                            event.stop_propagation();
                        }
                        Some(PointerButton::Secondary) => context(),
                        _ => {}
                    }
                }
            ) {
                Icon(icon = Signal::derive_local(move || icon.get()), class = "file-glyph")
                text(class = "file-label") {{move || data.with(|entry| entry.as_ref().map(|entry| entry.name.clone()).unwrap_or_default())}}
            }
            text(class = "file-size") {{move || data.with(|entry| entry.as_ref().and_then(|entry| entry.size.filter(|_| !entry.is_dir)).map(crate::format::format_bytes).unwrap_or_default())}}
            text(class = "file-date") {{move || data.with(|entry| entry.as_ref().and_then(|entry| entry.modified.clone()).unwrap_or_default())}}
        }
    }
}

#[component]
pub(super) fn TabDirectoryMenu(tab: Tab) -> impl IntoView {
    let mounted = tab.browser.expect("file tab has browser state").mounted;
    view! {
        {move || mounted.get().map(|browser| view! {
            MenuSeparator()
            MenuSub {
                MenuSubTrigger { {tr("Directory actions")} }
                MenuSubContent { FileMenu(browser = browser, from_tab = true) }
            }
        })}
    }
}

#[component]
fn FileMenu(
    browser: Browser,
    #[prop(into, default = Signal::stored_local(true))] use_selection: Signal<bool, LocalStorage>,
    #[prop(default = false)] from_tab: bool,
) -> impl IntoView {
    let reveal_tab = move || {
        if from_tab {
            browser
                .tab
                .with_value(|tab| browser.app.select(tab.pane, &tab.id));
        }
    };
    let directory_unresolved = Signal::derive_local(move || {
        from_tab
            && browser.tab.with_value(|tab| {
                tab.path.with(|path| {
                    path.is_empty()
                        || (!paths::is_concrete_path(path) && browser.listing.with(Option::is_none))
                })
            })
    });
    let count = move || {
        if use_selection.get() {
            browser.chosen.with(BTreeSet::len)
        } else {
            0
        }
    };
    let single = move || {
        browser.chosen.with(|chosen| {
            browser.with_entries(|entries| {
                entries
                    .iter()
                    .find(|entry| chosen.contains(&entry.path))
                    .cloned()
            })
        })
    };
    let ssh = browser
        .session
        .with_value(|session| session.protocol == PROTOCOL_SFTP);
    let local = browser.session.with_value(|session| session.is_local());
    let terminal = browser
        .session
        .with_value(|session| session.is_local() || session.protocol == PROTOCOL_SFTP);
    let tools = browser
        .session
        .with_value(|session| session.protocol != PROTOCOL_FTP);
    view! {
        box(class = "menu-stack") {
            if move || count() == 1 {
                MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() {
                    if entry.is_dir { reveal_tab(); }
                    browser.open(entry, Opener::Default);
                })) { {tr("Open")} }
                if move || single().is_some_and(|entry| !entry.is_dir) {
                    MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() { browser.edit(entry); })) { {tr("Edit text")} }
                    MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() { browser.open(entry, Opener::Chooser); })) { {tr("Open with…")} }
                    if move || terminal {
                        MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() {
                            let command = if local {
                                xsftp_core::terminal::local_run_line(&entry.name)
                            } else {
                                xsftp_core::terminal::run_line(&entry.name, false)
                            };
                            browser.open_terminal(Some(command));
                        })) { {tr("Run in terminal")} }
                    }
                    if move || ssh || local && cfg!(unix) {
                        MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() {
                            browser.open_terminal(Some(xsftp_core::terminal::run_line(&entry.name, true)));
                        })) { {tr("Run with administrator privileges")} }
                    }
                    if move || ssh && single().is_some_and(|entry| xsftp_core::archive::is_archive(&entry.name)) {
                        MenuItem(on_select = UnsyncCallback::new(move |()| browser.command(FileAction::Extract))) { {tr("Extract to…")} }
                    }
                } else {
                    if move || terminal {
                        MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() {
                            let session = browser.session.get_value();
                            let pane = browser.tab.with_value(|tab| tab.pane);
                            browser.app.open_terminal(pane, &session, entry.path, None);
                        })) { {tr("Open a terminal here")} }
                    }
                }
                MenuItem(on_select = UnsyncCallback::new(move |()| browser.command(FileAction::Rename))) { {tr("Rename")} }
                MenuItem(on_select = UnsyncCallback::new(move |()| browser.command(FileAction::Properties))) { {tr("Properties")} }
                MenuSeparator()
            }
            if move || count() > 1 && browser.chosen.with(|chosen| {
                browser.with_entries(|entries| entries.iter().any(|entry| !entry.is_dir && chosen.contains(&entry.path)))
            }) {
                MenuItem(on_select = UnsyncCallback::new(move |()| {
                    for entry in browser.selected() {
                        browser.edit(entry);
                    }
                })) { {tr("Edit text")} }
                MenuSeparator()
            }
            if move || count() > 0 {
                MenuItem(on_select = UnsyncCallback::new(move |()| browser.copy(ClipOp::Cut))) { {tr("Cut")} }
                MenuItem(on_select = UnsyncCallback::new(move |()| browser.copy(ClipOp::Copy))) { {tr("Copy")} }
                MenuItem(on_select = UnsyncCallback::new(move |()| {
                    copy_text(browser.app, browser.selected().into_iter().map(|entry| entry.path).collect::<Vec<_>>().join("\n"));
                })) { {tr("Copy path")} }
                MenuItem(on_select = UnsyncCallback::new(move |()| {
                    copy_text(browser.app, browser.selected().into_iter().map(|entry| entry.name).collect::<Vec<_>>().join("\n"));
                })) { {tr("Copy name")} }
            }
            if move || terminal && count() == 0 {
                MenuItem(disabled = directory_unresolved, on_select = UnsyncCallback::new(move |()| browser.open_terminal(None))) { {tr("Open a terminal here")} }
                MenuSeparator()
            }
            MenuItem(disabled = directory_unresolved, on_select = UnsyncCallback::new(move |()| browser.paste(None))) { {tr("Paste")} }
            if move || count() == 1 && single().is_some_and(|entry| entry.is_dir) {
                MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() { browser.paste(Some(entry.path)); })) { {tr("Paste into folder")} }
            }
            if move || count() > 0 {
                MenuItem(on_select = UnsyncCallback::new(move |()| browser.download())) { {tr("Download to…")} }
                if move || tools { MenuItem(on_select = UnsyncCallback::new(move |()| browser.command(FileAction::Compress))) { {tr("Compress to…")} } }
                MenuItem(on_select = UnsyncCallback::new(move |()| browser.delete())) { {tr("Delete")} }
                MenuSeparator()
            }
            MenuItem(disabled = directory_unresolved, on_select = UnsyncCallback::new(move |()| browser.command(FileAction::Mkdir))) { {tr("New folder")} }
            MenuItem(disabled = directory_unresolved, on_select = UnsyncCallback::new(move |()| browser.command(FileAction::Create))) { {tr("New file")} }
            MenuItem(on_select = UnsyncCallback::new(move |()| {
                reveal_tab();
                browser.request(Navigation::Reconnect);
            })) { {tr("Reconnect and refresh")} }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relative_address_is_resolved_against_the_current_folder() {
        assert_eq!(address_target(PROTOCOL_SFTP, "/srv", "files"), "/srv/files");
        assert_eq!(
            address_target(PROTOCOL_SFTP, "/srv", "../files"),
            "/srv/../files"
        );
        assert_eq!(address_target(PROTOCOL_SFTP, "/srv", "/files"), "/files");
        assert_eq!(
            address_target(PROTOCOL_SFTP, "/srv", "～/files"),
            "～/files"
        );
    }
}
