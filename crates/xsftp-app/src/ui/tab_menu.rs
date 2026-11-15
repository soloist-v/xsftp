//! File and terminal tab actions. Terminal copies always get their own shell.

use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use xsftp_core::{PROTOCOL_SFTP, TAB_BROWSER, TAB_TERMINAL};

use super::browser::keep_menu_inside;
use super::layout::split_kind;
use super::monitor::open_monitor;
use super::shell::{activate_tab, add_pane_after, new_tab_id};
use super::state::{copy_text, keep_listings, persist_tabs, Shell};
use super::terminal::open_terminal;
use crate::i18n::t;

#[derive(Clone, PartialEq)]
pub(super) struct TabMenu {
    pub tab_id: String,
    pub x: f64,
    pub y: f64,
}

pub(super) fn open(mut shell: Shell, tab_id: &str, x: f64, y: f64) {
    let supported = shell
        .tabs
        .peek()
        .iter()
        .any(|tab| tab.id == tab_id && matches!(tab.kind.as_str(), TAB_BROWSER | TAB_TERMINAL));
    if !supported {
        return;
    }
    shell.layout_drag.set(None);
    shell.menu.set(false);
    activate_tab(shell, tab_id);
    shell.tab_menu.set(Some(TabMenu {
        tab_id: tab_id.into(),
        x,
        y,
    }));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    OpenFiles,
    Duplicate,
    Split,
    CopyIp,
    Monitor,
}

#[component]
pub(super) fn TabContextMenu(menu: TabMenu) -> Element {
    let mut shell = use_context::<Shell>();
    let session_id = shell
        .tabs
        .read()
        .iter()
        .find(|tab| tab.id == menu.tab_id)
        .and_then(|tab| tab.session_id.clone());
    let session = shell
        .sessions
        .read()
        .iter()
        .find(|session| Some(&session.id) == session_id.as_ref())
        .cloned();
    let can_copy_ip = session.as_ref().is_some_and(|session| {
        !session.is_local()
            && session
                .host
                .as_deref()
                .is_some_and(|host| !host.trim().is_empty())
    });
    let can_monitor = session
        .as_ref()
        .is_some_and(|session| session.protocol == PROTOCOL_SFTP);
    let anchor_x = menu.x;
    let anchor_y = menu.y;
    let left = use_signal(|| anchor_x);
    let top = use_signal(|| anchor_y);
    let max_height = use_signal(|| 320.0f64);
    rsx! {
        div {
            class: "context-backdrop",
            onpointerdown: |event| event.stop_propagation(),
            onmousedown: move |event| {
                event.stop_propagation();
                if event.trigger_button() == Some(MouseButton::Primary) {
                    shell.tab_menu.set(None);
                }
            },
            oncontextmenu: move |event| {
                event.prevent_default();
                event.stop_propagation();
                shell.tab_menu.set(None);
            },
        }
        div {
            class: "context-menu tab-context-menu",
            role: "menu",
            "aria-label": t("tab.menu"),
            style: "left: {left()}px; top: {top()}px; max-height: {max_height()}px;",
            onmounted: move |event| async move {
                keep_menu_inside(left, top, max_height, anchor_x, anchor_y, event).await;
                let _ = document::eval("document.querySelector('.tab-context-menu button')?.focus({preventScroll: true});");
            },
            onpointerdown: |event| event.stop_propagation(),
            onmousedown: |event| event.stop_propagation(),
            onclick: |event| event.stop_propagation(),
            oncontextmenu: |event| { event.prevent_default(); event.stop_propagation(); },
            onkeydown: move |event| {
                if event.key() == Key::Escape {
                    event.prevent_default();
                    event.stop_propagation();
                    shell.tab_menu.set(None);
                    let _ = document::eval(
                        "requestAnimationFrame(() => (document.querySelector('.pane.focused .terminal-tab .term-input') || document.querySelector('.pane.focused .tab.active'))?.focus({preventScroll: true}));",
                    );
                }
            },
            for action in [Action::OpenFiles, Action::Duplicate, Action::Split, Action::CopyIp, Action::Monitor] {
                if action == Action::CopyIp {
                    div { class: "context-sep", role: "separator" }
                }
                button {
                    role: "menuitem",
                    disabled: match action {
                        Action::CopyIp => !can_copy_ip,
                        Action::Monitor => !can_monitor,
                        _ => false,
                    },
                    "data-tab-action": match action {
                        Action::OpenFiles => "open-files",
                        Action::Duplicate => "duplicate",
                        Action::Split => "split",
                        Action::CopyIp => "copy-ip",
                        Action::Monitor => "monitor",
                    },
                    onclick: {
                        let tab_id = menu.tab_id.clone();
                        move |_| {
                            shell.tab_menu.set(None);
                            apply(shell, &tab_id, action);
                        }
                    },
                    {t(match action {
                        Action::OpenFiles => "tab.open_files",
                        Action::Duplicate => "tab.duplicate",
                        Action::Split => "tab.split",
                        Action::CopyIp => "tab.copy_ip",
                        Action::Monitor => "monitor.title",
                    })}
                }
            }
        }
    }
}

fn apply(mut shell: Shell, tab_id: &str, action: Action) {
    // Look up the target again: its path or pane may have changed since opening
    // the menu. A removed tab must not produce an orphaned copy.
    let source = shell
        .tabs
        .peek()
        .iter()
        .enumerate()
        .find(|(_, tab)| {
            tab.id == tab_id && matches!(tab.kind.as_str(), TAB_BROWSER | TAB_TERMINAL)
        })
        .map(|(index, tab)| (index, tab.clone()));
    let Some((index, source)) = source else {
        return;
    };
    let Some(session_id) = source.session_id.as_deref() else {
        return;
    };
    if action == Action::CopyIp {
        let host = shell
            .sessions
            .peek()
            .iter()
            .find(|session| session.id == session_id && !session.is_local())
            .and_then(|session| session.host.as_deref())
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map(str::to_owned);
        if let Some(host) = host {
            copy_text(shell, host);
        }
        return;
    }
    if action == Action::Monitor {
        open_monitor(shell, session_id);
        return;
    }
    if action == Action::Split {
        activate_tab(shell, tab_id);
        if split_kind(&shell.tabs.peek(), xsftp_core::pane_index(&source.pane)).is_none() {
            // A lone terminal needs an independent shell to leave its pane
            // usable. Then the normal split operation moves the new shell.
            let count = shell.tabs.peek().len();
            open_terminal(
                shell,
                Some(tab_id),
                session_id,
                source.path.as_deref().unwrap_or("~"),
                None,
            );
            if shell.tabs.peek().len() == count {
                return;
            }
        }
        add_pane_after(shell, &source.pane);
        return;
    }
    if action == Action::Duplicate && source.kind == TAB_TERMINAL {
        // Never share a TerminalLink or replay the original startup command.
        open_terminal(
            shell,
            Some(tab_id),
            session_id,
            source.path.as_deref().unwrap_or("~"),
            None,
        );
        return;
    }

    let mut copy = source.clone();
    copy.id = new_tab_id();
    copy.kind = TAB_BROWSER.into();
    copy.active = true;
    if action == Action::Duplicate {
        let view = shell.views.peek().get(tab_id).copied();
        let history = shell.nav.peek().get(tab_id).cloned();
        if let Some(view) = view {
            shell.views.write().insert(copy.id.clone(), view);
        }
        if let Some(history) = history {
            shell.nav.write().insert(copy.id.clone(), history);
        }
        keep_listings(shell);
        shell.listings.write().copy(tab_id, &copy.id);
    }
    shell.focus.set(copy.pane.clone());
    shell
        .pane_collapsed
        .write()
        .remove(&xsftp_core::pane_index(&copy.pane));
    shell.tabs.with_mut(|tabs| {
        for tab in tabs.iter_mut().filter(|tab| tab.pane == copy.pane) {
            tab.active = false;
        }
        tabs.insert(index + 1, copy);
    });
    persist_tabs(shell);
}
