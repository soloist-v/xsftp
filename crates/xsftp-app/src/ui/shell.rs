use std::collections::HashMap;

use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use xsftp_core::{
    Settings, ThemeTokens, OP_EXTRACT, OP_MOVE, TAB_BROWSER, TAB_SETTINGS, TAB_TERMINAL, TASK_CANCELLED,
    TASK_COMPLETED, TASK_FAILED,
};

use super::browser::FileBrowser;
use super::dialogs::{PromptDialog, DialogLayer, HostKeyDialog, OpenOverlay};
use super::editor::EditorOverlay;
use super::layout::{pane_order, pane_position, split_after};
use super::layout_drag::{self, Dragged};
use super::monitor::MonitorLayer;
use super::pane_widths;
use super::sessions::SessionManager;
use super::settings::SettingsTab;
use super::state::{reload_browsers, show_toast, ReloadScope, spawn_core, Shell};
use super::tasks::TaskDock;
use super::tab_menu::{self, TabContextMenu};
use super::terminal::TerminalTab;
use crate::i18n::t;
use crate::platform;
use crate::runtime::core;

#[component]
pub fn ShellView(window_id: String) -> Element {
    crate::i18n::use_language();
    let mut shell = Shell {
        window_id: use_signal(|| window_id.clone()),
        tabs: use_signal(Vec::new),
        focus: use_signal(|| xsftp_core::PANE_LEFT.to_string()),
        sessions: use_signal(Vec::new),
        tasks: use_signal(Vec::new),
        theme: use_signal(ThemeTokens::dark),
        themes: use_signal(Vec::new),
        settings: use_signal(blank_settings),
        menu: use_signal(|| false),
        tab_menu: use_signal(|| None),
        session_manager: use_signal(|| false),
        dialog: use_signal(|| None),
        editor: use_signal(|| None),
        host_key: use_signal(|| None),
        terminal_host_key: use_signal(|| None),
        opening: use_signal(|| None),
        prompt: use_signal(|| None),
        clip_count: use_signal(|| 0usize),
        browse_reload: use_signal(|| (0u64, ReloadScope::All)),
        drag_over: use_signal(|| None),
        layout_drag: use_signal(|| None),
        pane_widths: use_signal(Vec::new),
        pane_collapsed: use_signal(Default::default),
        pane_resizing: use_signal(|| false),
        views: use_signal(HashMap::new),
        task_columns: use_signal(Default::default),
        task_height: use_signal(|| None),
        listings: use_signal(Default::default),
        nav: use_signal(HashMap::new),
        reveal: use_signal(HashMap::new),
        terminals: use_signal(HashMap::new),
        monitors: use_signal(Vec::new),
        toast: use_signal(|| None),
        toast_gen: use_signal(|| 0u64),
        tick: use_signal(|| 0u64),
    };
    use_context_provider(|| shell);
    use_hook(|| {
        let _ = dioxus::document::eval(
            r#"
            if (window.__xsftpNoSelect) return;
            window.__xsftpNoSelect = true;
            const editable = (event) => {
                const target = event.target instanceof Element ? event.target : event.target?.parentElement;
                // Terminal output is selectable, and its menu must preserve that selection.
                return target && target.closest && target.closest("input, textarea, .term");
            };
            document.addEventListener("selectstart", (event) => {
                if (!editable(event)) event.preventDefault();
            }, true);
            document.addEventListener("dragstart", (event) => {
                if (!editable(event)) event.preventDefault();
            }, true);
            document.addEventListener("pointerdown", (event) => {
                if (editable(event)) return;
                const selection = window.getSelection && window.getSelection();
                if (selection) selection.removeAllRanges();
            }, true);
            "#,
        );
    });
    let id = window_id.clone();
    use_effect(move || {
        let id = id.clone();
        spawn_core(
            async move {
                let windows = core().windows().await?;
                let sessions = core().sessions().await?;
                let themes = core().themes().await?;
                let settings = core().settings().await?;
                let theme = core().active_theme().await?;
                Ok::<_, xsftp_core::Error>((windows, sessions, themes, settings, theme))
            },
            move |result| {
                if let Ok((windows, sessions, themes, settings, theme)) = result {
                    if let Some(mut window) = windows.into_iter().find(|window| window.id == id) {
                        let local_home = sessions.iter()
                            .find(|session| session.id == xsftp_core::LOCAL_SESSION_ID)
                            .map(|session| session.home_dir.as_str())
                            .unwrap_or("~");
                        let migrated = super::layout::migrate_session_tabs(&mut window.tabs, local_home);
                        shell.tabs.set(window.tabs);
                        if migrated {
                            super::state::persist_tabs(shell);
                        }
                    }
                    shell.sessions.set(sessions);
                    shell.themes.set(themes);
                    shell.settings.set(settings);
                    shell.theme.set(theme.tokens);
                }
            },
        );
    });
    use_hook(|| {
        spawn(async move {
            // Only failures that happen from now on are toasted by this window.
            let mut failure_cursor = core().task_failure_cursor();
            let mut seen_sessions = core().session_generation();
            loop {
                futures_timer::Delay::new(std::time::Duration::from_millis(150)).await;
                let abandoned = shell.terminal_host_key.peek().as_ref().is_some_and(|pending| pending.reply.is_closed());
                if abandoned { shell.terminal_host_key.set(None); }
                // Sessions can change from any window; every list and menu reads this one signal.
                let generation = core().session_generation();
                if generation != seen_sessions {
                    seen_sessions = generation;
                    spawn_core(async move { core().sessions().await }, move |result| {
                        if let Ok(list) = result {
                            if *shell.sessions.peek() != list {
                                shell.sessions.set(list);
                            }
                        }
                    });
                }
                let (next_cursor, failures) = core().task_failures_since(failure_cursor);
                failure_cursor = next_cursor;
                if let Some(text) = crate::format::failure_toast(&failures) {
                    show_toast(shell, text, FAILURE_TOAST_SECS);
                }
                refresh_tasks(shell);
                let prompt = core().prompt();
                if shell.prompt.peek().as_ref() != prompt.as_ref() {
                    shell.prompt.set(prompt);
                }
                let clips = core().clipboard().items.len();
                if *shell.clip_count.peek() != clips {
                    shell.clip_count.set(clips);
                }
                if shell.opening.peek().is_some() {
                    let tick = shell.tick.peek().wrapping_add(1);
                    shell.tick.set(tick);
                }
            }
        });
    });

    // Widths set for one number of panes mean nothing for another: start equal again.
    use_effect(move || {
        let order = pane_order(&shell.tabs.read());
        let count = order.len();
        if !shell.pane_widths.peek().is_empty() && shell.pane_widths.peek().len() != count {
            shell.pane_widths.set(Vec::new());
        }
        if shell.pane_collapsed.peek().iter().any(|pane| !order.contains(pane)) {
            shell.pane_collapsed.write().retain(|pane| order.contains(pane));
        }
    });

    let tabs = shell.tabs.read().clone();
    let panes: Vec<String> = pane_order(&tabs).into_iter().map(|pane| pane.to_string()).collect();
    let layout_drag = shell.layout_drag.read().clone().filter(|drag| drag.moved);
    let ghost = layout_drag.as_ref().map(|drag| match &drag.item {
        Dragged::Tab(id) => tabs
            .iter()
            .find(|tab| &tab.id == id)
            .map(|tab| tab_title(tab, &shell.sessions.read()))
            .unwrap_or_default(),
        Dragged::Pane(pane) => format!("{} {}", t("pane.ghost"), pane_position(&tabs, *pane)),
    });
    let style = shell.theme.read().css_vars();
    let scheme = if shell.theme.read().is_dark() { "dark" } else { "light" };
    let desktop = platform::is_desktop();

    rsx! {
        style { {include_str!("../../assets/main.css")} }
        div {
            class: if layout_drag.is_some() {
                "app layout-dragging"
            } else if (shell.pane_resizing)() {
                "app pane-resizing"
            } else {
                "app"
            },
            style: "{style}",
            "data-scheme": "{scheme}",
            // Files released outside a file list must never navigate the WebView.
            ondragover: |event| event.prevent_default(),
            ondrop: |event| event.prevent_default(),
            div { class: "titlebar",
                span {
                    class: "brand",
                    onmousedown: move |_| { if desktop { dioxus::desktop::window().drag(); } },
                    {t("app.name")}
                }
                div { class: "menu-wrap",
                    button { class: "menu-btn", onmousedown: |event| event.stop_propagation(), onclick: move |_| shell.menu.set(!(shell.menu)()), {t("menu.main")} }
                    if (shell.menu)() {
                        div {
                            class: "menu-backdrop",
                            onmousedown: move |event| {
                                event.stop_propagation();
                                shell.menu.set(false);
                            },
                            onclick: |event| event.stop_propagation(),
                        }
                        div { class: "menu", onmousedown: |event| event.stop_propagation(),
                            button { onclick: move |_| { shell.menu.set(false); open_singleton(shell, TAB_SETTINGS); }, {t("menu.settings")} }
                            div { class: "menu-sub",
                                button { class: "menu-parent",
                                    span { {t("menu.theme")} }
                                    span { class: "menu-caret", "›" }
                                }
                                div { class: "submenu",
                                    for theme in shell.themes.read().clone() {
                                        {
                                            let current = shell.settings.read().theme_id == theme.id;
                                            let id = theme.id.clone();
                                            let tokens = theme.tokens.clone();
                                            let name = theme.name.clone();
                                            rsx! {
                                                button {
                                                    key: "{theme.id}",
                                                    class: if current { "current" } else { "" },
                                                    onclick: move |_| {
                                                        let id = id.clone();
                                                        shell.theme.set(tokens.clone());
                                                        shell.settings.with_mut(|settings| settings.theme_id = id.clone());
                                                        shell.menu.set(false);
                                                        spawn_core(async move { core().set_theme_id(&id).await }, |_| {});
                                                    },
                                                    {name}
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                button {
                    id: "sessions-trigger",
                    class: "menu-btn",
                    "aria-label": t("menu.sessions"),
                    "aria-haspopup": "dialog",
                    "aria-expanded": (shell.session_manager)(),
                    onmousedown: |event| event.stop_propagation(),
                    onclick: move |_| {
                        shell.menu.set(false);
                        shell.session_manager.set(true);
                    },
                    {t("menu.sessions")}
                }
                span {
                    class: "spacer",
                    onmousedown: move |_| { if desktop { dioxus::desktop::window().drag(); } },
                }
                if desktop {
                    div { class: "window-controls",
                        button { class: "win-btn", title: t("window.min"), onmousedown: |event| event.stop_propagation(), onclick: move |_| dioxus::desktop::window().window.set_minimized(true),
                            svg { class: "win-icon", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.25",
                                path { d: "M3.5 8h9" }
                            }
                        }
                        button { class: "win-btn", title: t("window.max"), onmousedown: |event| event.stop_propagation(), onclick: move |_| dioxus::desktop::window().toggle_maximized(),
                            svg { class: "win-icon", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.25",
                                path { d: "M3.5 3.5h9v9h-9z" }
                            }
                        }
                        button { class: "win-btn close", title: t("window.close"), onmousedown: |event| event.stop_propagation(), onclick: move |_| close_window(shell),
                            svg { class: "win-icon", view_box: "0 0 16 16", fill: "none", stroke: "currentColor", stroke_width: "1.25",
                                path { d: "M4.2 4.2l7.6 7.6M11.8 4.2l-7.6 7.6" }
                            }
                        }
                    }
                }
            }
            div { class: "body",
                for pane in panes {
                    PaneColumn { key: "{pane}", pane }
                }
            }
            TaskDock {}
            if let Some(menu) = shell.tab_menu.read().clone() {
                TabContextMenu { key: "{menu.tab_id}:{menu.x}:{menu.y}", menu }
            }
            MonitorLayer {}
            if (shell.session_manager)() {
                SessionManager {}
            }
            DialogLayer {}
            EditorOverlay {}
            HostKeyDialog {}
            PromptDialog {}
            OpenOverlay {}
            if let (Some(drag), Some(label)) = (layout_drag.as_ref(), ghost) {
                div {
                    class: "drag-ghost",
                    style: "left: {drag.x + 12.0}px; top: {drag.y + 12.0}px;",
                    "{label}"
                }
            }
            if let Some(text) = shell.toast.read().clone() {
                div { class: "toast", onclick: move |_| shell.toast.set(None), {text} }
            }
        }
    }
}

fn blank_settings() -> Settings {
    Settings {
        language: "system".into(),
        theme_id: xsftp_core::DEFAULT_THEME_ID.into(),
        concurrent_transfers: 3,
        confirm_delete: true,
        auto_resume: true,
        temp_cleanup_days: 7,
    }
}

fn tab_title(tab: &xsftp_core::TabModel, sessions: &[xsftp_core::Session]) -> String {
    match tab.kind.as_str() {
        TAB_SETTINGS => t("tab.settings").into(),
        TAB_TERMINAL => format!("{} · {}", t("tab.terminal"), session_name(tab, sessions)),
        _ => session_name(tab, sessions),
    }
}

fn session_name(tab: &xsftp_core::TabModel, sessions: &[xsftp_core::Session]) -> String {
    sessions
        .iter()
        .find(|session| Some(&session.id) == tab.session_id.as_ref())
        .map(|session| session.name.clone())
        .unwrap_or_else(|| t("tab.local").into())
}

#[component]
fn PaneColumn(pane: String) -> Element {
    let mut shell = use_context::<Shell>();
    let number = xsftp_core::pane_index(&pane);
    let all_tabs = shell.tabs.read().clone();
    let multi = pane_order(&all_tabs).len() > 1;
    let pane_tabs: Vec<_> = all_tabs
        .iter()
        .filter(|tab| xsftp_core::pane_index(&tab.pane) == number)
        .cloned()
        .collect();
    let active = pane_tabs
        .iter()
        .find(|tab| tab.active)
        .cloned()
        .or_else(|| pane_tabs.first().cloned());
    let focused = shell.focus.read().as_str() == pane;
    let collapsed = shell.pane_collapsed.read().contains(&number);
    let drag = shell.layout_drag.read().clone();
    let pane_class = format!(
        "pane{}{}{}{}{}",
        if focused { " focused" } else { "" },
        drag.as_ref().map_or("", |drag| drag.pane_marker_class(number)),
        drag.as_ref().map_or("", |drag| drag.pane_into_class(number)),
        if drag.as_ref().is_some_and(|drag| drag.is_dragging_pane(number)) { " dragging" } else { "" },
        if collapsed { " collapsed" } else { "" },
    );
    let session_pane = pane.clone();
    let order = pane_order(&all_tabs);
    let place = order.iter().position(|candidate| *candidate == number);
    let pane_style = if collapsed {
        "flex: 0 0 36px; min-width: 36px;".into()
    } else {
        // Dioxus merges inline styles, so explicitly reset every property
        // changed by collapse even when the panes normally share equal widths.
        let normal = pane_widths::pane_style(&shell.pane_widths.read(), place, order.len());
        if normal.is_empty() { "flex: 1 1 0px; min-width: 0px;".into() }
        else { format!("{normal} min-width: 0px;") }
    };
    // The divider between this pane and the one on its left.
    let divider = place.and_then(|place| place.checked_sub(1))
        .filter(|left| !collapsed && !shell.pane_collapsed.read().contains(&order[*left]));
    rsx! {
        div {
            class: "{pane_class}",
            style: "{pane_style}",
            "data-xsftp-pane": "{number}",
            // File rows stop click/pointerdown propagation. Mousedown still
            // reaches the pane for both buttons, before selection or a menu.
            onmousedown: {
                let pane = pane.clone();
                move |event| {
                    if !matches!(event.trigger_button(), Some(MouseButton::Primary | MouseButton::Secondary)) {
                        return;
                    }
                    if shell.focus.peek().as_str() != pane {
                        shell.focus.set(pane.clone());
                    }
                }
            },
            if let Some(divider) = divider {
                div {
                    class: "pane-resizer",
                    onpointerdown: move |event| {
                        event.stop_propagation();
                        if event.trigger_button() != Some(MouseButton::Primary) {
                            return;
                        }
                        let point = event.client_coordinates();
                        pane_widths::press(shell, divider, point.x, point.y, event.pointer_id());
                    },
                    // Back to equal widths.
                    ondoubleclick: move |_| shell.pane_widths.set(Vec::new()),
                }
            }
            div {
                class: if multi { "tabs draggable" } else { "tabs" },
                "data-xsftp-pane-bar": "{number}",
                onpointerdown: move |event| {
                    // Only the empty part of the bar grabs the pane; tabs and buttons stop the event.
                    if !multi || event.trigger_button() != Some(MouseButton::Primary) {
                        return;
                    }
                    let point = event.client_coordinates();
                    layout_drag::press(shell, Dragged::Pane(number), point.x, point.y, event.pointer_id());
                },
                div { class: "tab-scroll",
                    for tab in pane_tabs.iter().cloned() {
                        {
                            let tab_id = tab.id.clone();
                            let close_id = tab.id.clone();
                            let press_id = tab.id.clone();
                            let menu_id = tab.id.clone();
                            let has_menu = matches!(tab.kind.as_str(), TAB_BROWSER | TAB_TERMINAL);
                            let active_tab = active.as_ref().map(|item| item.id.as_str()) == Some(tab.id.as_str());
                            let tab_class = format!(
                                "tab{}{}{}",
                                if active_tab { " active" } else { "" },
                                drag.as_ref().map_or("", |drag| drag.tab_marker_class(&tab.id)),
                                if drag.as_ref().is_some_and(|drag| drag.is_dragging_tab(&tab.id)) { " dragging" } else { "" },
                            );
                            rsx! {
                                button {
                                    key: "{tab.id}",
                                    class: "{tab_class}",
                                    "data-xsftp-tab": "{tab.id}",
                                    "aria-haspopup": has_menu.then_some("menu"),
                                    oncontextmenu: move |event| {
                                        event.prevent_default();
                                        event.stop_propagation();
                                        let point = event.client_coordinates();
                                        tab_menu::open(shell, &menu_id, point.x, point.y);
                                    },
                                    onpointerdown: move |event| {
                                        event.stop_propagation();
                                        if event.trigger_button() != Some(MouseButton::Primary) {
                                            return;
                                        }
                                        let point = event.client_coordinates();
                                        layout_drag::press(shell, Dragged::Tab(press_id.clone()), point.x, point.y, event.pointer_id());
                                    },
                                    onclick: move |event| {
                                        event.stop_propagation();
                                        activate_tab(shell, &tab_id);
                                    },
                                    span { {tab_title(&tab, &shell.sessions.read())} }
                                    span {
                                        class: "x",
                                        // A press on the close mark must not start dragging the tab.
                                        onpointerdown: |event| event.stop_propagation(),
                                        onclick: move |event| {
                                            event.stop_propagation();
                                            close_tab(shell, &close_id);
                                        },
                                        "×"
                                    }
                                }
                            }
                        }
                    }
                }
                button {
                    class: "pane-toggle",
                    title: if collapsed { t("pane.expand") } else { t("pane.collapse") },
                    "aria-label": if collapsed { format!("{} {}", t("pane.expand"), place.unwrap_or(0) + 1) } else { format!("{} {}", t("pane.collapse"), place.unwrap_or(0) + 1) },
                    "aria-expanded": !collapsed,
                    "data-xsftp-pane-toggle": "{number}",
                    onpointerdown: |event| event.stop_propagation(),
                    onmousedown: |event| event.stop_propagation(),
                    onclick: move |event| {
                        event.stop_propagation();
                        shell.pane_collapsed.with_mut(|panes| {
                            if !panes.remove(&number) { panes.insert(number); }
                        });
                    },
                    svg { width: "16", height: "16", view_box: "0 0 20 20", fill: "none", stroke: "currentColor", stroke_width: "1.5", stroke_linecap: "round", stroke_linejoin: "round", "aria-hidden": "true",
                        path { d: if collapsed { "M7 5l5 5-5 5" } else { "M12 5l-5 5 5 5" } }
                    }
                }
                button {
                    class: "pane-add",
                    title: t("sessions.title"),
                    "aria-label": t("sessions.title"),
                    "aria-haspopup": "dialog",
                    "aria-expanded": (shell.session_manager)(),
                    onpointerdown: |event| event.stop_propagation(),
                    onmousedown: |event| event.stop_propagation(),
                    onclick: move |event| {
                        event.stop_propagation();
                        shell.focus.set(session_pane.clone());
                        shell.menu.set(false);
                        shell.tab_menu.set(None);
                        shell.session_manager.set(true);
                    },
                    svg { width: "16", height: "16", view_box: "0 0 20 20", fill: "none", stroke: "currentColor", stroke_width: "1.5", stroke_linecap: "round", "aria-hidden": "true",
                        path { d: "M10 4v12M4 10h12" }
                    }
                }
            }
            div { class: "pane-body",
                // Keep browser DOM and state alive while another tab is shown.
                // An inactive browser defers its first directory request until selected.
                for tab in pane_tabs.iter().filter(|tab| tab.kind == TAB_BROWSER) {
                    FileBrowser {
                        key: "{tab.id}:{tab.session_id.clone().unwrap_or_default()}:{tab.path.clone().unwrap_or_default()}",
                        tab_id: tab.id.clone(),
                        session_id: tab.session_id.clone().unwrap_or_default(),
                        path: tab.path.clone().unwrap_or_else(|| "/".into()),
                        active: active.as_ref().is_some_and(|shown| shown.id == tab.id),
                    }
                }
                if let Some(tab) = active {
                    if tab.kind == TAB_SETTINGS {
                        SettingsTab {}
                    } else if tab.kind == TAB_TERMINAL {
                        TerminalTab { key: "{tab.id}", tab_id: tab.id.clone() }
                    }
                }
            }
        }
    }
}

fn open_singleton(mut shell: Shell, kind: &str) {
    let pane = shell.focus.read().clone();
    shell.pane_collapsed.write().remove(&xsftp_core::pane_index(&pane));
    let existing = shell
        .tabs
        .read()
        .iter()
        .find(|tab| tab.kind == kind && tab.pane == pane)
        .map(|tab| tab.id.clone());
    if let Some(id) = existing {
        activate_tab(shell, &id);
        return;
    }
    let window_id = shell.window_id.read().clone();
    let pane_for_tab = pane.clone();
    shell.tabs.with_mut(|tabs| {
        for tab in tabs.iter_mut() {
            if tab.pane == pane_for_tab {
                tab.active = false;
            }
        }
        tabs.push(xsftp_core::TabModel {
            id: format!("{kind}-{}", tabs.len()),
            window_id,
            kind: kind.to_string(),
            session_id: None,
            path: None,
            sort_index: tabs.len() as i32,
            active: true,
            pane: pane_for_tab,
        });
    });
    super::state::persist_tabs(shell);
}

pub(super) fn activate_tab(mut shell: Shell, tab_id: &str) {
    shell.tab_menu.set(None);
    let pane = shell
        .tabs
        .read()
        .iter()
        .find(|tab| tab.id == tab_id)
        .map(|tab| tab.pane.clone());
    let Some(pane) = pane else {
        return;
    };
    shell.pane_collapsed.write().remove(&xsftp_core::pane_index(&pane));
    shell.focus.set(pane.clone());
    shell.tabs.with_mut(|tabs| {
        for tab in tabs.iter_mut() {
            if tab.pane == pane {
                tab.active = tab.id == tab_id;
            }
        }
    });
    super::state::persist_tabs(shell);
}

fn close_tab(mut shell: Shell, tab_id: &str) {
    shell.tab_menu.set(None);
    let mut next_focus = None;
    let mut views = shell.views;
    let mut listings = shell.listings;
    let mut nav = shell.nav;
    let mut reveal = shell.reveal;
    let mut terminals = shell.terminals;
    shell.tabs.with_mut(|tabs| {
        let Some(pane) = tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| xsftp_core::normalize_pane(&tab.pane))
        else {
            return;
        };
        let in_pane = tabs.iter().filter(|tab| xsftp_core::normalize_pane(&tab.pane) == pane).count();
        let other = tabs.iter().any(|tab| xsftp_core::normalize_pane(&tab.pane) != pane);
        if in_pane <= 1 && !other {
            return;
        }
        let was_active = tabs.iter().any(|tab| tab.id == tab_id && tab.active);
        tabs.retain(|tab| tab.id != tab_id);
        views.with_mut(|views| {
            views.remove(tab_id);
        });
        listings.write().forget(tab_id);
        nav.write().remove(tab_id);
        reveal.write().remove(tab_id);
        // Dropping the link ends the shell and its connection.
        terminals.write().remove(tab_id);
        if was_active {
            if let Some(next) = tabs.iter_mut().find(|tab| xsftp_core::normalize_pane(&tab.pane) == pane) {
                next.active = true;
            }
        }
        if !tabs.iter().any(|tab| xsftp_core::normalize_pane(&tab.pane) == pane) {
            let closed = xsftp_core::pane_index(&pane);
            let mut rest: Vec<u32> = tabs.iter().map(|tab| xsftp_core::pane_index(&tab.pane)).collect();
            rest.sort_unstable();
            rest.dedup();
            let neighbor = rest
                .iter()
                .rev()
                .find(|index| **index < closed)
                .copied()
                .or_else(|| rest.first().copied());
            if let Some(index) = neighbor {
                next_focus = Some(index.to_string());
            }
        }
    });
    if let Some(pane) = next_focus {
        shell.focus.set(pane);
    }
    super::state::persist_tabs(shell);
}

/// Splits the selected tab into a new pane on the right (see `layout::split_after`).
pub(super) fn add_pane_after(mut shell: Shell, after: &str) {
    let mut tabs = shell.tabs.peek().clone();
    let selected = tabs
        .iter()
        .filter(|tab| xsftp_core::pane_index(&tab.pane) == xsftp_core::pane_index(after))
        .find(|tab| tab.active)
        .or_else(|| tabs.iter().find(|tab| xsftp_core::pane_index(&tab.pane) == xsftp_core::pane_index(after)))
        .map(|tab| tab.id.clone());
    let mut copy_id = None;
    let Some(new_pane) = split_after(&mut tabs, xsftp_core::pane_index(after), || {
        let id = new_tab_id();
        copy_id = Some(id.clone());
        id
    }) else {
        return;
    };
    // Panes to the right are renumbered, which re-mounts their lists; a copy
    // opens on what the original already shows.
    super::state::keep_listings(shell);
    if let (Some(from), Some(to)) = (selected, copy_id) {
        shell.listings.write().copy(&from, &to);
    }
    shell.pane_collapsed.with_mut(|collapsed| {
        *collapsed = collapsed.iter().map(|pane| if *pane >= new_pane { pane.saturating_add(1) } else { *pane }).collect();
    });
    shell.tabs.set(tabs);
    shell.focus.set(new_pane.to_string());
    super::state::persist_tabs(shell);
}

pub(super) fn new_tab_id() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_nanos().to_string())
        .unwrap_or_else(|_| "tab".into())
}

const FAILURE_TOAST_SECS: u64 = 8;

/// Folders whose listing changed because a task just ended. A failed or
/// cancelled task can leave partial results behind, so those refresh too.
pub(super) fn refresh_tasks(mut shell: Shell) {
    let previous = shell.tasks.peek().clone();
    let tasks = core().tasks();
    if previous != tasks {
        let dirs = finished_transfer_dirs(shell, &previous, &tasks);
        shell.tasks.set(tasks);
        if !dirs.is_empty() { reload_browsers(shell, ReloadScope::Dirs(dirs)); }
    }
}

fn finished_transfer_dirs(shell: Shell, previous: &[xsftp_core::TaskView], tasks: &[xsftp_core::TaskView]) -> Vec<(String, String)> {
    let ended = |status: &str| matches!(status, TASK_COMPLETED | TASK_FAILED | TASK_CANCELLED | xsftp_core::TASK_SKIPPED);
    let mut dirs = Vec::new();
    for task in tasks {
        let was = previous.iter().find(|item| item.id == task.id).map(|item| item.status.as_str());
        if !ended(&task.status) || was.is_some_and(ended) {
            continue;
        }
        if let Some(parent) = session_parent(shell, &task.dest_session_id, &task.dest_path) {
            push_dir(&mut dirs, task.dest_session_id.clone(), parent);
        }
        if task.is_dir && matches!(task.op.as_str(), xsftp_core::OP_COPY | OP_MOVE) {
            push_open_tree_dirs(shell, &mut dirs, &task.dest_session_id, &task.dest_path);
            if task.op == OP_MOVE {
                push_open_tree_dirs(shell, &mut dirs, &task.source_session_id, &task.source_path);
            }
        }
        if task.op == OP_EXTRACT {
            // The destination is itself the folder that gained files.
            push_dir(&mut dirs, task.dest_session_id.clone(), task.dest_path.clone());
        }
        if task.op == OP_MOVE {
            if let Some(parent) = session_parent(shell, &task.source_session_id, &task.source_path) {
                push_dir(&mut dirs, task.source_session_id.clone(), parent);
            }
        }
    }
    dirs
}

fn push_open_tree_dirs(shell: Shell, dirs: &mut Vec<(String, String)>, session_id: &str, root: &str) {
    let Some(protocol) = shell.sessions.peek().iter().find(|session| session.id == session_id)
        .map(|session| session.protocol.clone()) else { return; };
    for tab in shell.tabs.peek().iter().filter(|tab| tab.kind == TAB_BROWSER && tab.session_id.as_deref() == Some(session_id)) {
        if let Some(path) = &tab.path {
            if xsftp_core::paths::is_within(&protocol, root, path) {
                push_dir(dirs, session_id.to_string(), path.clone());
            }
        }
    }
}

fn session_parent(shell: Shell, session_id: &str, path: &str) -> Option<String> {
    let protocol = shell
        .sessions
        .peek()
        .iter()
        .find(|session| session.id == session_id)
        .map(|session| session.protocol.clone())?;
    xsftp_core::paths::parent(&protocol, path)
}

fn push_dir(dirs: &mut Vec<(String, String)>, session_id: String, path: String) {
    if !dirs.iter().any(|(session, dir)| session == &session_id && dir == &path) {
        dirs.push((session_id, path));
    }
}

fn close_window(shell: Shell) {
    let id = shell.window_id.read().clone();
    spawn_core(async move { core().delete_window(&id).await }, |_| {});
    if platform::is_desktop() {
        dioxus::desktop::window().close();
    }
}

#[cfg(test)]
mod tests;
