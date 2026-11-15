use xsftp_core::{WindowModel, PROTOCOL_SFTP, TAB_BROWSER, TAB_TERMINAL};
use zgui::prelude::*;

use zgui_ui::prelude::*;
use zgui_ui_icons::prelude::*;
use zgui_ui_icons::set::{
    mark::{CROSS, PLUS},
    ui::{ELLIPSIS, PANEL_LEFT},
};
use zgui_ui_primitives::{Binding, Orientation, Placement};

use super::{
    browser::DirectoryProps,
    dialogs::{copy_text, FileCommandDialogProps, HostDialogProps, TaskPromptProps},
    editor::EditorDialogProps,
    monitor,
    sessions::SessionsProps,
    settings::SettingsDialogProps,
    state::{Tab, Workbench},
    tasks::TransfersProps,
    terminal::{Connection, TerminalProps},
};

#[component]
pub fn Workspace(model: WindowModel) -> impl IntoView {
    let workbench = Workbench::new(model.id, model.tabs);
    provide_local_context(workbench);

    view! {
        column(class = "workbench") {
            Toolbar()
            ResizablePanelGroup(direction = Orientation::Vertical, class = "work-area", label = "工作区") {
                ResizablePanel(default_size = 76.0, min_pixels = 230.0, class = "browsing-area") {
                    ResizablePanelGroup(class = "panes", label = "文件分栏") {
                        for pane in move || workbench.panes(), key = |pane: &u32| *pane {
                            if move || workbench.panes().first() != Some(&pane) {
                                ResizableHandle(label = "调整分栏宽度", order = {u64::from(pane) * 2})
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
                ResizableHandle(label = "调整传输队列高度")
                ResizablePanel(default_size = 24.0, min_pixels = 43.0, class = "transfer-slot",
                    class:folded = move || !workbench.transfers_expanded.get()
                ) {
                    Transfers()
                }
            }
            Sessions()
            FileCommandDialog()
            EditorDialog()
            HostDialog()
            TaskPrompt()
        }
    }
}

#[component]
fn Toolbar() -> impl IntoView {
    let workbench = Workbench::current();
    let windows = StoredValue::new_local(use_windows());
    let title = move || {
        let running = workbench.tasks.with(|tasks| {
            tasks
                .iter()
                .filter(|task| !xsftp_core::task_is_finished(&task.status))
                .count()
        });
        if running == 0 {
            "传输队列空闲".into()
        } else {
            format!("{running} 个未结束任务")
        }
    };
    view! {
        row(class = "top-bar") {
            row(class = "brand") {
                box(class = "brand-mark") { "↔" }
                text(class = "wordmark") { "xsftp" }
            }
            Button(size = ButtonSize::Sm, on:click = move |_| workbench.session_dialog.set(true)) { "会话" }
            SettingsDialog()
            DropdownMenu {
                DropdownMenuTrigger(size = ButtonSize::Sm, variant = ButtonVariant::Ghost, a11y:label = "工作区菜单") {
                    Icon(icon = ELLIPSIS, size = IconSize::Sm)
                }
                DropdownMenuContent {
                    MenuItem(on_select = UnsyncCallback::new(move |()| {
                        let core = workbench.core();
                        workbench.run(async move { core.create_window().await }, move |model| {
                            windows.with_value(|windows| super::open_window(windows, model));
                        });
                    })) { "新建窗口" }
                    MenuItem(on_select = UnsyncCallback::new(move |()| workbench.reload())) { "刷新工作区" }
                }
            }
            spacer()
            text(class = "top-status") {{title}}
        }
    }
}

#[component]
fn Pane(pane: u32) -> impl IntoView {
    let workbench = Workbench::current();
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
            on:pointer_down:capture = move |_| workbench.focused.set(pane)
        ) {
            if move || folded() {
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, a11y:label = "展开分栏",
                    on:click = move |_| toggle()
                ) { Icon(icon = PANEL_LEFT, size = IconSize::Sm) }
            }
            Tabs(value = Binding::controlled(selected, move |id: String| workbench.select(pane, &id)),
                class = "pane-tabs"
            ) {
                row(class = "pane-bar") {
                    TabsList(class = "tab-strip", variant = TabsListVariant::Line) {
                        for tab in move || tabs(), key = |tab: &Tab| tab.id.clone() {
                            TabHeader(tab = tab)
                        }
                    }
                    row(class = "pane-actions") {
                        Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, a11y:label = "折叠分栏",
                            on:click = move |_| toggle()
                        ) { Icon(icon = PANEL_LEFT, size = IconSize::Sm) }
                        Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, a11y:label = "打开会话管理",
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
    let id = tab.id.clone();
    let label = StoredValue::new_local(tab.clone());
    let is_ssh = workbench
        .app
        .session(&tab.session)
        .is_some_and(|session| session.protocol == PROTOCOL_SFTP);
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
    let title = move || label.with_value(|tab| tab.title(workbench.app));
    let cannot_move = Signal::derive_local(move || workbench.tabs.with(|tabs| tabs.len() <= 1));
    let pane = tab.pane;
    view! {
        ContextMenu {
            ContextMenuTrigger(class = "tab-wrap") {
                row(class = "tab-header", class:chosen = move || workbench.selected(pane, &label.with_value(|tab| tab.id.clone()))) {
                    TabsTrigger(value = tab.id.clone(), class = "tab-trigger", class:terminal-tab = is_terminal,
                        a11y:label = move || if is_terminal { format!("{}，{}", title(), terminal_status().label()) } else { title() }
                    ) {
                        if move || is_terminal {
                            TerminalStatus(status = Signal::derive_local(terminal_status), endpoint = endpoint)
                        }
                        {title}
                    }
                    Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, class = "close-tab",
                        a11y:label = "关闭标签页", on:click = move |event| {
                            event.stop_propagation();
                            workbench.close_tab(pane, &id);
                        }
                    ) { Icon(icon = CROSS, size = IconSize::Sm) }
                }
            }
            ContextMenuContent {
                if move || is_terminal {
                    MenuItem(on_select = UnsyncCallback::new(move |()| label.with_value(|tab| {
                        if let Some(session) = workbench.app.session(&tab.session) {
                            workbench.open_browser(pane, &session, tab.path.get_untracked());
                        }
                    }))) { "打开文件浏览" }
                    if move || connection.is_some_and(|status| status.with(Connection::is_closed)) {
                        MenuItem(on_select = UnsyncCallback::new(move |()| label.with_value(|tab| {
                            if let Some(terminal) = &tab.terminal {
                                workbench.select(pane, &tab.id);
                                terminal.retry();
                            }
                        }))) { "重新连接" }
                    }
                }
                if move || is_browser && is_ssh {
                    MenuItem(on_select = UnsyncCallback::new(move |()| label.with_value(|tab| {
                        if let Some(session) = workbench.app.session(&tab.session) {
                            workbench.open_terminal(pane, &session, tab.path.get_untracked(), None);
                        }
                    }))) { "打开终端" }
                }
                if move || is_browser || is_terminal {
                    MenuItem(on_select = UnsyncCallback::new(move |()| label.with_value(|tab| workbench.duplicate(tab)))) { "复制标签页" }
                    MenuItem(disabled = cannot_move, on_select = UnsyncCallback::new(move |()| {
                        let id = label.with_value(|tab| tab.id.clone());
                        workbench.move_to_new_pane(&id);
                    })) { "移到新分栏" }
                }
                if move || is_ssh {
                    MenuItem(on_select = UnsyncCallback::new(move |()| {
                        if let Some(host) = label.with_value(|tab| workbench.app.session(&tab.session)).and_then(|session| session.host) {
                            copy_text(workbench, host);
                        }
                    })) { "复制 IP" }
                    MenuItem(on_select = UnsyncCallback::new(move |()| label.with_value(|tab| {
                        if let Some(session) = workbench.app.session(&tab.session) {
                            monitor::open(workbench, session);
                        }
                    }))) { "监控状态" }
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
                {move || endpoint.with_value(|endpoint| match endpoint {
                    Some(endpoint) => format!("{} · {endpoint}", status.get().label()),
                    None => status.get().label().into(),
                })}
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
