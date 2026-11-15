use std::collections::BTreeSet;
use std::sync::atomic::AtomicU64;

use tokio_util::sync::CancellationToken;
use xsftp_core::{
    paths, ClipItem, ClipOp, DirEntry, Error, Session, LOCAL_SESSION_ID, PROTOCOL_FTP,
    PROTOCOL_SFTP,
};
use zgui::prelude::*;
use zgui::reactive::ArcRwSignal;
use zgui::vocab::PointerButton;
use zgui_ui::prelude::*;
use zgui_ui_icons::prelude::*;
use zgui_ui_icons::set::{
    arrow::{ARROW_DOWN, ARROW_LEFT, ARROW_RIGHT, ARROW_UP},
    ui::ELLIPSIS,
};
use zgui_ui_primitives::Binding;

use super::{
    dialogs::{copy_text, FileAction, FileDialog},
    editor::EditRequest,
    file_icon::glyph,
    history::{entry_left_behind, NavHistory},
    monitor,
    state::{verify_host, Tab, Workbench},
};
use crate::file_icon::{kind_for, FileIconKind};
use crate::platform::{
    self,
    clipboard::{self, Contents},
    Opener,
};

const ROW_HEIGHT: f32 = 32.0;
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
const SHELL: zgui_ui_icons::IconData = zgui_ui_icons::IconData::new(
    "shell",
    24.0,
    "M2 3H22V21H2Z M4 5V19H20V5Z M6 8L10 12L6 16L7.5 17.5L13 12L7.5 6.5Z M12 15H18V17H12Z",
);
const PULSE: zgui_ui_icons::IconData = zgui_ui_icons::IconData::new(
    "pulse",
    24.0,
    "M2 11H6L9 5L13 16L16 9L18 11H22V13H17L16.6 12.6L13 21L9 10L7.2 13H2Z",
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

/// Directory state belongs to the tab. Its viewport can be rebuilt in a different pane.
#[derive(Clone)]
pub(super) struct BrowserState {
    address: ArcRwSignal<String>,
    history: ArcRwSignal<NavHistory>,
    listing: ArcRwSignal<Option<(u64, Vec<DirEntry>)>>,
    chosen: ArcRwSignal<BTreeSet<String>>,
    anchor: ArcRwSignal<Option<usize>>,
    order: ArcRwSignal<(Sort, bool)>,
    scroll: ArcRwSignal<f32>,
}

impl BrowserState {
    pub(super) fn new(path: &str) -> Self {
        Self {
            address: ArcRwSignal::new(path.to_owned()),
            history: ArcRwSignal::new(NavHistory::default()),
            listing: ArcRwSignal::new(None),
            chosen: ArcRwSignal::new(BTreeSet::new()),
            anchor: ArcRwSignal::new(None),
            order: ArcRwSignal::new((Sort::Name, true)),
            scroll: ArcRwSignal::new(0.0),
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
    chosen: RwSignal<BTreeSet<String>>,
    anchor: RwSignal<Option<usize>>,
    order: RwSignal<(Sort, bool)>,
    scroll: RwSignal<f32>,
    sort_rows: Memo<Vec<usize>>,
    requested: RwSignal<(u64, Navigation), LocalStorage>,

    ticket: StoredValue<Option<CancellationToken>, LocalStorage>,
    busy: RwSignal<bool>,
    error: RwSignal<Option<String>, LocalStorage>,
    viewport: NodeRef,
    viewport_focus: NodeRef,
}

impl Browser {
    fn new(app: Workbench, tab: Tab, session: Session) -> Self {
        let initial = tab.path.get_untracked();
        let saved = tab.browser.clone().expect("browser tab state");
        let listing = RwSignal::from(saved.listing);
        let order = RwSignal::from(saved.order);
        let sort_rows = Memo::new(move |_| {
            let (sort, ascending) = order.get();
            listing.with(|listing| {
                let Some((_, items)) = listing else {
                    return Vec::new();
                };
                let mut indexes: Vec<_> = (0..items.len()).collect();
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
            order,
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
        on_cleanup_local(move || {
            state.ticket.try_update_value(|slot| {
                if let Some(token) = slot.take() {
                    token.cancel();
                }
            });
        });
        state
    }

    fn request(self, navigation: Navigation) {
        self.requested.update(|(sequence, request)| {
            *sequence = sequence.wrapping_add(1);
            *request = navigation;
        });
    }

    fn path(self) -> String {
        self.tab.with_value(|tab| tab.path.get_untracked())
    }

    fn fetch(self, navigation: Navigation, revision: u64) {
        let token = CancellationToken::new();
        self.ticket.update_value(|slot| {
            if let Some(old) = slot.replace(token.clone()) {
                old.cancel();
            }
        });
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
                        let entries = core.list_dir(&session.id, &path).await?;
                        Ok((path, entries))
                    }) => result,
                }
            })
            .await;
            if caller.is_cancelled() || self.busy.try_get_untracked().is_none() {
                return;
            }
            self.busy.set(false);
            match result {
                Ok((path, entries)) => {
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
                        if self.chosen.with_untracked(BTreeSet::len) > 0 {
                            let present: BTreeSet<_> =
                                entries.iter().map(|entry| entry.path.as_str()).collect();
                            self.chosen.update(|chosen| {
                                chosen.retain(|path| present.contains(path.as_str()))
                            });
                        }
                        None
                    };
                    if self.address.with_untracked(|address| address == &typed) {
                        self.address.set(path);
                    }
                    self.listing.set(Some((revision, entries)));
                    if moved {
                        let offset = left
                            .and_then(|path| {
                                self.sort_rows.with_untracked(|indexes| {
                                    self.with_entries_untracked(|items| {
                                        indexes.iter().position(|&i| items[i].path == path)
                                    })
                                })
                            })
                            .unwrap_or(0) as f32
                            * ROW_HEIGHT;
                        self.scroll.set(offset);
                        self.scroll_to(offset);
                    }
                }
                Err(Error::Cancelled) => self.error.set(Some("已取消连接".into())),
                Err(error) => self.error.set(Some(error.to_string())),
            }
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
                    Contents::Empty => return Err(Error::message("剪贴板中没有文件")),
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

    fn open_ssh(self, startup: Option<String>) {
        let session = self.session.get_value();
        let pane = self.tab.with_value(|tab| tab.pane);
        self.app.open_terminal(pane, &session, self.path(), startup);
    }

    fn edit(self, entry: DirEntry) {
        if !entry.is_dir {
            self.app.edit.set(Some(EditRequest {
                session: self.session.with_value(|session| session.id.clone()),
                path: entry.path,
            }));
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
                let Some(dir) = platform::pick_folder("选择下载位置")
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
                    self.chosen.update(|chosen| chosen.clear());
                    self.anchor.set(None);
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
        return AnyView::new(view! { box(class = "empty-state") { "此会话已删除" } });
    };
    let is_ssh = session.protocol == PROTOCOL_SFTP;
    let pane = tab.pane;
    let browser = Browser::new(app, tab, session);
    let count = Signal::derive_local(move || browser.sort_rows.with(Vec::len));
    let menu_on_name = RwSignal::new_local(false);
    let can_back = Signal::derive_local(move || !browser.history.with(NavHistory::can_go_back));
    let address = Binding::controlled(
        Signal::derive_local(move || browser.address.get()),
        move |value| browser.address.set(value),
    );
    let name = Signal::derive_local(move || browser.tab.with_value(|tab| tab.title(app.app)));
    AnyView::new(view! {
        column(class = "directory",
            on:drop = move |event| {
                app.focused.set(pane);
                browser.import(event.paths.clone());
            }
        ) {
            row(class = "directory-tools") {
                text(class = "location-label") {{move || name.get()}}
                spacer()
                Button(size = ButtonSize::Sm, variant = ButtonVariant::Ghost,
                    on:click = move |_| browser.command(FileAction::Mkdir)
                ) { "新建文件夹" }
                if move || is_ssh {
                    Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = "打开终端", a11y:label = "打开终端",
                        on:click = move |_| browser.open_ssh(None)
                    ) { Icon(icon = SHELL, size = IconSize::Sm) }
                    Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = "监控状态", a11y:label = "监控状态",
                        on:click = move |_| monitor::open(app, browser.session.get_value())
                    ) { Icon(icon = PULSE, size = IconSize::Sm) }
                }
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = "重新连接并刷新", a11y:label = "刷新",
                    on:click = move |_| browser.request(Navigation::Reconnect)
                ) { Icon(icon = RELOAD, size = IconSize::Sm) }
                DropdownMenu {
                    DropdownMenuTrigger(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, a11y:label = "目录操作") {
                        Icon(icon = ELLIPSIS, size = IconSize::Sm)
                    }
                    DropdownMenuContent { FileMenu(browser = browser) }
                }
            }
            row(class = "address-bar") {
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = "后退", a11y:label = "后退",
                    disabled = can_back, on:click = move |_| browser.back()
                ) { Icon(icon = ARROW_LEFT, size = IconSize::Sm) }
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = "向上", a11y:label = "向上",
                    on:click = move |_| browser.up()
                ) { Icon(icon = ARROW_UP, size = IconSize::Sm) }
                Input(value = address, label = "地址", class = "address",
                    on:key_down = move |event| if matches!(event.key.as_str(), Some("Enter")) {
                        browser.go_address();
                        event.prevent_default();
                    }
                )
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Outline, attr:title = "前往地址", a11y:label = "前往地址",
                    on:click = move |_| browser.go_address()
                ) { Icon(icon = ARROW_RIGHT, size = IconSize::Sm) }
            }
            row(class = "file-columns") {
                SortHeader(browser = browser, column = Sort::Name, label = "名称", class = "file-name")
                SortHeader(browser = browser, column = Sort::Size, label = "大小", class = "file-size")
                SortHeader(browser = browser, column = Sort::Modified, label = "修改时间", class = "file-date")
            }
            ContextMenu {
                ContextMenuTrigger(class = "files-region",
                    // Only a hit in a row's name cell opts into file actions.
                    on:pointer_down:capture = move |event| {
                        if event.button == Some(PointerButton::Secondary) { menu_on_name.set(false); }
                    },
                    on:context_menu:capture = move |_| menu_on_name.set(false)
                ) {
                    box(class = "file-focus", node_ref = browser.viewport_focus, tabindex = Focus::Sequential,
                        on:key_down = move |event| browser.key(event)) {
                    VirtualList(count = count, row_size = ROW_HEIGHT, node_ref = browser.viewport, class = "file-list",
                        label = "文件列表",
                        on:pointer_down = move |_| browser.viewport_focus.focus(),
                        on:scroll = move |event| browser.scroll.set(event.offset.y.0),
                        row = move |index: usize| view! { FileRow(browser = browser, index = index, menu_on_name = menu_on_name) }
                    )
                    }
                    if move || browser.error.with(Option::is_some) {
                        column(class = "file-message") {
                            text(class = "error-text") {{move || browser.error.get().unwrap_or_default()}}
                            Button(variant = ButtonVariant::Outline, size = ButtonSize::Sm,
                                on:click = move |_| browser.request(Navigation::Reconnect)
                            ) { "重新连接" }
                        }
                    } else {
                        if move || count.get() == 0 && !browser.busy.get() {
                            text(class = "file-message") { "文件夹为空" }
                        }
                    }
                }
                ContextMenuContent { FileMenu(browser = browser, use_selection = menu_on_name) }
            }
            row(class = "directory-footer") {
                text {{move || if browser.busy.get() { "正在读取目录…".into() }
                    else {
                        let total = count.get();
                        let selected = browser.chosen.with(BTreeSet::len);
                        if selected > 0 { format!("{total} 项 · 已选 {selected} 项") } else { format!("{total} 项") }
                    }
                }}
                spacer()
                text {{move || browser.session.with_value(|session| if session.is_local() { "本地文件系统".into() }
                    else { format!("{} · {}", session.protocol.to_uppercase(), session.endpoint()) })
                }}
            }
        }
    })
}

#[component]
fn SortHeader(
    browser: Browser,
    column: Sort,
    label: &'static str,
    class: &'static str,
) -> impl IntoView {
    view! {
        control(class = class, tabindex = Focus::Sequential,
            on:click = move |_| {
                browser.order.update(|(current, asc)| {
                    if *current == column { *asc = !*asc; } else { *current = column; *asc = true; }
                });
                browser.anchor.set(None);
            }
        ) {
            text { {label} }
            if move || browser.order.get().0 == column {
                Icon(icon = Signal::derive_local(move || if browser.order.get().1 { ARROW_UP } else { ARROW_DOWN }), size = IconSize::Sm)
            }
        }
    }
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
    let context = move || menu_on_name.set(browser.pick(index, false, false, true));
    view! {
        row(class = "file-row",
            class:chosen = move || data.with(|entry| entry.as_ref().is_some_and(|entry| browser.chosen.with(|chosen| chosen.contains(&entry.path)))),
            on:pointer_down = move |event| {
                if event.button == Some(PointerButton::Primary) {
                    browser.pick(index, event.modifiers.shift(), event.modifiers.control() || event.modifiers.meta(), false);
                }
            },
            on:double_click = move |_| if let Some(entry) = data.get_untracked() { browser.open(entry, Opener::Default); }
        ) {
            row(class = "file-name", on:context_menu = move |_| context(),
                on:pointer_down = move |event| {
                    if event.button == Some(PointerButton::Secondary) { context(); }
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
fn FileMenu(
    browser: Browser,
    #[prop(into, default = Signal::stored_local(true))] use_selection: Signal<bool, LocalStorage>,
) -> impl IntoView {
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
    let tools = browser
        .session
        .with_value(|session| session.protocol != PROTOCOL_FTP);
    view! {
        box(class = "menu-stack") {
            if move || count() == 1 {
                MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() { browser.open(entry, Opener::Default); })) { "打开" }
                if move || single().is_some_and(|entry| !entry.is_dir) {
                    MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() { browser.edit(entry); })) { "编辑文本" }
                    MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() { browser.open(entry, Opener::Chooser); })) { "打开方式…" }
                    if move || ssh {
                        MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() {
                            browser.open_ssh(Some(xsftp_core::terminal::run_line(&entry.name, false)));
                        })) { "在终端运行" }
                        MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() {
                            browser.open_ssh(Some(xsftp_core::terminal::run_line(&entry.name, true)));
                        })) { "以管理员身份运行" }
                    }
                    if move || ssh && single().is_some_and(|entry| xsftp_core::archive::is_archive(&entry.name)) {
                        MenuItem(on_select = UnsyncCallback::new(move |()| browser.command(FileAction::Extract))) { "解压到…" }
                    }
                } else {
                    if move || ssh {
                        MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() {
                            let session = browser.session.get_value();
                            let pane = browser.tab.with_value(|tab| tab.pane);
                            browser.app.open_terminal(pane, &session, entry.path, None);
                        })) { "在此处打开终端" }
                    }
                }
                MenuItem(on_select = UnsyncCallback::new(move |()| browser.command(FileAction::Rename))) { "重命名" }
                MenuItem(on_select = UnsyncCallback::new(move |()| browser.command(FileAction::Properties))) { "属性" }
                MenuSeparator()
            }
            if move || count() > 0 {
                MenuItem(on_select = UnsyncCallback::new(move |()| browser.copy(ClipOp::Cut))) { "剪切" }
                MenuItem(on_select = UnsyncCallback::new(move |()| browser.copy(ClipOp::Copy))) { "复制" }
                MenuItem(on_select = UnsyncCallback::new(move |()| {
                    copy_text(browser.app, browser.selected().into_iter().map(|entry| entry.path).collect::<Vec<_>>().join("\n"));
                })) { "复制路径" }
                MenuItem(on_select = UnsyncCallback::new(move |()| {
                    copy_text(browser.app, browser.selected().into_iter().map(|entry| entry.name).collect::<Vec<_>>().join("\n"));
                })) { "复制名称" }
            }
            MenuItem(on_select = UnsyncCallback::new(move |()| browser.paste(None))) { "粘贴" }
            if move || count() == 1 && single().is_some_and(|entry| entry.is_dir) {
                MenuItem(on_select = UnsyncCallback::new(move |()| if let Some(entry) = single() { browser.paste(Some(entry.path)); })) { "粘贴到文件夹" }
            }
            if move || count() > 0 {
                MenuItem(on_select = UnsyncCallback::new(move |()| browser.download())) { "下载到…" }
                if move || tools { MenuItem(on_select = UnsyncCallback::new(move |()| browser.command(FileAction::Compress))) { "压缩到…" } }
                MenuItem(on_select = UnsyncCallback::new(move |()| browser.delete())) { "删除" }
                MenuSeparator()
            }
            MenuItem(on_select = UnsyncCallback::new(move |()| browser.command(FileAction::Mkdir))) { "新建文件夹" }
            MenuItem(on_select = UnsyncCallback::new(move |()| browser.command(FileAction::Create))) { "新建文件" }
            MenuItem(on_select = UnsyncCallback::new(move |()| browser.request(Navigation::Reconnect))) { "重新连接并刷新" }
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
