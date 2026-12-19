use crate::i18n::{live, live_title, localized, tf, tr};
use xsftp_core::{WindowModel, PROTOCOL_SFTP, TAB_BROWSER, TAB_TERMINAL};
use zgui::geom::{Css, CssPx, Point};
use zgui::prelude::*;
use zgui::vocab::{PointerButton, PointerEvent, PointerId};

use zgui_ui::prelude::*;
use zgui_ui_icons::prelude::*;
use zgui_ui_icons::set::{
    mark::{CROSS, MINUS, PLUS},
    ui::{ELLIPSIS, PANEL_LEFT},
};
use zgui_ui_primitives::{Binding, Orientation, Placement};

use crate::i18n::t;

use super::{
    browser::{DirectoryProps, FileDrag, Marquee, TabDirectoryMenuProps},
    dialogs::{copy_text, FileCommandDialogProps, HostDialogProps, TaskPromptProps},
    monitor::{self, MonitorPanelsProps},
    sessions::SessionsProps,
    settings::SettingsDialogProps,
    state::{Tab, Workbench},
    tasks::TransfersProps,
    terminal::{Connection, TerminalProps},
};

const BRAND_MARK: IconData = IconData::new(
    "xsftp-transfer",
    24.0,
    "M1 12 L7 6 L8.4 7.4 L4.8 11 H19.2 L15.6 7.4 L17 6 L23 12 L17 18 L15.6 16.6 L19.2 13 H4.8 L8.4 16.6 L7 18 Z",
);
const MAXIMIZE: IconData = IconData::new(
    "window-maximize",
    24.0,
    "M4 4 H20 V20 H4 Z M6 6 V18 H18 V6 Z",
);
const RESTORE: IconData = IconData::new(
    "window-restore",
    24.0,
    "M8 3 H21 V16 H19 V5 H8 Z M3 8 H16 V21 H3 Z M5 10 V19 H14 V10 Z",
);
const SPLIT_PANE: IconData = IconData::new(
    "split-pane",
    24.0,
    "M3 4 H21 V20 H3 Z M5 6 V18 H11 V6 Z M13 6 V18 H19 V6 Z",
);
const TAB_FOLDER: IconData = IconData::new(
    "tab-folder",
    24.0,
    "M3 6 H10 L12 8 H21 V19 H3 Z M5 8 V17 H19 V10 H11.2 L9.2 8 Z",
);
const TAB_DRAG_DISTANCE: f32 = 6.0;

#[derive(Clone, PartialEq, Eq)]
struct TabDropTarget {
    pane: u32,
    before: Option<String>,
    /// `Some((tab_id, after))` places a vertical drop bar on that tab's left/right edge.
    /// `None` places the indicator at the end of `pane`'s tab strip.
    marker: Option<(String, bool)>,
}

#[derive(Clone)]
struct TabDragPreview {
    title: String,
    is_terminal: bool,
}

struct TabGesture {
    pointer: PointerId,
    start: Point<CssPx, Css>,
    active: bool,
    id: String,
    pane: u32,
    preview: TabDragPreview,
}

#[derive(Clone, Copy)]
struct TabDrag {
    gesture: RwSignal<Option<TabGesture>, LocalStorage>,
    position: RwSignal<Point<CssPx, Css>>,
    target: RwSignal<Option<TabDropTarget>, LocalStorage>,
}

impl TabDrag {
    fn new() -> Self {
        Self {
            gesture: RwSignal::new_local(None),
            position: RwSignal::new(Point::new(CssPx(0.0), CssPx(0.0))),
            target: RwSignal::new_local(None),
        }
    }

    fn current() -> Self {
        use_local_context::<Self>().expect("workspace tab drag")
    }

    fn arm(self, id: String, pane: u32, title: String, is_terminal: bool, event: &PointerEvent) {
        self.position.set(event.position);
        self.target.set(None);
        self.gesture.set(Some(TabGesture {
            pointer: event.id,
            start: event.position,
            active: false,
            id,
            pane,
            preview: TabDragPreview { title, is_terminal },
        }));
    }

    fn active(self) -> bool {
        self.gesture
            .with(|gesture| gesture.as_ref().is_some_and(|drag| drag.active))
    }

    fn active_untracked(self) -> bool {
        self.gesture
            .with_untracked(|gesture| gesture.as_ref().is_some_and(|drag| drag.active))
    }

    fn is_dragging(self, id: &str) -> bool {
        self.gesture.with(|gesture| {
            gesture
                .as_ref()
                .is_some_and(|drag| drag.active && drag.id == id)
        })
    }

    fn dragged_info_untracked(self) -> Option<(String, u32)> {
        self.gesture.with_untracked(|gesture| {
            gesture
                .as_ref()
                .filter(|drag| drag.active)
                .map(|drag| (drag.id.clone(), drag.pane))
        })
    }

    fn preview(self) -> Option<TabDragPreview> {
        self.gesture.with(|gesture| {
            gesture
                .as_ref()
                .filter(|drag| drag.active)
                .map(|drag| drag.preview.clone())
        })
    }

    fn position(self) -> Point<CssPx, Css> {
        self.position.get()
    }

    fn set_target(self, next: Option<TabDropTarget>) {
        if self.target.with_untracked(|current| current != &next) {
            self.target.set(next);
        }
    }

    fn drop_side(self, tab_id: &str) -> Option<bool> {
        self.target.with(|target| {
            target.as_ref().and_then(|drop| {
                drop.marker
                    .as_ref()
                    .filter(|(id, _)| id == tab_id)
                    .map(|(_, after)| *after)
            })
        })
    }

    fn drops_at_end(self, pane: u32) -> bool {
        self.target.with(|target| {
            target.as_ref().is_some_and(|drop| {
                drop.pane == pane && drop.marker.is_none() && drop.before.is_none()
            })
        })
    }

    fn drops_on_pane(self, pane: u32) -> bool {
        let same_pane = self.gesture.with(|gesture| {
            gesture
                .as_ref()
                .is_some_and(|drag| drag.active && drag.pane == pane)
        });
        !same_pane
            && self
                .target
                .with(|target| target.as_ref().is_some_and(|drop| drop.pane == pane))
    }

    fn advance(self, event: &PointerEvent) -> bool {
        let Some((active, distance)) = self.gesture.with_untracked(|gesture| {
            let drag = gesture.as_ref().filter(|drag| drag.pointer == event.id)?;
            let dx = event.position.x.0 - drag.start.x.0;
            let dy = event.position.y.0 - drag.start.y.0;
            Some((drag.active, dx.hypot(dy)))
        }) else {
            return false;
        };
        if active {
            self.position.set(event.position);
            return true;
        }
        if distance < TAB_DRAG_DISTANCE {
            return false;
        }
        self.position.set(event.position);
        self.gesture.update(|gesture| {
            if let Some(drag) = gesture {
                drag.active = true;
            }
        });
        true
    }

    fn commit(self, workbench: Workbench, pointer: PointerId) {
        let matched = self
            .gesture
            .with_untracked(|gesture| gesture.as_ref().is_some_and(|drag| drag.pointer == pointer));
        if !matched {
            return;
        }
        let drag = self.gesture.try_update(Option::take).flatten();
        let target = self.target.try_update(Option::take).flatten();
        if let (Some(drag), Some(target)) = (drag.filter(|drag| drag.active), target) {
            workbench.move_tab_to(&drag.id, target.pane, target.before.as_deref());
        }
    }

    fn cancel(self) -> bool {
        self.target.try_set(None);
        self.gesture
            .try_update(|gesture| gesture.take().is_some())
            .unwrap_or(false)
    }

    fn cancel_pointer(self, pointer: PointerId) {
        if self
            .gesture
            .with_untracked(|gesture| gesture.as_ref().is_some_and(|drag| drag.pointer == pointer))
        {
            self.cancel();
        }
    }
}

fn tab_drop_target(
    workbench: Workbench,
    dragged_id: &str,
    dragged_pane: u32,
    pane: u32,
    hovered_id: &str,
    after: bool,
) -> Option<TabDropTarget> {
    if dragged_id == hovered_id {
        return None;
    }
    let pane_tabs: Vec<String> = workbench.tabs.with_untracked(|tabs| {
        tabs.iter()
            .filter(|tab| tab.pane == pane)
            .map(|tab| tab.id.clone())
            .collect()
    });
    let hovered_index = pane_tabs.iter().position(|id| id == hovered_id)?;
    let before = if after {
        pane_tabs.get(hovered_index + 1).cloned()
    } else {
        Some(hovered_id.to_string())
    };
    if dragged_pane == pane {
        let dragged_index = pane_tabs.iter().position(|id| id == dragged_id)?;
        let no_change = match before.as_deref() {
            Some(target) => {
                target == dragged_id
                    || pane_tabs.get(dragged_index + 1).map(String::as_str) == Some(target)
            }
            None => dragged_index + 1 == pane_tabs.len(),
        };
        if no_change {
            return None;
        }
    }
    Some(TabDropTarget {
        pane,
        before,
        marker: Some((hovered_id.to_string(), after)),
    })
}

fn pane_end_drop_target(
    workbench: Workbench,
    dragged_id: &str,
    dragged_pane: u32,
    pane: u32,
) -> Option<TabDropTarget> {
    if dragged_pane == pane {
        let already_last = workbench.tabs.with_untracked(|tabs| {
            tabs.iter()
                .rfind(|tab| tab.pane == pane)
                .is_some_and(|tab| tab.id == dragged_id)
        });
        if already_last {
            return None;
        }
    }
    Some(TabDropTarget {
        pane,
        before: None,
        marker: None,
    })
}

#[component]
pub fn Workspace(model: WindowModel) -> impl IntoView {
    let workbench = Workbench::new(model.id, model.tabs);
    provide_local_context(workbench);
    let workbench_ref = NodeRef::new();
    let drag = FileDrag::new();
    provide_local_context(drag);
    let tab_drag = TabDrag::new();
    provide_local_context(tab_drag);
    let marquee = Marquee::new();
    provide_local_context(marquee);
    let focused = use_window().focused();
    super::track(move || {
        if !focused.get() {
            drag.cancel();
            tab_drag.cancel();
            marquee.cancel();
        }
    });

    view! {
        // Let the release reach the actual row or tab under the pointer, even in another pane.
        column(class = "workbench", node_ref = workbench_ref,
            class:dragging-files = move || drag.active(),
            class:dragging-tab = move || tab_drag.active(),
            on:pointer_down:capture = move |event| {
                if event.primary {
                    drag.cancel_pointer(event.id);
                    tab_drag.cancel_pointer(event.id);
                    marquee.finish(event.id);
                }
            },
            on:pointer_move:capture = move |event| {
                if marquee.advance(event) {
                    event.capture_pointer();
                } else if !drag.advance(event) {
                    tab_drag.advance(event);
                }
            },
            on:pointer_move = move |_| {
                if tab_drag.active_untracked() {
                    tab_drag.set_target(None);
                }
            },
            on:pointer_up:capture = move |event| {
                if event.button == Some(PointerButton::Primary) {
                    if marquee.advance(event) || drag.advance(event) || tab_drag.advance(event) {
                        event.prevent_default();
                    }
                    marquee.finish(event.id);
                    event.release_pointer();
                }
            },
            on:pointer_up = move |event| {
                if event.button == Some(PointerButton::Primary) {
                    drag.cancel_pointer(event.id);
                    tab_drag.commit(workbench, event.id);
                }
            },
            on:pointer_leave = move |event| {
                drag.cancel_pointer(event.id);
                tab_drag.cancel_pointer(event.id);
                marquee.finish(event.id);
                event.release_pointer();
            },
            on:pointer_cancel:capture = move |event| {
                drag.cancel_pointer(event.id);
                tab_drag.cancel_pointer(event.id);
                marquee.cancel();
                event.release_pointer();
            },
            on:key_down:capture = move |event| {
                if event.key.as_str() == Some("Escape")
                    && (drag.cancel() || tab_drag.cancel() || marquee.cancel())
                {
                    event.prevent_default();
                    event.stop_propagation();
                }
            }
        ) {
            TitleBar()
            ResizablePanelGroup(direction = Orientation::Vertical, class = "work-area", label = {tr("Workspace")}) {
                ResizablePanel(default_size = 76.0, min_pixels = 230.0, class = "browsing-area") {
                    ResizablePanelGroup(class = "panes", label = {tr("File panes")}) {
                        for pane in move || workbench.panes(), key = |pane: &u32| *pane {
                            if move || workbench.panes().first() != Some(&pane) {
                                ResizableHandle(label = {tr("Resize pane")}, order = {u64::from(pane) * 2})
                            }
                            ResizablePanel(default_size = 50.0, min_pixels = 44.0, class = "pane-slot",
                                order = {u64::from(pane) * 2 + 1},
                                class:folded = move || workbench.collapsed.with(|set| set.contains(&pane))
                            ) {
                                Pane(pane = pane)
                            }
                        }
                    }
                }
                ResizableHandle(label = {tr("Resize transfer queue")})
                ResizablePanel(default_size = 24.0, min_pixels = 43.0, class = "transfer-slot",
                    class:folded = move || !workbench.transfers_expanded.get()
                ) {
                    Transfers()
                }
            }
            Sessions()
            FileCommandDialog()
            HostDialog()
            TaskPrompt()
            MonitorPanels(container = workbench_ref)
            if move || drag.preview().is_some() {
                row(class = "drag-ghost file-ghost", a11y:hidden = true,
                    style:left = move || Some(format!("{}px", drag.position().x.0 + 14.0)),
                    style:top = move || Some(format!("{}px", drag.position().y.0 + 14.0))
                ) {
                    Icon(icon = Signal::derive_local(move || {
                        drag.preview().map(|preview| preview.icon).unwrap_or(BRAND_MARK)
                    }), class = "file-glyph")
                    text(class = "drag-ghost-label") {{move || drag.preview().map(|preview| preview.label).unwrap_or_default()}}
                    if move || drag.preview().is_some_and(|preview| preview.count > 1) {
                        text(class = "drag-ghost-count") {{move || {
                            drag.preview()
                                .map(|preview| tf("Items: {count}", &[("count", preview.count.to_string())]))
                                .unwrap_or_default()
                        }}}
                    }
                }
            }
            if move || tab_drag.preview().is_some() {
                row(class = "drag-ghost tab-ghost", a11y:hidden = true,
                    style:left = move || Some(format!("{}px", tab_drag.position().x.0 + 12.0)),
                    style:top = move || Some(format!("{}px", tab_drag.position().y.0 + 12.0))
                ) {
                    if move || tab_drag.preview().is_some_and(|preview| preview.is_terminal) {
                        box(class = "tab-status-dot connected", a11y:hidden = true) {}
                    }
                    text(class = "drag-ghost-label") {{move || tab_drag.preview().map(|preview| preview.title).unwrap_or_default()}}
                }
            }
            if move || !cfg!(target_os = "macos") {
                WindowResizeHandles()
            }
        }
    }
}

#[component]
fn TitleBar() -> impl IntoView {
    let workbench = Workbench::current();
    let window = use_window();
    let windows = StoredValue::new_local(use_windows());
    let transfer_status = move || {
        let running = workbench.tasks.with(|tasks| {
            tasks
                .iter()
                .filter(|task| !xsftp_core::task_is_finished(&task.status))
                .count()
        });
        if running == 0 {
            { tr("Transfer queue is idle") }.into()
        } else {
            tf(
                "Unfinished tasks: {count}",
                &[("count", running.to_string())],
            )
        }
    };
    view! {
        row(class = "title-bar", class:native-title-buttons = cfg!(target_os = "macos")) {
            row(class = "brand", on:pointer_down = window.move_drag_handler()) {
                box(class = "brand-mark") { Icon(icon = BRAND_MARK, size = IconSize::Sm) }
                text(class = "wordmark") { {t("app.name")} }
            }
            Button(size = ButtonSize::Sm, variant = ButtonVariant::Ghost,
                on:click = move |_| workbench.session_dialog.set(true)
            ) {
                {localized(|| t("menu.sessions"))}
            }
            SettingsDialog()
            DropdownMenu {
                DropdownMenuTrigger(size = ButtonSize::Sm, variant = ButtonVariant::Ghost, a11y:label = live("Workspace menu")) {
                    Icon(icon = ELLIPSIS, size = IconSize::Sm)
                }
                DropdownMenuContent {
                    MenuItem(on_select = UnsyncCallback::new(move |()| {
                        let core = workbench.core();
                        workbench.run(async move { core.create_window().await }, move |model| {
                            windows.with_value(|windows| super::open_window(windows, model));
                        });
                    })) { {tr("New window")} }
                    MenuItem(on_select = UnsyncCallback::new(move |()| workbench.reload())) { {tr("Refresh workspace")} }
                }
            }
            row(class = "title-bar-drag", on:pointer_down = window.move_drag_handler()) {
                text(class = "top-status") {{localized(transfer_status)}}
            }
            if move || !cfg!(target_os = "macos") {
                WindowButtons()
            }
        }
    }
}

#[component]
fn WindowButtons() -> impl IntoView {
    let window = StoredValue::new_local(use_window());
    let maximized = window.with_value(WindowHandle::maximized);
    let maximize_label = move || {
        if maximized.get() {
            t("window.restore")
        } else {
            t("window.max")
        }
    };
    let maximize_icon =
        Signal::derive_local(move || if maximized.get() { RESTORE } else { MAXIMIZE });
    view! {
        row(class = "window-buttons") {
            Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, class = "window-button",
                a11y:label = localized(|| t("window.min")), attr:title = localized(|| Some(t("window.min").to_owned())),
                on:click = move |_| window.with_value(WindowHandle::minimize)
            ) { Icon(icon = MINUS, size = IconSize::Sm) }
            Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, class = "window-button",
                a11y:label = localized(maximize_label), attr:title = localized(move || Some(maximize_label().to_owned())),
                on:click = move |_| window.with_value(WindowHandle::toggle_maximized)
            ) { Icon(icon = maximize_icon, size = IconSize::Sm) }
            Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, class = "window-button window-close",
                a11y:label = localized(|| t("window.close")), attr:title = localized(|| Some(t("window.close").to_owned())),
                on:click = move |_| window.with_value(WindowHandle::close)
            ) { Icon(icon = CROSS, size = IconSize::Sm) }
        }
    }
}

#[component]
fn WindowResizeHandles() -> impl IntoView {
    let window = use_window();
    let maximized = window.maximized();
    let fullscreen = window.fullscreen();
    view! {
        if move || !maximized.get() && fullscreen.get().is_none() {
            WindowResizeHandle(edge = ResizeEdge::North, side = "n")
            WindowResizeHandle(edge = ResizeEdge::South, side = "s")
            WindowResizeHandle(edge = ResizeEdge::West, side = "w")
            WindowResizeHandle(edge = ResizeEdge::East, side = "e")
            WindowResizeHandle(edge = ResizeEdge::NorthWest, side = "nw")
            WindowResizeHandle(edge = ResizeEdge::NorthEast, side = "ne")
            WindowResizeHandle(edge = ResizeEdge::SouthWest, side = "sw")
            WindowResizeHandle(edge = ResizeEdge::SouthEast, side = "se")
        }
    }
}

#[component]
fn WindowResizeHandle(edge: ResizeEdge, side: &'static str) -> impl IntoView {
    let window = use_window();
    view! {
        box(class = "window-resize-handle", attr:data-edge = side, a11y:hidden = true,
            on:pointer_down = window.resize_drag_handler(edge)
        ) {}
    }
}

#[component]
fn Pane(pane: u32) -> impl IntoView {
    let workbench = Workbench::current();
    let tab_drag = TabDrag::current();
    let folded = move || workbench.collapsed.with(|set| set.contains(&pane));
    let toggle = move || {
        workbench.collapsed.update(|set| {
            if !set.remove(&pane) {
                set.insert(pane);
            }
        });
    };
    let selected = Signal::derive_local(move || {
        workbench
            .active
            .with(|active| active.get(&pane).cloned())
            .unwrap_or_default()
    });
    let tabs = move || {
        workbench.tabs.with(|tabs| {
            tabs.iter()
                .filter(|tab| tab.pane == pane)
                .cloned()
                .collect::<Vec<_>>()
        })
    };

    view! {
        column(class = "pane", class:current = move || workbench.focused.get() == pane,
            class:folded = folded,
            class:tab-drop-target = move || tab_drag.drops_on_pane(pane),
            on:pointer_down:capture = move |_| workbench.focused.set(pane),
            on:pointer_move = move |event| {
                if let Some((dragged_id, dragged_pane)) = tab_drag.dragged_info_untracked() {
                    if dragged_pane != pane {
                        tab_drag.set_target(pane_end_drop_target(workbench, &dragged_id, dragged_pane, pane));
                    } else {
                        tab_drag.set_target(None);
                    }
                    event.stop_propagation();
                }
            },
            on:pointer_up = move |event| {
                if event.button == Some(PointerButton::Primary) && tab_drag.active_untracked() {
                    if let Some((dragged_id, dragged_pane)) = tab_drag.dragged_info_untracked() {
                        if dragged_pane != pane {
                            tab_drag.set_target(pane_end_drop_target(workbench, &dragged_id, dragged_pane, pane));
                        } else {
                            tab_drag.set_target(None);
                        }
                    }
                    tab_drag.commit(workbench, event.id);
                    event.stop_propagation();
                }
            }
        ) {
            if move || folded() {
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, a11y:label = live("Expand pane"),
                    attr:title = live_title("Expand pane"),
                    on:click = move |_| toggle()
                ) { Icon(icon = PANEL_LEFT, size = IconSize::Sm) }
                text(class = "folded-pane-count") {{move || tabs().len().to_string()}}
            }
            Tabs(value = Binding::controlled(selected, move |id: String| workbench.select(pane, &id)),
                class = "pane-tabs"
            ) {
                row(class = "pane-bar",
                    class:drop-end = move || tab_drag.drops_at_end(pane),
                    on:pointer_move = move |event| {
                        if let Some((dragged_id, dragged_pane)) = tab_drag.dragged_info_untracked() {
                            tab_drag.set_target(pane_end_drop_target(workbench, &dragged_id, dragged_pane, pane));
                            event.stop_propagation();
                        }
                    },
                    on:pointer_up = move |event| {
                        if event.button == Some(PointerButton::Primary) && tab_drag.active_untracked() {
                            if let Some((dragged_id, dragged_pane)) = tab_drag.dragged_info_untracked() {
                                tab_drag.set_target(pane_end_drop_target(workbench, &dragged_id, dragged_pane, pane));
                            }
                            tab_drag.commit(workbench, event.id);
                            event.stop_propagation();
                        }
                    }
                ) {
                    TabsList(class = "tab-strip", variant = TabsListVariant::Line) {
                        for tab in move || tabs(), key = |tab: &Tab| tab.id.clone() {
                            TabHeader(tab = tab)
                        }
                        if move || tab_drag.drops_at_end(pane) {
                            box(class = "tab-drop-end-bar", a11y:hidden = true) {}
                        }
                    }
                    row(class = "pane-actions") {
                        Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, a11y:label = live("New pane"),
                            attr:title = live_title("New pane"),
                            on:click = move |_| workbench.split_pane(pane)
                        ) { Icon(icon = SPLIT_PANE, size = IconSize::Sm) }
                        Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, a11y:label = live("Collapse pane"),
                            attr:title = live_title("Collapse pane"),
                            on:click = move |_| toggle()
                        ) { Icon(icon = PANEL_LEFT, size = IconSize::Sm) }
                        Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, a11y:label = live("Open session manager"),
                            attr:title = live_title("Open session manager"),
                            on:click = move |_| {
                                workbench.focused.set(pane);
                                workbench.session_dialog.set(true);
                            }
                        ) { Icon(icon = PLUS, size = IconSize::Sm) }
                    }
                }
                for tab in move || tabs(), key = |tab: &Tab| tab.id.clone() {
                    TabsContent(value = tab.id.clone(), keep_mounted = true, class = "tab-body") {
                        TabBody(tab = tab.clone())
                    }
                }
            }
        }
    }
}

#[component]
fn TabHeader(tab: Tab) -> impl IntoView {
    let workbench = Workbench::current();
    let tab_drag = TabDrag::current();
    let header_ref = NodeRef::new();
    let id = tab.id.clone();
    let tab_id = StoredValue::new_local(tab.id.clone());
    let label = StoredValue::new_local(tab.clone());
    let is_ssh = workbench
        .app
        .session(&tab.session)
        .is_some_and(|session| session.protocol == PROTOCOL_SFTP);
    let is_local = workbench
        .app
        .session(&tab.session)
        .is_some_and(|session| session.is_local());
    let is_terminal = tab.kind == TAB_TERMINAL;
    let is_browser = tab.kind == TAB_BROWSER;
    let endpoint = StoredValue::new_local(
        workbench
            .app
            .session(&tab.session)
            .map(|session| session.endpoint()),
    );
    let connection = tab
        .terminal
        .as_ref()
        .map(|terminal| RwSignal::from(terminal.connection.clone()));
    let terminal_status = move || connection.map_or(Connection::Closed, |status| status.get());
    let title = move || label.with_value(|tab| tab.display_title(workbench));
    let tooltip = move || Some(label.with_value(|tab| tab.tooltip(workbench.app)));
    let cannot_move = Signal::derive_local(move || workbench.tabs.with(|tabs| tabs.len() <= 1));
    let pane = tab.pane;
    let pointer_after = move |x: f32| {
        header_ref.window_bounds().is_some_and(|bounds| {
            let scale = header_ref.scale().max(0.01);
            let center = (bounds.origin.x.0 + bounds.size.width.0 * 0.5) / scale;
            x >= center
        })
    };
    view! {
        ContextMenu {
            ContextMenuTrigger(class = "tab-wrap") {
                row(class = "tab-header", node_ref = header_ref,
                    attr:title = localized(tooltip),
                    class:chosen = move || tab_id.with_value(|id| workbench.selected(pane, id)),
                    class:dragging = move || tab_id.with_value(|id| tab_drag.is_dragging(id)),
                    on:pointer_down:capture = move |event| {
                        if event.button == Some(PointerButton::Middle) {
                            event.prevent_default();
                            event.stop_propagation();
                            tab_id.with_value(|id| workbench.close_tab(pane, id));
                        }
                    },
                    on:pointer_down = move |event| {
                        if event.button == Some(PointerButton::Primary) && event.primary {
                            let id = tab_id.get_value();
                            let text = label.with_value(|tab| tab.display_title(workbench));
                            tab_drag.arm(id, pane, text, is_terminal, event);
                        }
                    },
                    on:pointer_move = move |event| {
                        if let Some((dragged_id, dragged_pane)) = tab_drag.dragged_info_untracked() {
                            let hovered = tab_id.get_value();
                            let after = pointer_after(event.position.x.0);
                            tab_drag.set_target(tab_drop_target(
                                workbench,
                                &dragged_id,
                                dragged_pane,
                                pane,
                                &hovered,
                                after,
                            ));
                            event.stop_propagation();
                        }
                    },
                    on:pointer_up = move |event| {
                        if event.button == Some(PointerButton::Primary) && tab_drag.active_untracked() {
                            if let Some((dragged_id, dragged_pane)) = tab_drag.dragged_info_untracked() {
                                let hovered = tab_id.get_value();
                                let after = pointer_after(event.position.x.0);
                                tab_drag.set_target(tab_drop_target(
                                    workbench,
                                    &dragged_id,
                                    dragged_pane,
                                    pane,
                                    &hovered,
                                    after,
                                ));
                            }
                            tab_drag.commit(workbench, event.id);
                            event.stop_propagation();
                        }
                    }
                ) {
                    if move || tab_id.with_value(|id| tab_drag.drop_side(id) == Some(false)) {
                        box(class = "tab-drop-indicator before", a11y:hidden = true) {}
                    }
                    TabsTrigger(value = tab.id.clone(), class = "tab-trigger", class:terminal-tab = is_terminal,
                        a11y:label = localized(move || if is_terminal { format!("{}，{}", title(), terminal_status().label()) } else { title() })
                    ) {
                        if move || is_terminal {
                            TerminalStatus(status = Signal::derive_local(terminal_status), endpoint = endpoint)
                        } else {
                            Icon(icon = TAB_FOLDER, size = IconSize::Sm, class = "tab-kind-icon")
                        }
                        {localized(title)}
                    }
                    Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, class = "close-tab",
                        a11y:label = live("Close tab"),
                        on:pointer_down = move |event| event.stop_propagation(),
                        on:click = move |event| {
                            event.stop_propagation();
                            workbench.close_tab(pane, &id);
                        }
                    ) { Icon(icon = CROSS, size = IconSize::Sm) }
                    if move || tab_id.with_value(|id| tab_drag.drop_side(id) == Some(true)) {
                        box(class = "tab-drop-indicator after", a11y:hidden = true) {}
                    }
                }
            }
            ContextMenuContent {
                if move || is_terminal {
                    MenuItem(on_select = UnsyncCallback::new(move |()| label.with_value(|tab| {
                        if let Some(session) = workbench.app.session(&tab.session) {
                            workbench.open_browser(pane, &session, tab.path.get_untracked());
                        }
                    }))) { {tr("Open file browser")} }
                    if move || connection.is_some_and(|status| status.with(Connection::is_closed)) {
                        MenuItem(on_select = UnsyncCallback::new(move |()| label.with_value(|tab| {
                            if let Some(terminal) = &tab.terminal {
                                workbench.select(pane, &tab.id);
                                terminal.retry();
                            }
                        }))) { {if is_local { tr("Restart") } else { tr("Reconnect") }} }
                    }
                }
                if move || is_browser && (is_local || is_ssh) {
                    MenuItem(on_select = UnsyncCallback::new(move |()| label.with_value(|tab| {
                        if let Some(session) = workbench.app.session(&tab.session) {
                            workbench.open_terminal(pane, &session, tab.path.get_untracked(), None);
                        }
                    }))) { {tr("Open terminal")} }
                }
                if move || is_browser || is_terminal {
                    MenuItem(on_select = UnsyncCallback::new(move |()| label.with_value(|tab| workbench.duplicate(tab)))) { {tr("Duplicate tab")} }
                    MenuItem(disabled = cannot_move, on_select = UnsyncCallback::new(move |()| {
                        let id = label.with_value(|tab| tab.id.clone());
                        workbench.move_to_new_pane(&id);
                    })) { {tr("Move to new pane")} }
                }
                if move || is_ssh {
                    MenuItem(on_select = UnsyncCallback::new(move |()| {
                        if let Some(host) = label.with_value(|tab| workbench.app.session(&tab.session)).and_then(|session| session.host) {
                            copy_text(workbench, host);
                        }
                    })) { {tr("Copy IP")} }
                    MenuItem(on_select = UnsyncCallback::new(move |()| label.with_value(|tab| {
                        if let Some(session) = workbench.app.session(&tab.session) {
                            monitor::open(workbench, session);
                        }
                    }))) { {tr("Server monitor")} }
                }
                if move || is_browser {
                    TabDirectoryMenu(tab = label.get_value())
                }
            }
        }
    }
}

#[component]
fn TerminalStatus(
    status: Signal<Connection, LocalStorage>,
    endpoint: StoredValue<Option<String>, LocalStorage>,
) -> impl IntoView {
    view! {
        Tooltip {
            TooltipTrigger(class = "tab-status-trigger") {
                box(class = "tab-status-dot", a11y:hidden = true,
                    class:connected = move || status.get() == Connection::Connected,
                    class:connecting = move || status.get() == Connection::Connecting
                )
            }
            TooltipContent(placement = Placement::BOTTOM) {
                {localized(move || endpoint.with_value(|endpoint| match endpoint {
                    Some(endpoint) => format!("{} · {endpoint}", status.get().label()),
                    None => status.get().label().into(),
                }))}
            }
        }
    }
}

#[component]
fn TabBody(tab: Tab) -> impl IntoView {
    match tab.kind.as_str() {
        TAB_TERMINAL => AnyView::new(view! { Terminal(tab = tab) }),
        _ => AnyView::new(view! { Directory(tab = tab) }),
    }
}
