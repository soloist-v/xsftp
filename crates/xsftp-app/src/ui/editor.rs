use dioxus::html::input_data::MouseButton;
use dioxus::prelude::*;
use xsftp_core::text::{syntax_for_name, SyntaxKind};
use xsftp_core::{TASK_CANCELLED, TASK_COMPLETED, TASK_FAILED, TASK_SKIPPED};

use super::state::{copy_text, reload_browsers, set_alive, show_error, spawn_core, EditorDoc, ReloadScope, Shell};
use crate::i18n::t;
use crate::platform::clipboard;
use crate::runtime::core;

const HIGHLIGHT_BYTE_CAP: usize = 300_000;
const MIN_WINDOW_W: f64 = 480.0;
const MIN_WINDOW_H: f64 = 280.0;
const MOVE_KEEP_VISIBLE: f64 = 80.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    Move,
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

impl Edge {
    fn cursor(self) -> &'static str {
        match self {
            Self::Move => "move",
            Self::N | Self::S => "ns-resize",
            Self::E | Self::W => "ew-resize",
            Self::NE | Self::SW => "nesw-resize",
            Self::NW | Self::SE => "nwse-resize",
        }
    }

    fn class(self) -> &'static str {
        match self {
            Self::Move => "",
            Self::N => "editor-grip grip-n",
            Self::S => "editor-grip grip-s",
            Self::E => "editor-grip grip-e",
            Self::W => "editor-grip grip-w",
            Self::NE => "editor-grip grip-ne",
            Self::NW => "editor-grip grip-nw",
            Self::SE => "editor-grip grip-se",
            Self::SW => "editor-grip grip-sw",
        }
    }

    fn touches_west(self) -> bool {
        matches!(self, Self::W | Self::NW | Self::SW)
    }

    fn touches_east(self) -> bool {
        matches!(self, Self::E | Self::NE | Self::SE)
    }

    fn touches_north(self) -> bool {
        matches!(self, Self::N | Self::NE | Self::NW)
    }

    fn touches_south(self) -> bool {
        matches!(self, Self::S | Self::SE | Self::SW)
    }
}

const GRIPS: [Edge; 8] = [
    Edge::N,
    Edge::S,
    Edge::E,
    Edge::W,
    Edge::NE,
    Edge::NW,
    Edge::SE,
    Edge::SW,
];

/// The window rectangle and the viewport size captured when a gesture starts.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Origin {
    rect: Rect,
    view_w: f64,
    view_h: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Gesture {
    edge: Edge,
    x0: f64,
    y0: f64,
    origin: Option<Origin>,
}

fn bounded(value: f64, low: f64, high: f64) -> f64 {
    value.max(low).min(high.max(low))
}

fn apply_gesture(gesture: &Gesture, x: f64, y: f64) -> Option<Rect> {
    let origin = gesture.origin?;
    let start = origin.rect;
    let dx = x - gesture.x0;
    let dy = y - gesture.y0;
    let edge = gesture.edge;
    if edge == Edge::Move {
        return Some(Rect {
            x: bounded(
                start.x + dx,
                MOVE_KEEP_VISIBLE - start.w,
                origin.view_w - MOVE_KEEP_VISIBLE,
            ),
            y: bounded(start.y + dy, 0.0, origin.view_h - MOVE_KEEP_VISIBLE / 2.0),
            w: start.w,
            h: start.h,
        });
    }
    let mut next = start;
    if edge.touches_east() {
        next.w = bounded(start.w + dx, MIN_WINDOW_W, origin.view_w - start.x);
    }
    if edge.touches_west() {
        let right = start.x + start.w;
        next.x = bounded(start.x + dx, 0.0, right - MIN_WINDOW_W);
        next.w = right - next.x;
    }
    if edge.touches_south() {
        next.h = bounded(start.h + dy, MIN_WINDOW_H, origin.view_h - start.y);
    }
    if edge.touches_north() {
        let bottom = start.y + start.h;
        next.y = bounded(start.y + dy, 0.0, bottom - MIN_WINDOW_H);
        next.h = bottom - next.y;
    }
    Some(next)
}

fn window_style(full: bool, rect: Option<Rect>) -> String {
    // Dioxus merges inline styles. Maximizing must overwrite the position and
    // size left by a move/resize, rather than relying on the CSS class alone.
    if full {
        "position: absolute; left: 0px; top: 0px; width: 100%; height: 100%;".into()
    } else if let Some(r) = rect {
        format!("position: absolute; left: {}px; top: {}px; width: {}px; height: {}px;", r.x, r.y, r.w, r.h)
    } else {
        "position: relative; left: auto; top: auto; width: min(1040px, 92vw); height: min(720px, 86vh);".into()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action { Undo, Redo, Cut, Copy, Paste, SelectAll, Find }

impl Action {
    fn command(self) -> &'static str {
        match self {
            Self::Undo => "undo", Self::Redo => "redo", Self::Cut => "cut", Self::Copy => "copy",
            Self::Paste => "paste", Self::SelectAll => "select-all", Self::Find => "find",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Undo => t("editor.undo"), Self::Redo => t("editor.redo"), Self::Cut => t("editor.cut"),
            Self::Copy => t("editor.copy"), Self::Paste => t("editor.paste"), Self::SelectAll => t("editor.select_all"),
            Self::Find => t("editor.find"),
        }
    }
    fn shortcut(self) -> String {
        let prefix = if cfg!(target_os = "macos") { "⌘" } else { "Ctrl+" };
        format!("{prefix}{}", match self { Self::Undo => "Z", Self::Redo => "Shift+Z", Self::Cut => "X", Self::Copy => "C", Self::Paste => "V", Self::SelectAll => "A", Self::Find => "F" })
    }
}

fn text_action(mut shell: Shell, action: Action) {
    spawn(async move {
        let mut code = dioxus::document::eval(include_str!("editor_action.js"));
        if code.send(action.command()).is_err() { return; }
        match action {
            Action::Copy | Action::Cut => {
                let Ok(text) = code.recv::<String>().await else { return; };
                if text.is_empty() { let _ = code.send(false); return; }
                core().set_clipboard(xsftp_core::ClipOp::Copy, Vec::new());
                shell.clip_count.set(0);
                let result = clipboard::receive(clipboard::write_text(text)).await;
                let _ = code.send(result.is_ok());
                if let Err(error) = result { show_error(shell, error); }
            }
            Action::Paste => {
                match clipboard::receive(clipboard::read_text()).await {
                    Ok(text) => { let _ = code.send(Some(text)); }
                    Err(error) => { let _ = code.send(None::<String>); show_error(shell, error); }
                }
            }
            _ => {}
        }
        let _ = code.join::<bool>().await;
    });
}

fn find_text(query: String, sensitive: bool, step: i32, mut result: Signal<(usize, usize)>) {
    spawn(async move {
        let mut code = dioxus::document::eval(include_str!("editor_find.js"));
        if code.send((query, sensitive, step)).is_ok() {
            if let Ok(found) = code.recv::<(usize, usize)>().await { result.set(found); }
        }
    });
}

fn focus_find() {
    let _ = dioxus::document::eval(r#"
        requestAnimationFrame(() => {
            const input = document.getElementById('xsftp-editor-find');
            input?.focus(); input?.select();
        });
    "#);
}

fn begin_gesture(
    mut gesture: Signal<Option<Gesture>>,
    edge: Edge,
    event: Event<PointerData>,
) {
    if event.trigger_button() != Some(MouseButton::Primary) {
        return;
    }
    event.stop_propagation();
    event.prevent_default();
    let point = event.client_coordinates();
    gesture.set(Some(Gesture { edge, x0: point.x, y0: point.y, origin: None }));
    spawn(async move {
        let mut code = dioxus::document::eval(
            r#"
            const el = document.querySelector('.editor-window');
            if (el) {
                const r = el.getBoundingClientRect();
                dioxus.send([r.left, r.top, r.width, r.height, window.innerWidth, window.innerHeight]);
            } else {
                dioxus.send([]);
            }
            "#,
        );
        let measured: Vec<f64> = code.recv().await.unwrap_or_default();
        let Ok(mut guard) = gesture.try_write() else {
            return;
        };
        if measured.len() != 6 {
            *guard = None;
            return;
        }
        if let Some(current) = guard.as_mut() {
            current.origin = Some(Origin {
                rect: Rect { x: measured[0], y: measured[1], w: measured[2], h: measured[3] },
                view_w: measured[4],
                view_h: measured[5],
            });
        }
    });
}

#[component]
pub fn EditorOverlay() -> Element {
    let shell = use_context::<Shell>();
    let Some(doc) = shell.editor.read().clone() else {
        return rsx! {};
    };
    let key = format!("{}:{}", doc.session_id, doc.path);
    rsx! {
        EditorModal { key: "{key}", doc }
    }
}

#[allow(non_snake_case)]
#[component]
fn EditorModal(doc: EditorDoc) -> Element {
    let mut shell = use_context::<Shell>();
    let mut content = use_signal(|| doc.text.clone());
    let mut saved = use_signal(|| doc.text.clone());
    let mut saving = use_signal(|| false);
    let mut pending_task: Signal<Option<String>> = use_signal(|| None);
    let mut rect = use_signal(|| None::<Rect>);
    let mut maximized = use_signal(|| false);
    let mut gesture = use_signal(|| None::<Gesture>);
    let mut menu = use_signal(|| None::<(f64, f64)>);
    let mut menu_info = use_signal(|| (false, false, false));
    let mut find_open = use_signal(|| false);
    let mut query = use_signal(String::new);
    let mut sensitive = use_signal(|| false);
    let found = use_signal(|| (0usize, 0usize));
    let syntax = syntax_for_name(&doc.name);
    let dirty = *content.read() != *saved.read();

    use_effect(move || {
        if !saving() {
            // Disabling the save button can leave focus on the document body.
            let _ = dioxus::document::eval(r#"
                requestAnimationFrame(() => {
                    const input = document.getElementById('xsftp-editor-input');
                    if (input && !document.activeElement?.closest('.editor-overlay')) {
                        input.focus({preventScroll: true});
                    }
                });
            "#);
        }
    });

    use_effect(move || {
        if find_open() {
            let _ = content.read();
            find_text(query(), sensitive(), 0, found);
        }
    });

    let session_for_task = doc.session_id.clone();
    let dir_for_task = doc.listing_dir.clone();
    use_effect(move || {
        let tasks = shell.tasks.read();
        let Some(task_id) = pending_task.read().clone() else {
            return;
        };
        let Some(task) = tasks.iter().find(|task| task.id == task_id) else {
            return;
        };
        match task.status.as_str() {
            TASK_COMPLETED => {
                pending_task.set(None);
                saving.set(false);
                let current = content.peek().clone();
                saved.set(current);
                show_error(shell, t("editor.saved"));
                reload_browsers(
                    shell,
                    ReloadScope::Dirs(vec![(session_for_task.clone(), dir_for_task.clone())]),
                );
            }
            TASK_FAILED => {
                let message = task
                    .error
                    .clone()
                    .unwrap_or_else(|| t("editor.save_failed").into());
                pending_task.set(None);
                saving.set(false);
                show_error(shell, format!("{}: {message}", t("editor.save_failed")));
            }
            TASK_CANCELLED | TASK_SKIPPED => {
                pending_task.set(None);
                saving.set(false);
                show_error(shell, t("editor.save_cancelled"));
            }
            _ => {}
        }
    });

    let current_text = content.read().clone();
    let line_count = current_text.split('\n').count().max(1);
    let numbers = (1..=line_count)
        .map(|index| index.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let highlighted = highlight_html(&current_text, syntax);
    let busy = saving();
    let save_session = doc.session_id.clone();
    let save_path = doc.path.clone();
    let save_dir = doc.listing_dir.clone();
    let full = maximized();
    let window_class = if full { "editor-window maximized" } else { "editor-window" };
    let window_style = window_style(full, rect());
    let active_cursor = gesture().map(|current| current.edge.cursor());

    rsx! {
        div {
            class: "overlay editor-overlay",
            onmousedown: |event| event.stop_propagation(),
            onkeydown: move |event| {
                if (event.modifiers().ctrl() || event.modifiers().meta()) && event.key().to_string().eq_ignore_ascii_case("f") {
                    event.prevent_default(); event.stop_propagation();
                    menu.set(None); find_open.set(true); focus_find();
                } else if event.key() == Key::F3 && find_open() {
                    event.prevent_default(); event.stop_propagation();
                    find_text(query(), sensitive(), if event.modifiers().shift() { -1 } else { 1 }, found);
                } else if event.key() == Key::Escape {
                    event.prevent_default(); event.stop_propagation();
                    if menu().is_some() { menu.set(None); }
                    else if find_open() {
                        find_open.set(false);
                        find_text(String::new(), false, 0, found);
                        let _ = dioxus::document::eval("document.getElementById('xsftp-editor-input')?.focus({preventScroll:true});");
                    }
                }
            },
            div { class: "{window_class}", style: "{window_style}",
                header {
                    class: "editor-head",
                    onpointerdown: move |event| {
                        if !maximized() {
                            begin_gesture(gesture, Edge::Move, event);
                        }
                    },
                    ondoubleclick: move |_| maximized.set(!maximized()),
                    div { class: "editor-meta",
                        span { class: "editor-title",
                            "{doc.name}"
                            if dirty { " *" }
                        }
                        span { class: "editor-badge", "{syntax.label()}" }
                        span { class: "editor-path muted", title: "{doc.path}", "{doc.path}" }
                        button {
                            class: "editor-copy-path", title: t("browser.copy_path"), "aria-label": t("browser.copy_path"),
                            onpointerdown: |event| event.stop_propagation(),
                            ondoubleclick: |event| event.stop_propagation(),
                            onclick: {
                                let path = doc.path.clone();
                                move |_| copy_text(shell, path.clone())
                            },
                            svg { width: "16", height: "16", view_box: "0 0 20 20", fill: "none", stroke: "currentColor", stroke_width: "1.5", "aria-hidden": "true",
                                rect { x: "7", y: "7", width: "10", height: "10", rx: "2" }
                                path { d: "M13 7V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v6a2 2 0 0 0 2 2h2" }
                            }
                        }
                    }
                    div {
                        class: "actions",
                        onpointerdown: |event| event.stop_propagation(),
                        ondoubleclick: |event| event.stop_propagation(),
                        if busy {
                            span { class: "editor-saving", {t("editor.saving")} }
                        }
                        button {
                            title: if full { t("editor.restore") } else { t("editor.fullscreen") },
                            onclick: move |_| maximized.set(!maximized()),
                            if full { {t("editor.restore")} } else { {t("editor.fullscreen")} }
                        }
                        button {
                            class: "primary",
                            disabled: busy,
                            onclick: move |_| {
                                if saving() {
                                    return;
                                }
                                saving.set(true);
                                let session_id = save_session.clone();
                                let reload_session = save_session.clone();
                                let path = save_path.clone();
                                let listing_dir = save_dir.clone();
                                let body = content.read().clone();
                                spawn_core(
                                    async move { core().save_text(&session_id, &path, &body).await },
                                    move |result| match result {
                                        Ok(Some(task_id)) => {
                                            set_alive(pending_task, Some(task_id));
                                        }
                                        Ok(None) => {
                                            set_alive(saving, false);
                                            if let Ok(current) = content.try_read() {
                                                set_alive(saved, current.clone());
                                            }
                                            show_error(shell, t("editor.saved"));
                                            reload_browsers(
                                                shell,
                                                ReloadScope::Dirs(vec![(
                                                    reload_session.clone(),
                                                    listing_dir.clone(),
                                                )]),
                                            );
                                        }
                                        Err(err) => {
                                            set_alive(saving, false);
                                            show_error(
                                                shell,
                                                format!("{}: {err}", t("editor.save_failed")),
                                            );
                                        }
                                    },
                                );
                            },
                            {t("editor.save")}
                        }
                        button {
                            disabled: busy,
                            onclick: move |_| {
                                if !saving() {
                                    shell.editor.set(None);
                                }
                            },
                            {t("editor.close")}
                        }
                    }
                }
                if find_open() {
                    div { class: "editor-find", role: "search",
                        input {
                            id: "xsftp-editor-find", r#type: "text", value: "{query}", placeholder: t("editor.find_placeholder"), "aria-label": t("editor.find"),
                            onmounted: move |_| focus_find(),
                            oninput: move |event| query.set(event.value()),
                            onkeydown: move |event| {
                                if event.key() == Key::Enter {
                                    event.prevent_default(); event.stop_propagation();
                                    find_text(query(), sensitive(), if event.modifiers().shift() { -1 } else { 1 }, found);
                                }
                            },
                        }
                        span { class: "editor-find-count", "aria-live": "polite",
                            if query().is_empty() { "" }
                            else if found().1 == 0 { {t("editor.find_none")} }
                            else { "{found().0} / {found().1}" }
                        }
                        button { class: if sensitive() { "current" } else { "" }, title: t("editor.find_case"), "aria-label": t("editor.find_case"), "aria-pressed": sensitive(), onclick: move |_| sensitive.set(!sensitive()), "Aa" }
                        button { title: t("editor.find_previous"), "aria-label": t("editor.find_previous"), disabled: query().is_empty(), onclick: move |_| find_text(query(), sensitive(), -1, found), "↑" }
                        button { title: t("editor.find_next"), "aria-label": t("editor.find_next"), disabled: query().is_empty(), onclick: move |_| find_text(query(), sensitive(), 1, found), "↓" }
                        button { title: t("editor.find_close"), "aria-label": t("editor.find_close"), onclick: move |_| {
                            find_open.set(false);
                            find_text(String::new(), false, 0, found);
                            let _ = dioxus::document::eval("document.getElementById('xsftp-editor-input')?.focus({preventScroll:true});");
                        }, "×" }
                    }
                }
                div { class: "editor-stage",
                    pre { id: "xsftp-editor-gutter", class: "editor-gutter", "{numbers}" }
                    div { class: "editor-canvas",
                        pre {
                            id: "xsftp-editor-pre",
                            class: "editor-highlight",
                            dangerous_inner_html: "{highlighted}\n",
                        }
                        textarea {
                            id: "xsftp-editor-input",
                            class: "editor-input",
                            // Let the browser own the editable value and undo history.
                            initial_value: "{doc.text}",
                            readonly: busy,
                            spellcheck: "false",
                            onpointerdown: |_| { let _ = dioxus::document::eval("delete document.getElementById('xsftp-editor-input')?.xsftpFind;"); },
                            oninput: move |event| content.set(event.value()),
                            oncontextmenu: move |event| {
                                event.prevent_default(); event.stop_propagation();
                                let point = event.client_coordinates();
                                let anchor = (point.x, point.y);
                                menu_info.set((false, false, false));
                                menu.set(Some(anchor));
                                spawn(async move {
                                    let mut code = dioxus::document::eval(r#"
                                        const input = document.getElementById('xsftp-editor-input');
                                        if (input) input.xsftpContextSelection = {
                                            value: input.value, start: input.selectionStart,
                                            end: input.selectionEnd, direction: input.selectionDirection
                                        };
                                        dioxus.send([!!input && input.selectionStart !== input.selectionEnd,
                                            document.queryCommandEnabled('undo'), document.queryCommandEnabled('redo')]);
                                    "#);
                                    if let Ok(info) = code.recv::<(bool, bool, bool)>().await {
                                        if *menu.peek() == Some(anchor) { menu_info.set(info); }
                                    }
                                });
                            },
                            onscroll: move |_| {
                                let _ = dioxus::document::eval(
                                    r#"
                                    const input = document.getElementById("xsftp-editor-input");
                                    const pre = document.getElementById("xsftp-editor-pre");
                                    const gutter = document.getElementById("xsftp-editor-gutter");
                                    if (input && pre) {
                                        pre.scrollTop = input.scrollTop;
                                        pre.scrollLeft = input.scrollLeft;
                                    }
                                    if (input && gutter) {
                                        gutter.scrollTop = input.scrollTop;
                                    }
                                    "#,
                                );
                            },
                        }
                    }
                    if busy {
                        div { class: "editor-wait",
                            div { class: "editor-wait-card", {t("editor.saving")} }
                        }
                    }
                }
                if !full {
                    for edge in GRIPS {
                        div {
                            key: "{edge.class()}",
                            class: "{edge.class()}",
                            onpointerdown: move |event| begin_gesture(gesture, edge, event),
                        }
                    }
                }
            }
            if let Some((x, y)) = menu() {
                div { class: "context-backdrop editor-menu-backdrop",
                    onmousedown: move |event| { event.prevent_default(); event.stop_propagation(); menu.set(None); },
                    oncontextmenu: move |event| { event.prevent_default(); event.stop_propagation(); menu.set(None); },
                }
                div {
                    class: "context-menu editor-context-menu", role: "menu", style: "left: {x}px; top: {y}px;",
                    onmousedown: |event| { event.prevent_default(); event.stop_propagation(); },
                    oncontextmenu: |event| { event.prevent_default(); event.stop_propagation(); },
                    onmounted: move |_| { let _ = dioxus::document::eval(r#"
                        const menu = document.querySelector('.editor-context-menu');
                        if (menu) {
                            const rect = menu.getBoundingClientRect();
                            menu.style.left = Math.max(8, Math.min(rect.left, innerWidth - rect.width - 8)) + 'px';
                            menu.style.top = Math.max(8, Math.min(rect.top, innerHeight - rect.height - 8)) + 'px';
                        }
                    "#); },
                    for action in [Action::Undo, Action::Redo, Action::Cut, Action::Copy, Action::Paste, Action::SelectAll, Action::Find] {
                        if matches!(action, Action::Cut | Action::SelectAll) { div { class: "context-sep", role: "separator" } }
                        button {
                            role: "menuitem", "data-editor-command": action.command(),
                            disabled: match action {
                                Action::Undo => busy || !menu_info().1,
                                Action::Redo => busy || !menu_info().2,
                                Action::Cut => busy || !menu_info().0,
                                Action::Copy => !menu_info().0,
                                Action::Paste => busy,
                                _ => false,
                            },
                            onclick: move |event| {
                                event.stop_propagation(); menu.set(None);
                                if action == Action::Find { find_open.set(true); focus_find(); }
                                else { text_action(shell, action); }
                            },
                            span { {action.label()} }
                            kbd { {action.shortcut()} }
                        }
                    }
                }
            }
            if let Some(cursor) = active_cursor {
                div {
                    class: "editor-capture",
                    style: "cursor: {cursor};",
                    onpointermove: move |event| {
                        let Some(current) = gesture.peek().clone() else {
                            return;
                        };
                        let point = event.client_coordinates();
                        if let Some(next) = apply_gesture(&current, point.x, point.y) {
                            if *rect.peek() != Some(next) {
                                rect.set(Some(next));
                            }
                        }
                    },
                    onpointerup: move |_| gesture.set(None),
                    onpointerleave: move |_| gesture.set(None),
                }
            }
        }
    }
}

pub fn highlight_html(text: &str, syntax: SyntaxKind) -> String {
    if syntax == SyntaxKind::Plain || text.len() > HIGHLIGHT_BYTE_CAP {
        return escape_html(text);
    }
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        highlight_line(&mut out, line, syntax);
    }
    out
}

fn highlight_line(out: &mut String, line: &str, syntax: SyntaxKind) {
    let trimmed = line.trim_start();
    match syntax {
        SyntaxKind::Diff => {
            if line.starts_with('+') {
                span(out, "hl-str", line);
            } else if line.starts_with('-') {
                span(out, "hl-kw", line);
            } else if line.starts_with("@@") {
                span(out, "hl-ty", line);
            } else {
                push_escaped(out, line);
            }
        }
        SyntaxKind::Markdown => {
            if trimmed.starts_with('#') {
                span(out, "hl-kw", line);
            } else if trimmed.starts_with("```") {
                span(out, "hl-ty", line);
            } else if trimmed.starts_with('>') {
                span(out, "hl-com", line);
            } else {
                highlight_code_line(out, line, syntax);
            }
        }
        SyntaxKind::Yaml | SyntaxKind::Toml | SyntaxKind::Ini => {
            if trimmed.starts_with('#') || trimmed.starts_with(';') {
                span(out, "hl-com", line);
                return;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                span(out, "hl-ty", line);
                return;
            }
            highlight_config_line(out, line, syntax);
        }
        SyntaxKind::Markup => highlight_markup_line(out, line),
        _ => highlight_code_line(out, line, syntax),
    }
}

fn highlight_config_line(out: &mut String, line: &str, syntax: SyntaxKind) {
    let sep = line
        .find('=')
        .or_else(|| (syntax == SyntaxKind::Yaml).then(|| line.find(':')).flatten());
    let Some(pos) = sep else {
        highlight_code_line(out, line, syntax);
        return;
    };
    let (key, rest) = line.split_at(pos);
    if !key.contains('"') && !key.contains('\'') {
        span(out, "hl-key", key);
        push_escaped(out, &rest[..1]);
        highlight_code_line(out, &rest[1..], syntax);
    } else {
        highlight_code_line(out, line, syntax);
    }
}

fn highlight_markup_line(out: &mut String, line: &str) {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if line[index..].starts_with("<!--") {
            let end = line[index + 4..]
                .find("-->")
                .map(|off| index + 7 + off)
                .unwrap_or(bytes.len());
            span(out, "hl-com", &line[index..end]);
            index = end;
        } else if bytes[index] == b'<' {
            let end = line[index..]
                .find('>')
                .map(|off| index + off + 1)
                .unwrap_or(bytes.len());
            span(out, "hl-kw", &line[index..end]);
            index = end;
        } else {
            let next = line[index..]
                .find('<')
                .map(|off| index + off)
                .unwrap_or(bytes.len());
            push_escaped(out, &line[index..next]);
            index = next;
        }
    }
}

fn highlight_code_line(out: &mut String, line: &str, syntax: SyntaxKind) {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let rest = &line[index..];
        if is_line_comment(rest, syntax) {
            span(out, "hl-com", rest);
            break;
        }
        let ch = bytes[index];
        if ch == b'"' || ch == b'\'' || (ch == b'`' && syntax != SyntaxKind::Rust) {
            let end = scan_string(bytes, index, ch);
            let token = &line[index..end];
            if syntax == SyntaxKind::Json && line[end..].trim_start().starts_with(':') {
                span(out, "hl-key", token);
            } else {
                span(out, "hl-str", token);
            }
            index = end;
            continue;
        }
        if ch.is_ascii_digit() {
            let end = scan_number(bytes, index);
            span(out, "hl-num", &line[index..end]);
            index = end;
            continue;
        }
        if is_ident_start(ch) {
            let end = scan_ident(bytes, index);
            let word = &line[index..end];
            if is_keyword(word, syntax) {
                span(out, "hl-kw", word);
            } else if is_literal(word) {
                span(out, "hl-num", word);
            } else if is_type_word(word, syntax) {
                span(out, "hl-ty", word);
            } else {
                push_escaped(out, word);
            }
            index = end;
            continue;
        }
        let step = line[index..].chars().next().map(char::len_utf8).unwrap_or(1);
        push_escaped(out, &line[index..index + step]);
        index += step;
    }
}

fn is_line_comment(rest: &str, syntax: SyntaxKind) -> bool {
    match syntax {
        SyntaxKind::Rust | SyntaxKind::Clike | SyntaxKind::Json | SyntaxKind::Css => {
            rest.starts_with("//") || rest.starts_with("/*")
        }
        SyntaxKind::Python | SyntaxKind::Shell | SyntaxKind::Yaml | SyntaxKind::Toml => {
            rest.starts_with('#')
        }
        SyntaxKind::Ini => rest.starts_with('#') || rest.starts_with(';'),
        SyntaxKind::Sql => rest.starts_with("--") || rest.starts_with("/*"),
        _ => false,
    }
}

fn scan_string(bytes: &[u8], start: usize, quote: u8) -> usize {
    let mut index = start + 1;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index = (index + 2).min(bytes.len());
            continue;
        }
        if bytes[index] == quote {
            return index + 1;
        }
        index += 1;
    }
    bytes.len()
}

fn scan_number(bytes: &[u8], start: usize) -> usize {
    let mut index = start + 1;
    while index < bytes.len() {
        let ch = bytes[index];
        if ch.is_ascii_alphanumeric() || ch == b'.' || ch == b'_' {
            index += 1;
        } else {
            break;
        }
    }
    index
}

fn is_ident_start(ch: u8) -> bool {
    ch.is_ascii_alphabetic() || ch == b'_' || ch == b'$' || ch == b'@'
}

fn scan_ident(bytes: &[u8], start: usize) -> usize {
    let mut index = start + 1;
    while index < bytes.len() {
        let ch = bytes[index];
        if ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'-' || ch == b'!' {
            index += 1;
        } else {
            break;
        }
    }
    index
}

fn is_literal(word: &str) -> bool {
    matches!(
        word,
        "true" | "false" | "null" | "nil" | "None" | "Some" | "Ok" | "Err" | "True" | "False"
            | "NULL" | "undefined" | "NaN"
    )
}

fn is_type_word(word: &str, syntax: SyntaxKind) -> bool {
    if matches!(syntax, SyntaxKind::Rust | SyntaxKind::Clike | SyntaxKind::Python)
        && word.chars().next().is_some_and(|ch| ch.is_ascii_uppercase())
    {
        return true;
    }
    matches!(
        word,
        "u8" | "u16" | "u32" | "u64" | "u128" | "usize" | "i8" | "i16" | "i32" | "i64" | "i128"
            | "isize" | "f32" | "f64" | "bool" | "char" | "str" | "void" | "int" | "long"
            | "short" | "float" | "double" | "byte" | "string" | "any" | "never" | "unknown"
    )
}

fn is_keyword(word: &str, syntax: SyntaxKind) -> bool {
    match syntax {
        SyntaxKind::Rust => matches!(
            word,
            "as" | "async" | "await" | "break" | "const" | "continue" | "crate" | "dyn" | "else"
                | "enum" | "extern" | "fn" | "for" | "if" | "impl" | "in" | "let" | "loop"
                | "match" | "mod" | "move" | "mut" | "pub" | "ref" | "return" | "self" | "Self"
                | "static" | "struct" | "super" | "trait" | "type" | "unsafe" | "use" | "where"
                | "while"
        ),
        SyntaxKind::Clike => matches!(
            word,
            "async" | "await" | "break" | "case" | "catch" | "class" | "const" | "continue"
                | "default" | "defer" | "delete" | "do" | "else" | "enum" | "export" | "extends"
                | "finally" | "for" | "from" | "func" | "function" | "go" | "goto" | "if"
                | "implements" | "import" | "in" | "interface" | "let" | "namespace" | "new"
                | "of" | "package" | "private" | "protected" | "public" | "readonly" | "return"
                | "select" | "static" | "struct" | "switch" | "this" | "throw" | "try" | "type"
                | "typeof" | "using" | "var" | "virtual" | "while" | "yield"
        ),
        SyntaxKind::Python => matches!(
            word,
            "and" | "as" | "assert" | "async" | "await" | "break" | "class" | "continue" | "def"
                | "del" | "elif" | "else" | "except" | "end" | "finally" | "for" | "from"
                | "function" | "global" | "if" | "import" | "in" | "is" | "lambda" | "local"
                | "match" | "nonlocal" | "not" | "or" | "pass" | "raise" | "return" | "then"
                | "try" | "while" | "with" | "yield"
        ),
        SyntaxKind::Shell => matches!(
            word,
            "case" | "do" | "done" | "elif" | "else" | "esac" | "export" | "fi" | "for"
                | "function" | "if" | "in" | "local" | "readonly" | "return" | "select" | "set"
                | " shift" | "source" | "then" | "unset" | "until" | "while" | "FROM" | "RUN"
                | "CMD" | "ENTRYPOINT" | "COPY" | "ADD" | "ENV" | "ARG" | "WORKDIR" | "EXPOSE"
                | "VOLUME" | "USER" | "LABEL"
        ),
        SyntaxKind::Sql => {
            let upper = word.to_ascii_uppercase();
            matches!(
                upper.as_str(),
                "SELECT" | "FROM" | "WHERE" | "INSERT" | "INTO" | "VALUES" | "UPDATE" | "SET"
                    | "DELETE" | "CREATE" | "ALTER" | "DROP" | "TABLE" | "INDEX" | "VIEW"
                    | "PRIMARY" | "KEY" | "FOREIGN" | "REFERENCES" | "JOIN" | "LEFT" | "RIGHT"
                    | "INNER" | "OUTER" | "ON" | "AS" | "AND" | "OR" | "NOT" | "IN" | "IS"
                    | "GROUP" | "BY" | "ORDER" | "ASC" | "DESC" | "LIMIT" | "OFFSET" | "HAVING"
                    | "DISTINCT" | "UNION" | "ALL" | "BEGIN" | "COMMIT" | "ROLLBACK" | "DEFAULT"
            )
        }
        SyntaxKind::Css => matches!(
            word,
            "display" | "position" | "flex" | "grid" | "color" | "background" | "border"
                | "padding" | "margin" | "width" | "height" | "font-size" | "font-weight"
                | "align-items" | "justify-content" | "overflow" | "z-index" | "!important"
        ),
        _ => false,
    }
}

fn span(out: &mut String, class: &str, text: &str) {
    out.push_str("<span class=\"");
    out.push_str(class);
    out.push_str("\">");
    push_escaped(out, text);
    out.push_str("</span>");
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    push_escaped(&mut out, text);
    out
}

fn push_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;

    fn gesture(edge: Edge) -> Gesture {
        Gesture {
            edge,
            x0: 500.0,
            y0: 400.0,
            origin: Some(Origin {
                rect: Rect { x: 100.0, y: 100.0, w: 800.0, h: 600.0 },
                view_w: 1280.0,
                view_h: 800.0,
            }),
        }
    }

    #[test]
    fn waits_for_measurement() {
        let mut pending = gesture(Edge::SE);
        pending.origin = None;
        assert_eq!(apply_gesture(&pending, 600.0, 500.0), None);
    }

    #[test]
    fn south_east_grows_and_clamps_to_viewport() {
        let grown = apply_gesture(&gesture(Edge::SE), 560.0, 430.0).unwrap();
        assert_eq!((grown.x, grown.y, grown.w, grown.h), (100.0, 100.0, 860.0, 630.0));
        let clamped = apply_gesture(&gesture(Edge::SE), 5000.0, 5000.0).unwrap();
        assert_eq!((clamped.w, clamped.h), (1180.0, 700.0));
    }

    #[test]
    fn north_west_keeps_opposite_corner_and_minimum_size() {
        let moved = apply_gesture(&gesture(Edge::NW), 450.0, 380.0).unwrap();
        assert_eq!((moved.x, moved.y, moved.w, moved.h), (50.0, 80.0, 850.0, 620.0));
        let tiny = apply_gesture(&gesture(Edge::NW), 5000.0, 5000.0).unwrap();
        assert_eq!((tiny.w, tiny.h), (MIN_WINDOW_W, MIN_WINDOW_H));
        assert_eq!((tiny.x + tiny.w, tiny.y + tiny.h), (900.0, 700.0));
    }

    #[test]
    fn move_keeps_part_of_the_window_visible() {
        let shifted = apply_gesture(&gesture(Edge::Move), 520.0, 410.0).unwrap();
        assert_eq!((shifted.x, shifted.y, shifted.w, shifted.h), (120.0, 110.0, 800.0, 600.0));
        let far = apply_gesture(&gesture(Edge::Move), -9000.0, 9000.0).unwrap();
        assert_eq!(far.x, MOVE_KEEP_VISIBLE - 800.0);
        assert_eq!(far.y, 800.0 - MOVE_KEEP_VISIBLE / 2.0);
    }
}
