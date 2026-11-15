use dioxus::html::input_data::MouseButton;
use dioxus::html::HasFileData;
use dioxus::prelude::*;
use xsftp_core::{ClipItem, ClipOp, DirEntry, Error};

use super::columns::{ColumnGrip, ColumnRoot};
use super::history::entry_left_behind;
use super::file_icon::FileIcon;
use super::listing::{sort_entries, ListingView, SortKey};
use super::pointer::{self, Phase, PointerState};
use super::terminal::open_terminal;
use super::state::{
    copy_text, reload_browsers, set_alive, show_error, spawn_core, spawn_core_cancellable, Dialog, EditorDoc, OpenJob, ReloadScope,
    Shell,
};
use crate::format::format_bytes_exact;
use crate::i18n::t;
use crate::platform::{self, Opener};
use crate::platform::clipboard::{self, Contents};
use crate::runtime::core;

#[component]
pub fn FileBrowser(
    tab_id: String,
    session_id: String,
    path: String,
    active: ReadSignal<bool>,
) -> Element {
    let mut shell = use_context::<Shell>();
    let entries = use_signal(Vec::<DirEntry>::new);
    let mut selected = use_signal(Vec::<String>::new);
    let mut anchor = use_signal(|| None::<usize>);
    let mut drag = use_signal(|| None::<Marquee>);
    let mut file_drag = use_signal(|| None::<FileGesture>);
    let hover_gen = use_signal(|| 0u64);
    let mut hit_gen = use_signal(|| 0u64);
    let mut ignore_click = use_signal(|| false);
    let mut loading = use_signal(|| true);
    let mut load_failed = use_signal(|| false);
    let pending_read = use_hook(|| std::rc::Rc::new(std::cell::RefCell::new(tokio_util::sync::CancellationToken::new())));
    let pending_for_load = pending_read.clone();
    let pending_for_drop = pending_read.clone();
    use_drop(move || pending_for_drop.borrow().cancel());
    let mut path_edit = use_signal(|| path.clone());
    let session_for_load = session_id.clone();
    let path_for_load = path.clone();
    let tab_for_load = tab_id.clone();
    let reload = shell.browse_reload;
    let mut seen_reload = use_signal(|| None::<u64>);

    use_effect(move || {
        let (seq, scope) = reload();
        let first = seen_reload.peek().is_none();
        let visible = active();
        // Restored background tabs load on their first visit. Once loaded, they
        // keep receiving directory updates even while hidden. Visibility alone
        // must never issue another directory request.
        if (first && !visible) || *seen_reload.peek() == Some(seq) {
            return;
        }
        seen_reload.set(Some(seq));
        if !first && !scope.matches(&tab_for_load, &session_for_load, &path_for_load) {
            return;
        }
        pending_for_load.borrow().cancel();
        let session_for_load = session_for_load.clone();
        let path_for_load = path_for_load.clone();
        if first {
            // Re-mounted by a layout change: the list is what it was a moment ago.
            let reused = shell.listings.peek().reuse(&tab_for_load, &session_for_load, &path_for_load, std::time::Instant::now());
            if let Some(kept) = reused {
                reveal_left_behind(shell, &tab_for_load, &kept, selected, anchor);
                set_alive(entries, kept);
                set_alive(loading, false);
                return;
            }
        }
        loading.set(true);
        load_failed.set(false);
        if !xsftp_core::paths::is_windows_drive_list(&path_for_load)
            && !matches!(xsftp_core::paths::home_spec(&path_for_load), xsftp_core::paths::HomeSpec::Path(_))
        {
            let tab_for_home = tab_for_load.clone();
            let home = path_for_load.clone();
            let home_for_job = home.clone();
            *pending_for_load.borrow_mut() = spawn_core_cancellable(
                async move { core().resolve_home(&session_for_load, &home_for_job).await },
                move |result| {
                    set_alive(loading, false);
                    set_alive(load_failed, result.is_err());
                    match result {
                        Ok(path) => {
                            if path == home || !xsftp_core::paths::is_concrete_path(&path) {
                                show_error(shell, "无法解析 home 目录");
                            } else {
                                navigate(shell, &tab_for_home, path);
                            }
                        }
                        Err(Error::HostKeyUntrusted(info)) => shell.host_key.set(Some(info)),
                        Err(err) => show_error(shell, err.to_string()),
                    }
                },
            );
            return;
        }
        let tab_for_result = tab_for_load.clone();
        let session_for_result = session_for_load.clone();
        let path_for_result = path_for_load.clone();
        *pending_for_load.borrow_mut() = spawn_core_cancellable(
            async move { core().list_dir(&session_for_load, &path_for_load).await },
            move |result| {
                set_alive(loading, false);
                set_alive(load_failed, result.is_err());
                match result {
                    Ok(list) => {
                        if let Ok(mut cache) = shell.listings.try_write() {
                            cache.remember(&tab_for_result, &session_for_result, &path_for_result, &list);
                        }
                        reveal_left_behind(shell, &tab_for_result, &list, selected, anchor);
                        set_alive(entries, list);
                    }
                    Err(Error::HostKeyUntrusted(info)) => shell.host_key.set(Some(info)),
                    Err(err) => show_error(shell, err.to_string()),
                }
            },
        );
    });

    let protocol = shell
        .sessions
        .read()
        .iter()
        .find(|session| session.id == session_id)
        .map(|session| session.protocol.clone())
        .unwrap_or_else(|| "local".into());
    let is_local = protocol == "local";
    let view = shell.views.read().get(&tab_id).copied().unwrap_or_default();
    let mut rows = entries.read().clone();
    sort_entries(&mut rows, view.sort);
    let order: Vec<String> = rows.iter().map(|entry| entry.path.clone()).collect();
    let picked = rows
        .iter()
        .filter(|entry| selected.read().iter().any(|path| path == &entry.path))
        .cloned()
        .collect::<Vec<_>>();
    let mut menu = use_signal(|| None::<FileMenu>);
    let mut place_menu = use_signal(|| None::<(f64, f64)>);
    let mut paste_available = use_signal(|| None::<bool>);
    let mut external_dir = use_signal(|| None::<String>);
    use_effect(move || {
        if menu.read().is_some() || place_menu.read().is_some() {
            let request = clipboard::read();
            spawn(async move {
                let available = match clipboard::receive(request).await {
                    Ok(Contents::Files(paths)) => !paths.is_empty(),
                    Ok(Contents::Internal) => !core().clipboard().items.is_empty(),
                    _ => false,
                };
                set_alive(paste_available, Some(available));
            });
        }
    });
    use_effect(move || {
        if !active() {
            menu.set(None);
            place_menu.set(None);
            external_dir.set(None);
        }
    });
    let can_compress = protocol == "local" || protocol == xsftp_core::PROTOCOL_SFTP;
    let can_terminal = protocol == xsftp_core::PROTOCOL_SFTP;
    let at_computer = xsftp_core::paths::is_windows_drive_list(&path);
    let can_up = xsftp_core::paths::parent(&protocol, &path).is_some();
    let can_back = shell.nav.read().get(&tab_id).is_some_and(|history| history.can_go_back());
    let at_root = xsftp_core::paths::is_root(&protocol, &path);

    rsx! {
        div { class: "panel", hidden: !active(),
            div { class: "toolbar",
                button {
                    disabled: at_root,
                    onclick: {
                        let protocol = protocol.clone();
                        let tab_id = tab_id.clone();
                        move |_| navigate(shell, &tab_id, xsftp_core::paths::root(&protocol))
                    },
                    {t("browser.root")}
                }
                button {
                    onclick: {
                        let tab_id = tab_id.clone();
                        let session_id = session_id.clone();
                        let pending = pending_read.clone();
                        move |_| {
                            if *loading.peek() || *load_failed.peek() {
                                pending.borrow().cancel();
                                core().registry.invalidate(&session_id);
                            }
                            reload_browsers(shell, ReloadScope::Tab(tab_id.clone()));
                        }
                    },
                    {t("browser.refresh")}
                }
                button {
                    disabled: at_computer,
                    onclick: {
                        let session_id = session_id.clone();
                        let path = path.clone();
                        move |_| shell.dialog.set(Some(Dialog::Mkdir { session_id: session_id.clone(), parent: path.clone(), name: String::new() }))
                    },
                    {t("browser.mkdir")}
                }
                if can_terminal {
                    button {
                        title: t("monitor.open"), "aria-label": t("monitor.open"),
                        onclick: {
                            let session_id = session_id.clone();
                            move |_| super::monitor::open_monitor(shell, &session_id)
                        },
                        {t("monitor.title")}
                    }
                    button {
                        title: t("browser.open_terminal"),
                        onclick: {
                            let tab_id = tab_id.clone();
                            let session_id = session_id.clone();
                            let path = path.clone();
                            move |_| open_terminal(shell, Some(&tab_id), &session_id, &path, None)
                        },
                        {t("browser.terminal")}
                    }
                }
            }
            div { class: "pathbar",
                button {
                    class: "pathbar-icon",
                    disabled: !can_back,
                    title: t("browser.back"),
                    "aria-label": t("browser.back"),
                    onclick: {
                        let tab_id = tab_id.clone();
                        move |_| go_back(shell, &tab_id)
                    },
                    svg {
                        width: "16", height: "16", view_box: "0 0 20 20",
                        fill: "none", stroke: "currentColor", stroke_width: "1.5",
                        stroke_linecap: "round", stroke_linejoin: "round",
                        "aria-hidden": "true",
                        path { d: "M16 10H4M9 5l-5 5 5 5" }
                    }
                }
                button {
                    class: "pathbar-icon",
                    disabled: !can_up,
                    title: t("browser.up"),
                    "aria-label": t("browser.up"),
                    onclick: {
                        let protocol = protocol.clone();
                        let path = path.clone();
                        let tab_id = tab_id.clone();
                        move |_| {
                            if let Some(parent) = xsftp_core::paths::parent(&protocol, &path) {
                                navigate(shell, &tab_id, parent);
                            }
                        }
                    },
                    svg {
                        width: "16", height: "16", view_box: "0 0 20 20",
                        fill: "none", stroke: "currentColor", stroke_width: "1.5",
                        stroke_linecap: "round", stroke_linejoin: "round",
                        "aria-hidden": "true",
                        path { d: "M10 16V4M5 9l5-5 5 5" }
                    }
                }
                input {
                    value: "{path_edit}",
                    placeholder: if at_computer { t("browser.this_pc") } else { "" },
                    oninput: move |event| path_edit.set(event.value()),
                    onkeydown: {
                        let tab_id = tab_id.clone();
                        move |event| {
                            if event.key() == Key::Enter {
                                enter_path(shell, &tab_id, path_edit());
                            }
                        }
                    }
                }
                button {
                    class: "pathbar-icon pathbar-go",
                    title: t("browser.go"),
                    "aria-label": t("browser.go"),
                    onclick: {
                        let tab_id = tab_id.clone();
                        move |_| enter_path(shell, &tab_id, path_edit())
                    },
                    svg {
                        width: "16", height: "16", view_box: "0 0 20 20",
                        fill: "none", stroke: "currentColor", stroke_width: "1.5",
                        stroke_linecap: "round", stroke_linejoin: "round",
                        "aria-hidden": "true",
                        path { d: "M4 10h12M11 5l5 5-5 5" }
                    }
                }
            }
            div {
                class: if shell.drag_over.read().as_deref() == Some(tab_id.as_str()) { "files drop-target" } else { "files" },
                "data-xsftp-files": "{tab_id}",
                "data-xsftp-session": "{session_id}",
                "data-xsftp-dir": "{path}",
                tabindex: "0",
                style: "--cols: {view.grid_template()}; --row-min: {view.row_min_width()}px;",
                onmousedown: {
                    let tab_id = tab_id.clone();
                    move |_| focus_files(shell, &tab_id)
                },
                onkeydown: {
                    let session_id = session_id.clone();
                    let path = path.clone();
                    let picked = picked.clone();
                    let order = order.clone();
                    move |event| {
                        let command = event.modifiers().ctrl() || event.modifiers().meta();
                        let key = event.key().to_string().to_ascii_lowercase();
                        if command && key == "a" && !event.modifiers().alt() {
                            event.prevent_default();
                            event.stop_propagation();
                            let next = hit_gen.peek().wrapping_add(1);
                            hit_gen.set(next);
                            selected.set(order.clone());
                            anchor.set((!order.is_empty()).then_some(0));
                            menu.set(None);
                            place_menu.set(None);
                        } else if (command && key == "v") || (event.modifiers().shift() && event.key() == Key::Insert) {
                            event.prevent_default();
                            event.stop_propagation();
                            if !at_computer { paste_clipboard(shell, session_id.clone(), path.clone()); }
                        } else if command && matches!(key.as_str(), "c" | "x") {
                            event.prevent_default();
                            event.stop_propagation();
                            copy_entries(shell, &session_id, &picked, if key == "x" { ClipOp::Cut } else { ClipOp::Copy });
                        }
                    }
                },
                ondragover: {
                    let tab_id = tab_id.clone();
                    move |event| {
                        event.prevent_default();
                        event.stop_propagation();
                        if !at_computer && !event.files().is_empty() {
                            shell.drag_over.set(Some(tab_id.clone()));
                            external_dir.set(None);
                        }
                    }
                },
                ondragleave: move |_| {
                    shell.drag_over.set(None);
                    external_dir.set(None);
                },
                ondrop: {
                    let session_id = session_id.clone();
                    let path = path.clone();
                    let tab_id = tab_id.clone();
                    move |event| {
                        event.prevent_default();
                        event.stop_propagation();
                        shell.drag_over.set(None);
                        external_dir.set(None);
                        if !at_computer {
                            focus_files(shell, &tab_id);
                            import_drop(shell, &event, session_id.clone(), path.clone());
                        }
                    }
                },
                onpointerdown: {
                    let list_id = tab_id.clone();
                    move |event| {
                        if event.trigger_button() != Some(MouseButton::Primary) {
                            return;
                        }
                        let point = event.client_coordinates();
                        let additive = event.modifiers().ctrl() || event.modifiers().meta();
                        drag.set(Some(Marquee {
                            x0: point.x,
                            y0: point.y,
                            x1: point.x,
                            y1: point.y,
                            additive,
                            base: selected.peek().clone(),
                            list_id: list_id.clone(),
                            moved: false,
                        }));
                        capture_pointer(list_id.clone(), event.pointer_id());
                    }
                },
                onpointermove: move |event| {
                    let Some(mut current) = drag.peek().clone() else {
                        return;
                    };
                    let point = event.client_coordinates();
                    let distance = (point.x - current.x0).hypot(point.y - current.y0);
                    if !current.moved && distance < 4.0 {
                        return;
                    }
                    current.x1 = point.x;
                    current.y1 = point.y;
                    current.moved = true;
                    drag.set(Some(current.clone()));
                    schedule_hits(hit_gen, selected, current);
                },
                onpointerup: move |_| {
                    let moved = drag.peek().as_ref().is_some_and(|current| current.moved);
                    drag.set(None);
                    if moved {
                        ignore_click.set(true);
                    }
                },
                onclick: move |_| {
                    if ignore_click() {
                        ignore_click.set(false);
                        return;
                    }
                    let next = hit_gen.peek().wrapping_add(1);
                    hit_gen.set(next);
                    selected.set(Vec::new());
                    anchor.set(None);
                    menu.set(None);
                    place_menu.set(None);
                },
                oncontextmenu: move |event| {
                    event.prevent_default();
                    if at_computer && (shell.clip_count)() == 0 {
                        return;
                    }
                    let point = event.client_coordinates();
                    menu.set(None);
                    paste_available.set(None);
                    place_menu.set(Some((point.x, point.y)));
                },
                ListingHead { tab_id: tab_id.clone(), view }
                if loading() {
                    div { class: "empty", {t("browser.loading")} }
                } else if rows.is_empty() {
                    div { class: "empty", {t("browser.empty")} }
                }
                for entry in rows {
                    {
                        let entry_path = entry.path.clone();
                        let menu_entry = entry.clone();
                        let open_entry = entry.clone();
                        let drag_entry = entry.clone();
                        let class = format!("row{}{}",
                            if selected.read().iter().any(|path| path == &entry.path) { " selected" } else { "" },
                            if external_dir.read().as_deref() == Some(entry.path.as_str()) { " external-drop-target" } else { "" },
                        );
                        let tab_id = tab_id.clone();
                        let session_id = session_id.clone();
                        let source_dir = path.clone();
                        let order = order.clone();
                        let menu_order = order.clone();
                        let chosen = picked.clone();
                        rsx! {
                            div {
                                key: "{entry.path}",
                                class: "{class}",
                                "data-xsftp-row": "{entry.path}",
                                "data-xsftp-isdir": if entry.is_dir { "1" } else { "0" },
                                ondragover: {
                                    let tab_id = tab_id.clone();
                                    let target = entry.is_dir.then(|| entry.path.clone());
                                    move |event| {
                                        event.prevent_default();
                                        event.stop_propagation();
                                        if !event.files().is_empty() {
                                            shell.drag_over.set(Some(tab_id.clone()));
                                            external_dir.set(target.clone());
                                        }
                                    }
                                },
                                ondrop: {
                                    let tab_id = tab_id.clone();
                                    let session_id = session_id.clone();
                                    let dest = if entry.is_dir { entry.path.clone() } else { source_dir.clone() };
                                    move |event| {
                                        event.prevent_default();
                                        event.stop_propagation();
                                        shell.drag_over.set(None);
                                        external_dir.set(None);
                                        focus_files(shell, &tab_id);
                                        import_drop(shell, &event, session_id.clone(), dest.clone());
                                    }
                                },
                                onpointerdown: {
                                    let chosen = chosen.clone();
                                    let drag_entry = drag_entry.clone();
                                    let session_id = session_id.clone();
                                    let source_dir = source_dir.clone();
                                    move |event| {
                                        event.stop_propagation();
                                        if event.trigger_button() != Some(MouseButton::Primary) {
                                            return;
                                        }
                                        let point = event.client_coordinates();
                                        let entries = if selected.peek().iter().any(|item| item == &drag_entry.path) {
                                            chosen.clone()
                                        } else {
                                            vec![drag_entry.clone()]
                                        };
                                        file_drag.set(Some(FileGesture {
                                            x: point.x,
                                            y: point.y,
                                            x0: point.x,
                                            y0: point.y,
                                            moved: false,
                                            session_id: session_id.clone(),
                                            source_dir: source_dir.clone(),
                                            entries,
                                        }));
                                        follow_file_drag(shell, file_drag, selected, hover_gen, event.pointer_id(), point.x, point.y);
                                    }
                                },
                                onclick: move |event| {
                                    event.stop_propagation();
                                    if event.trigger_button() != Some(MouseButton::Primary) {
                                        return;
                                    }
                                    if ignore_click() {
                                        ignore_click.set(false);
                                        return;
                                    }
                                    menu.set(None);
                                    let next = hit_gen.peek().wrapping_add(1);
                                    hit_gen.set(next);
                                    select_row(selected, anchor, &order, &entry_path, event.modifiers().shift(), event.modifiers().ctrl() || event.modifiers().meta());
                                },
                                ondoubleclick: {
                                    let open_dir = source_dir.clone();
                                    move |event| {
                                        event.stop_propagation();
                                        if open_entry.is_dir {
                                            navigate(shell, &tab_id, open_entry.path.clone());
                                        } else {
                                            open_entry_default(
                                                shell,
                                                &session_id,
                                                &open_dir,
                                                open_entry.clone(),
                                                is_local,
                                            );
                                        }
                                    }
                                },
                                span {
                                    class: if entry.is_dir { "name dir" } else { "name file" },
                                    "data-col": "0",
                                    title: "{entry.name}",
                                    oncontextmenu: move |event| {
                                        event.prevent_default();
                                        event.stop_propagation();
                                        let point = event.client_coordinates();
                                        if !selected.peek().iter().any(|path| path == &menu_entry.path) {
                                            selected.set(vec![menu_entry.path.clone()]);
                                            if let Some(index) = menu_order.iter().position(|path| path == &menu_entry.path) {
                                                anchor.set(Some(index));
                                            }
                                        }
                                        place_menu.set(None);
                                        paste_available.set(None);
                                        menu.set(Some(FileMenu { x: point.x, y: point.y, entry: menu_entry.clone() }));
                                    },
                                    FileIcon { name: entry.name.clone(), is_dir: entry.is_dir }
                                    span { class: "label", {entry.name.clone()} }
                                }
                                span {
                                    class: "muted cell",
                                    "data-col": "1",
                                    title: "{entry.size.map(format_bytes_exact).unwrap_or_default()}",
                                    {entry.size.map(crate::format::format_bytes).unwrap_or_default()}
                                }
                                span {
                                    class: "muted cell",
                                    "data-col": "2",
                                    title: "{entry.modified.clone().unwrap_or_default()}",
                                    {entry.modified.clone().unwrap_or_default()}
                                }
                            }
                        }
                    }
                }
                div { class: "list-tail" }
            }
            if let Some(current) = drag.read().clone().filter(|current| current.moved) {
                div {
                    class: "marquee",
                    style: "left: {current.x0.min(current.x1)}px; top: {current.y0.min(current.y1)}px; width: {(current.x0 - current.x1).abs()}px; height: {(current.y0 - current.y1).abs()}px;",
                }
            }
            if let Some(current) = file_drag.read().clone().filter(|current| current.moved) {
                div {
                    class: "drag-ghost",
                    style: "left: {current.x + 12.0}px; top: {current.y + 12.0}px;",
                    "{current.entries.len()} 项"
                }
            }
            if let Some((x, y)) = place_menu() {
                PlaceMenu {
                    x,
                    y,
                    session_id: session_id.clone(),
                    current_path: path.clone(),
                    dir_name: {
                        let name = xsftp_core::paths::file_name(&protocol, &path);
                        if name.is_empty() { path.clone() } else { name }
                    },
                    tab_id: tab_id.clone(),
                    can_terminal,
                    can_paste: paste_available().unwrap_or((shell.clip_count)() > 0) && !at_computer,
                    can_create: !at_computer,
                    on_close: move |_| place_menu.set(None),
                }
            }
            if let Some(file_menu) = menu.read().clone() {
                FileContextMenu {
                    menu: file_menu,
                    targets: picked.clone(),
                    session_id: session_id.clone(),
                    current_path: path.clone(),
                    tab_id: tab_id.clone(),
                    is_local,
                    can_terminal,
                    can_paste: paste_available().unwrap_or((shell.clip_count)() > 0),
                    can_compress,
                    on_close: move |_| menu.set(None),
                }
            }
        }
    }
}

fn update_view(mut shell: Shell, tab_id: &str, change: impl FnOnce(ListingView) -> ListingView) {
    shell.views.with_mut(|views| {
        let current = views.get(tab_id).copied().unwrap_or_default();
        views.insert(tab_id.to_string(), change(current));
    });
}

#[component]
fn ListingHead(tab_id: String, view: ListingView) -> Element {
    let shell = use_context::<Shell>();
    let columns = [
        (SortKey::Name, "col.name"),
        (SortKey::Size, "col.size"),
        (SortKey::Modified, "col.modified"),
    ];
    rsx! {
        div {
            class: "head",
            onpointerdown: |event| event.stop_propagation(),
            oncontextmenu: |event| {
                event.prevent_default();
                event.stop_propagation();
            },
            for (sort_key, label) in columns {
                {
                    let column = sort_key.column();
                    let click_tab = tab_id.clone();
                    let width_tab = tab_id.clone();
                    let root = ColumnRoot {
                        attribute: "data-xsftp-files",
                        id: tab_id.clone(),
                    };
                    rsx! {
                        div {
                            key: "{label}",
                            class: "head-cell",
                            "data-col": "{column}",
                            onclick: move |_| update_view(shell, &click_tab, |current| ListingView {
                                sort: current.sort.clicked(sort_key),
                                ..current
                            }),
                            span { class: "head-label", {t(label)} }
                            if view.sort.key == sort_key {
                                span { class: "sort-icon",
                                    if view.sort.ascending {
                                        "▲"
                                    } else {
                                        "▼"
                                    }
                                }
                            }
                            ColumnGrip {
                                root,
                                column,
                                on_width: move |(column, width)| {
                                    update_view(shell, &width_tab, |current| current.with_width(column, width));
                                },
                            }
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, PartialEq)]
struct FileMenu {
    x: f64,
    y: f64,
    entry: DirEntry,
}

#[component]
fn FileContextMenu(
    menu: FileMenu,
    targets: Vec<DirEntry>,
    session_id: String,
    current_path: String,
    tab_id: String,
    is_local: bool,
    can_terminal: bool,
    can_paste: bool,
    can_compress: bool,
    on_close: EventHandler<()>,
) -> Element {
    let mut shell = use_context::<Shell>();
    let entry = menu.entry.clone();
    let is_dir = entry.is_dir;
    let listing = current_path.clone();
    let anchor_x = menu.x;
    let anchor_y = menu.y;
    let left = use_signal(|| anchor_x);
    let top = use_signal(|| anchor_y);
    let max_height = use_signal(|| 320.0f64);
    rsx! {
        div {
            class: "context-backdrop",
            onmousedown: move |event| {
                if event.trigger_button() == Some(MouseButton::Primary) {
                    on_close.call(());
                }
            },
            oncontextmenu: move |event| {
                event.prevent_default();
                on_close.call(());
            },
        }
        div {
            class: "context-menu",
            style: "left: {left()}px; top: {top()}px; max-height: {max_height()}px;",
            onmounted: move |event| async move {
                keep_menu_inside(left, top, max_height, anchor_x, anchor_y, event).await;
            },
            onwheel: |event| event.stop_propagation(),
            onmousedown: |event| event.stop_propagation(),
            onclick: |event| event.stop_propagation(),
            button {
                onclick: {
                    let entry = entry.clone();
                    let session_id = session_id.clone();
                    let tab_id = tab_id.clone();
                    let dir = listing.clone();
                    move |_| {
                        on_close.call(());
                        if entry.is_dir {
                            navigate(shell, &tab_id, entry.path.clone());
                        } else {
                            open_entry_default(shell, &session_id, &dir, entry.clone(), is_local);
                        }
                    }
                },
                {t("browser.open")}
            }
            if !is_dir {
                button {
                    onclick: {
                        let entry = entry.clone();
                        let session_id = session_id.clone();
                        let dir = listing.clone();
                        move |_| {
                            on_close.call(());
                            open_in_editor(shell, &session_id, &dir, entry.clone());
                        }
                    },
                    {t("browser.open_text")}
                }
                button {
                    onclick: {
                        let entry = entry.clone();
                        let session_id = session_id.clone();
                        move |_| {
                            on_close.call(());
                            if platform::uses_system_chooser() {
                                open_selected(shell, &session_id, Some(entry.clone()), is_local, Opener::Chooser);
                                return;
                            }
                            let entry = entry.clone();
                            let session_id = session_id.clone();
                            spawn_core(async { platform::pick_program().await }, move |picked| {
                                match picked {
                                    Ok(Some(program)) => {
                                        open_selected(shell, &session_id, Some(entry.clone()), is_local, Opener::Program(program));
                                    }
                                    Ok(None) => {}
                                    Err(message) => show_error(shell, message),
                                }
                            });
                        }
                    },
                    {t("browser.open_with")}
                }
            }
            if !is_local && platform::is_desktop() && !targets.is_empty() {
                button {
                    onclick: {
                        let session_id = session_id.clone();
                        let targets = targets.clone();
                        move |_| {
                            on_close.call(());
                            download_entries(shell, &session_id, &targets);
                        }
                    },
                    {t("browser.download")}
                }
            }
            if can_terminal {
                div { class: "context-sep" }
                if !is_dir {
                    for administrator in [false, true] {
                        button {
                            key: "{administrator}",
                            onclick: {
                                let name = entry.name.clone();
                                let session_id = session_id.clone();
                                let tab_id = tab_id.clone();
                                let dir = listing.clone();
                                move |_| {
                                    on_close.call(());
                                    open_terminal(shell, Some(&tab_id), &session_id, &dir, Some(xsftp_core::terminal::run_line(&name, administrator)));
                                }
                            },
                            if administrator {
                                {t("browser.run_admin")}
                            } else {
                                {t("browser.run")}
                            }
                        }
                    }
                }
                button {
                    onclick: {
                        let session_id = session_id.clone();
                        let tab_id = tab_id.clone();
                        // A folder opens the terminal inside itself; a file, in the folder it is in.
                        let dir = if is_dir { entry.path.clone() } else { listing.clone() };
                        move |_| {
                            on_close.call(());
                            open_terminal(shell, Some(&tab_id), &session_id, &dir, None);
                        }
                    },
                    {t("browser.open_terminal")}
                }
            }
            div { class: "context-sep" }
            button {
                onclick: {
                    let entry = entry.clone();
                    let session_id = session_id.clone();
                    let dir = listing.clone();
                    move |_| {
                        on_close.call(());
                        shell.dialog.set(Some(Dialog::Rename {
                            session_id: session_id.clone(),
                            path: entry.path.clone(),
                            name: entry.name.clone(),
                            dir: dir.clone(),
                        }));
                    }
                },
                {t("browser.rename")}
            }
            button {
                onclick: {
                    let session_id = session_id.clone();
                    let targets = targets.clone();
                    move |_| {
                        on_close.call(());
                        delete_entries(shell, &session_id, &targets);
                    }
                },
                {t("browser.delete")}
            }
            div { class: "context-sep" }
            button {
                onclick: {
                    let session_id = session_id.clone();
                    let targets = targets.clone();
                    move |_| {
                        on_close.call(());
                        copy_entries(shell, &session_id, &targets, ClipOp::Copy);
                    }
                },
                {t("browser.copy")}
            }
            button {
                onclick: {
                    let session_id = session_id.clone();
                    let targets = targets.clone();
                    move |_| {
                        on_close.call(());
                        copy_entries(shell, &session_id, &targets, ClipOp::Cut);
                    }
                },
                {t("browser.cut")}
            }
            for names_only in [false, true] {
                button {
                    onclick: {
                        let text = targets.iter().map(|entry| if names_only { entry.name.as_str() } else { entry.path.as_str() }).collect::<Vec<_>>().join("\n");
                        move |_| { on_close.call(()); copy_text(shell, text.clone()); }
                    },
                    if names_only { {t("browser.copy_name")} } else { {t("browser.copy_path")} }
                }
            }
            button {
                disabled: !can_paste,
                onclick: {
                    let entry = entry.clone();
                    let session_id = session_id.clone();
                    let current_path = listing.clone();
                    move |_| {
                        on_close.call(());
                        let dest = if entry.is_dir { entry.path.clone() } else { current_path.clone() };
                        let session_id = session_id.clone();
                        paste_clipboard(shell, session_id, dest);
                    }
                },
                {t("browser.paste")}
            }
            if can_compress && !targets.is_empty() {
                button {
                    onclick: {
                        let session_id = session_id.clone();
                        let dir = listing.clone();
                        let names = targets.iter().map(|item| item.name.clone()).collect::<Vec<_>>();
                        move |_| {
                            on_close.call(());
                            let archive_name = if names.len() == 1 { names[0].clone() } else { "archive".into() };
                            shell.dialog.set(Some(Dialog::Compress {
                                session_id: session_id.clone(),
                                dir: dir.clone(),
                                names: names.clone(),
                                archive_name,
                                dest_dir: dir.clone(),
                                format: xsftp_core::archive::ArchiveFormat::Zip,
                            }));
                        }
                    },
                    {t("browser.compress")}
                }
            }
            if can_extract(&entry, &session_id, &shell) {
                button {
                    onclick: {
                        let entry = entry.clone();
                        let session_id = session_id.clone();
                        let dir = listing.clone();
                        move |_| {
                            on_close.call(());
                            let dest_dir = dir.clone();
                            shell.dialog.set(Some(Dialog::Extract {
                                session_id: session_id.clone(),
                                archive_path: entry.path.clone(),
                                archive_name: entry.name.clone(),
                                dest_dir,
                            }));
                        }
                    },
                    {t("browser.extract")}
                }
            }
            div { class: "context-sep" }
            button {
                onclick: {
                    let entry = entry.clone();
                    let session_id = session_id.clone();
                    let listing_dir = listing.clone();
                    move |_| {
                        on_close.call(());
                        shell.dialog.set(Some(Dialog::Properties {
                            session_id: session_id.clone(),
                            listing_dir: listing_dir.clone(),
                            path: entry.path.clone(),
                            name: entry.name.clone(),
                            is_dir: entry.is_dir,
                        }));
                    }
                },
                {t("browser.properties")}
            }
        }
    }
}

fn can_extract(entry: &DirEntry, session_id: &str, shell: &Shell) -> bool {
    if entry.is_dir || !xsftp_core::archive::is_archive(&entry.name) {
        return false;
    }
    shell
        .sessions
        .read()
        .iter()
        .find(|session| session.id == session_id)
        .map(|session| session.protocol == xsftp_core::PROTOCOL_SFTP)
        .unwrap_or(false)
}

#[derive(Clone)]
struct Marquee {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    additive: bool,
    base: Vec<String>,
    list_id: String,
    moved: bool,
}

fn select_row(
    mut selected: Signal<Vec<String>>,
    mut anchor: Signal<Option<usize>>,
    order: &[String],
    path: &str,
    shift: bool,
    toggle: bool,
) {
    let Some(index) = order.iter().position(|item| item == path) else {
        return;
    };
    if shift {
        let start = (*anchor.peek()).unwrap_or(index);
        let (lo, hi) = if start <= index { (start, index) } else { (index, start) };
        selected.set(order[lo..=hi].to_vec());
        return;
    }
    if toggle {
        selected.with_mut(|items| {
            if let Some(pos) = items.iter().position(|item| item == path) {
                items.remove(pos);
            } else {
                items.push(path.to_string());
            }
        });
    } else {
        selected.set(vec![path.to_string()]);
    }
    anchor.set(Some(index));
}

#[derive(Clone)]
struct FileGesture {
    x: f64,
    y: f64,
    x0: f64,
    y0: f64,
    moved: bool,
    session_id: String,
    source_dir: String,
    entries: Vec<DirEntry>,
}

struct DropHit {
    tab: String,
    session: String,
    dir: String,
    row: String,
    into_dir: bool,
}

fn path_holds(parent: &str, child: &str) -> bool {
    if child == parent {
        return true;
    }
    let prefix = if parent.ends_with('/') { parent.to_string() } else { format!("{parent}/") };
    child.starts_with(&prefix)
}

/// Drives a file drag from its press to its release: marks the pane under the
/// pointer while dragging and, on release over a file list, queues the transfer.
fn follow_file_drag(
    shell: Shell,
    mut file_drag: Signal<Option<FileGesture>>,
    mut selected: Signal<Vec<String>>,
    hover_gen: Signal<u64>,
    pointer_id: i32,
    x0: f64,
    y0: f64,
) {
    pointer::follow(pointer_id, x0, y0, move |pointer| {
        let mut shell = shell;
        let Some(mut current) = file_drag.peek().clone() else {
            return;
        };
        match pointer.phase {
            Phase::Move => {
                if !pointer.primary_held {
                    file_drag.set(None);
                    shell.drag_over.set(None);
                    return;
                }
                let distance = (pointer.x - current.x0).hypot(pointer.y - current.y0);
                current.x = pointer.x;
                current.y = pointer.y;
                if !current.moved && distance >= pointer::DRAG_DISTANCE {
                    current.moved = true;
                    let dragged: Vec<String> = current.entries.iter().map(|item| item.path.clone()).collect();
                    if *selected.peek() != dragged {
                        selected.set(dragged);
                    }
                }
                file_drag.set(Some(current));
                if distance >= pointer::DRAG_DISTANCE {
                    schedule_hover(shell, hover_gen, pointer.x, pointer.y);
                }
            }
            Phase::Cancel => {
                file_drag.set(None);
                shell.drag_over.set(None);
            }
            Phase::Up => {
                file_drag.set(None);
                shell.drag_over.set(None);
                if !current.moved {
                    return;
                }
                spawn(drop_files(shell, current, pointer));
            }
        }
    });
}

/// Queues the transfer for files released at `pointer`, if that is over a file list.
async fn drop_files(shell: Shell, current: FileGesture, pointer: PointerState) {
    let Some(hit) = drop_target(pointer.x, pointer.y).await else {
        return;
    };
    let dest_dir = if hit.into_dir { hit.row } else { hit.dir };
    let dest_session = hit.session;
    if dest_session == current.session_id && dest_dir == current.source_dir {
        return;
    }
    if current.entries.iter().any(|item| item.is_dir && path_holds(&item.path, &dest_dir)) {
        show_error(shell, "不能拖到自身目录里");
        return;
    }
    let op = if pointer.command {
        ClipOp::Copy
    } else if pointer.shift || dest_session == current.session_id {
        ClipOp::Cut
    } else {
        ClipOp::Copy
    };
    let items = current
        .entries
        .iter()
        .map(|item| ClipItem {
            session_id: current.session_id.clone(),
            path: item.path.clone(),
            name: item.name.clone(),
            is_dir: item.is_dir,
            size: item.size,
        })
        .collect::<Vec<_>>();
    let count = items.len();
    let listed = current.session_id.clone();
    let source_dir = current.source_dir.clone();
    let reload_dest = dest_dir.clone();
    let reload_session = dest_session.clone();
    let verb = if op == ClipOp::Copy { "复制" } else { "移动" };
    spawn_core(
        async move { core().transfer(op, &items, &dest_session, &dest_dir).await },
        move |result| match result {
            Ok(()) => {
                show_error(shell, format!("已开始{verb} {count} 项"));
                reload_browsers(
                    shell,
                    ReloadScope::Dirs(vec![(listed.clone(), source_dir.clone()), (reload_session.clone(), reload_dest.clone())]),
                );
            }
            Err(err) => show_error(shell, err.to_string()),
        },
    );
}

fn schedule_hover(mut shell: Shell, mut hover_gen: Signal<u64>, x: f64, y: f64) {
    let ticket = hover_gen.peek().wrapping_add(1);
    hover_gen.set(ticket);
    spawn(async move {
        let tab = list_under(x, y).await;
        if *hover_gen.peek() != ticket {
            return;
        }
        shell.drag_over.set(tab);
    });
}

async fn list_under(x: f64, y: f64) -> Option<String> {
    drop_target(x, y).await.map(|hit| hit.tab)
}

async fn drop_target(x: f64, y: f64) -> Option<DropHit> {
    let mut code = dioxus::document::eval(
        r#"
        const point = await dioxus.recv();
        const el = document.elementFromPoint(point[0], point[1]);
        if (!el) { dioxus.send([]); return; }
        const row = el.closest("[data-xsftp-row]");
        const list = el.closest("[data-xsftp-files]");
        if (!list) { dioxus.send([]); return; }
        dioxus.send([
            list.getAttribute("data-xsftp-files") || "",
            list.getAttribute("data-xsftp-session") || "",
            list.getAttribute("data-xsftp-dir") || "",
            row ? (row.getAttribute("data-xsftp-row") || "") : "",
            row && row.getAttribute("data-xsftp-isdir") === "1" ? "1" : "0"
        ]);
        "#,
    );
    if code.send([x, y]).is_err() {
        return None;
    }
    let parts: Vec<String> = code.recv().await.unwrap_or_default();
    if parts.len() != 5 || parts[0].is_empty() || parts[1].is_empty() {
        return None;
    }
    Some(DropHit {
        tab: parts[0].clone(),
        session: parts[1].clone(),
        dir: parts[2].clone(),
        row: parts[3].clone(),
        into_dir: parts[4] == "1",
    })
}

fn capture_pointer(list_id: String, pointer_id: i32) {
    spawn(async move {
        let code = dioxus::document::eval(
            r#"
            const listId = await dioxus.recv();
            const pointerId = await dioxus.recv();
            const root = document.querySelector('[data-xsftp-files="' + CSS.escape(listId) + '"]');
            if (root && root.setPointerCapture) root.setPointerCapture(pointerId);
            "#,
        );
        let _ = code.send(list_id);
        let _ = code.send(pointer_id);
    });
}

fn schedule_hits(mut hit_gen: Signal<u64>, mut selected: Signal<Vec<String>>, marquee: Marquee) {
    let ticket = hit_gen.peek().wrapping_add(1);
    hit_gen.set(ticket);
    spawn(async move {
        let hits = rows_in_rect(&marquee).await;
        if *hit_gen.peek() != ticket {
            return;
        }
        let mut next = if marquee.additive { marquee.base } else { Vec::new() };
        for path in hits {
            if !next.iter().any(|item| item == &path) {
                next.push(path);
            }
        }
        selected.set(next);
    });
}

async fn rows_in_rect(marquee: &Marquee) -> Vec<String> {
    let mut code = dioxus::document::eval(
        r#"
        const listId = await dioxus.recv();
        const box = await dioxus.recv();
        const root = document.querySelector('[data-xsftp-files="' + CSS.escape(listId) + '"]');
        if (!root) return [];
        const left = Math.min(box[0], box[2]);
        const top = Math.min(box[1], box[3]);
        const right = Math.max(box[0], box[2]);
        const bottom = Math.max(box[1], box[3]);
        const hits = [];
        for (const node of root.querySelectorAll("[data-xsftp-row]")) {
            const rect = node.getBoundingClientRect();
            if (rect.right < left || rect.left > right || rect.bottom < top || rect.top > bottom) continue;
            const path = node.getAttribute("data-xsftp-row");
            if (path) hits.push(path);
        }
        dioxus.send(hits);
        "#,
    );
    if code.send(marquee.list_id.clone()).is_err() {
        return Vec::new();
    }
    if code.send([marquee.x0, marquee.y0, marquee.x1, marquee.y1]).is_err() {
        return Vec::new();
    }
    code.recv().await.unwrap_or_default()
}

#[component]
fn PlaceMenu(
    x: f64,
    y: f64,
    session_id: String,
    current_path: String,
    dir_name: String,
    tab_id: String,
    can_terminal: bool,
    can_paste: bool,
    can_create: bool,
    on_close: EventHandler<()>,
) -> Element {
    let mut shell = use_context::<Shell>();
    let left = use_signal(|| x);
    let top = use_signal(|| y);
    let max_height = use_signal(|| 320.0f64);
    rsx! {
        div {
            class: "context-backdrop",
            onmousedown: move |event| {
                if event.trigger_button() == Some(MouseButton::Primary) {
                    on_close.call(());
                }
            },
            oncontextmenu: move |event| {
                event.prevent_default();
                on_close.call(());
            },
        }
        div {
            class: "context-menu",
            style: "left: {left()}px; top: {top()}px; max-height: {max_height()}px;",
            onmounted: move |event| async move {
                keep_menu_inside(left, top, max_height, x, y, event).await;
            },
            onwheel: |event| event.stop_propagation(),
            onmousedown: |event| event.stop_propagation(),
            onclick: |event| event.stop_propagation(),
            if can_terminal {
                button {
                    onclick: {
                        let session_id = session_id.clone();
                        let tab_id = tab_id.clone();
                        let current_path = current_path.clone();
                        move |_| {
                            on_close.call(());
                            open_terminal(shell, Some(&tab_id), &session_id, &current_path, None);
                        }
                    },
                    {t("browser.open_terminal")}
                }
                div { class: "context-sep" }
            }
            if can_paste {
                button {
                    onclick: {
                        let session_id = session_id.clone();
                        let current_path = current_path.clone();
                        move |_| {
                            on_close.call(());
                            paste_clipboard(shell, session_id.clone(), current_path.clone());
                        }
                    },
                    {t("browser.paste")}
                }
            }
            if can_create {
                if can_paste {
                    div { class: "context-sep" }
                }
                button {
                    onclick: {
                        let session_id = session_id.clone();
                        let current_path = current_path.clone();
                        move |_| {
                            on_close.call(());
                            shell.dialog.set(Some(Dialog::NewFile {
                                session_id: session_id.clone(),
                                parent: current_path.clone(),
                            }));
                        }
                    },
                    {t("browser.new_file")}
                }
                button {
                    onclick: {
                        let session_id = session_id.clone();
                        let current_path = current_path.clone();
                        move |_| {
                            on_close.call(());
                            shell.dialog.set(Some(Dialog::Mkdir {
                                session_id: session_id.clone(),
                                parent: current_path.clone(),
                                name: String::new(),
                            }));
                        }
                    },
                    {t("browser.new_dir")}
                }
                for names_only in [false, true] {
                    button {
                        onclick: {
                            let text = if names_only { dir_name.clone() } else { current_path.clone() };
                            move |_| { on_close.call(()); copy_text(shell, text.clone()); }
                        },
                        if names_only { {t("browser.copy_name")} } else { {t("browser.copy_path")} }
                    }
                }
                div { class: "context-sep" }
                button {
                    onclick: {
                        let session_id = session_id.clone();
                        let current_path = current_path.clone();
                        let dir_name = dir_name.clone();
                        move |_| {
                            on_close.call(());
                            shell.dialog.set(Some(Dialog::Properties {
                                session_id: session_id.clone(),
                                listing_dir: current_path.clone(),
                                path: current_path.clone(),
                                name: dir_name.clone(),
                                is_dir: true,
                            }));
                        }
                    },
                    {t("browser.properties")}
                }
            }
        }
    }
}

pub(super) async fn keep_menu_inside(
    left: Signal<f64>,
    top: Signal<f64>,
    max_height: Signal<f64>,
    x: f64,
    y: f64,
    event: dioxus::prelude::Event<dioxus::prelude::MountedData>,
) {
    let Ok(_) = event.get_client_rect().await else {
        return;
    };
    let mut code = dioxus::document::eval(
        r#"
        const menus = document.querySelectorAll('.context-menu');
        const el = menus[menus.length - 1];
        dioxus.send([
            window.innerWidth,
            window.innerHeight,
            el ? el.offsetWidth : 0,
            el ? el.scrollHeight : 0
        ]);
        "#,
    );
    let view: Vec<f64> = code.recv().await.unwrap_or_default();
    if view.len() != 4 {
        return;
    }
    let margin = 8.0;
    let width = view[2];
    let height = view[3];
    let below = (view[1] - y - margin).max(margin);
    let above = (y - margin).max(margin);
    let (next_top, limit) = if height <= below {
        (y, below)
    } else if height <= above {
        ((y - height).max(margin), above)
    } else if above > below {
        (margin, above.min(view[1] - margin * 2.0))
    } else {
        (y.min((view[1] - below).max(margin)), below.min(view[1] - margin * 2.0))
    };
    let mut next_left = x;
    if x + width > view[0] - margin {
        next_left = (view[0] - width - margin).max(margin);
    }
    set_alive(left, next_left);
    set_alive(top, next_top);
    set_alive(max_height, limit.max(margin));
}

fn paste_clipboard(shell: Shell, session_id: String, dest: String) {
    let request = clipboard::read();
    // Reading the OS clipboard must survive the context menu closing.
    spawn_core(async move { clipboard::receive(request).await }, move |result| {
        match result {
            Ok(Contents::Files(paths)) => queue_local_files(shell, paths, session_id.clone(), dest.clone()),
            Ok(Contents::Internal) if !core().clipboard().items.is_empty() => paste_internal(shell, session_id.clone(), dest.clone()),
            Ok(_) => show_error(shell, t("browser.clipboard_empty")),
            Err(error) => show_error(shell, error),
        }
    });
}

fn paste_internal(mut shell: Shell, session_id: String, dest: String) {
    let mut dirs = vec![(session_id.clone(), dest.clone())];
    let clip = core().clipboard();
    if clip.op == ClipOp::Cut {
        for item in &clip.items {
            if let Some(parent) = listing_parent(shell, &item.session_id, &item.path) {
                dirs.push((item.session_id.clone(), parent));
            }
        }
    }
    spawn_core(async move { core().paste(&session_id, &dest).await }, move |result| {
        shell.clip_count.set(core().clipboard().items.len());
        match result {
            Ok(()) => reload_browsers(shell, ReloadScope::Dirs(dirs.clone())),
            Err(err) => show_error(shell, err.to_string()),
        }
    });
}

fn queue_local_files(shell: Shell, paths: Vec<std::path::PathBuf>, session_id: String, dest: String) {
    if paths.is_empty() { return; }
    let dirs = vec![(session_id.clone(), dest.clone())];
    spawn_core(async move { core().import_local_paths(&paths, &session_id, &dest).await }, move |result| {
        match result {
            Ok(count) => {
                show_error(shell, format!("已添加 {count} 项到传输队列"));
                reload_browsers(shell, ReloadScope::Dirs(dirs.clone()));
            }
            Err(error) => show_error(shell, error.to_string()),
        }
    });
}

fn import_drop(shell: Shell, event: &DragEvent, session_id: String, dest: String) {
    // Desktop events carry native full paths in `files()`. On Windows the
    // DataTransfer file is a framework placeholder; never use its fake path.
    let native: Vec<_> = event.files().iter().map(|file| file.path()).collect();
    let transfer = event.data_transfer();
    let paths = dropped_paths(&native, transfer.files().len(), transfer.get_data("text/uri-list").as_deref());
    queue_local_files(shell, paths, session_id, dest);
}

fn dropped_paths(native: &[std::path::PathBuf], file_count: usize, uris: Option<&str>) -> Vec<std::path::PathBuf> {
    if file_count > 0 { return native.to_vec(); }
    // GTK file managers can expose only a URI list. Match it against this
    // native drag's full paths so text/URL drags cannot reuse cached old files.
    let Some(uris) = uris else { return Vec::new(); };
    // WebKit hides local URI contents from custom-scheme pages. The advertised
    // URI type plus absolute paths from the native drag still identifies files.
    if uris.trim().is_empty() {
        return if native.iter().all(|path| path.is_absolute()) { native.to_vec() } else { Vec::new() };
    }
    let paths: Option<Vec<_>> = uris.lines().map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|uri| url::Url::parse(uri).ok()?.to_file_path().ok()).collect();
    paths.filter(|paths| !paths.is_empty() && paths.iter().all(|path| native.contains(path))).unwrap_or_default()
}

#[cfg(test)]
mod external_drop_tests {
    use super::dropped_paths;

    #[test]
    fn gtk_uri_drops_decode_spaces_and_unicode_and_match_native_paths() {
        let first = std::env::temp_dir().join("拖入 file.txt");
        let second = std::env::temp_dir().join("directory");
        let uris = format!("# files\r\n{}\r\n{}\r\n", url::Url::from_file_path(&first).unwrap(), url::Url::from_file_path(&second).unwrap());
        let native = vec![first, second];
        assert_eq!(dropped_paths(&native, 0, Some(&uris)), native);
        assert_eq!(dropped_paths(&native, 0, Some("")), native);
        // Windows supplies a placeholder HTML File and the native full paths.
        assert_eq!(dropped_paths(&native, 1, None), native);
    }

    #[test]
    fn text_and_unrelated_uri_drops_cannot_reuse_cached_native_paths() {
        let native = vec![std::env::temp_dir().join("old.txt")];
        assert!(dropped_paths(&native, 0, None).is_empty());
        assert!(dropped_paths(&native, 0, Some("https://example.com/file")).is_empty());
        let unrelated = url::Url::from_file_path(std::env::temp_dir().join("other.txt")).unwrap();
        assert!(dropped_paths(&native, 0, Some(unrelated.as_str())).is_empty());
        assert!(dropped_paths(&[], 0, Some(unrelated.as_str())).is_empty());
        assert!(dropped_paths(&["https://example.com/file".into()], 0, Some("")).is_empty());
    }
}

fn focus_files(mut shell: Shell, tab_id: &str) {
    let pane = shell.tabs.peek().iter().find(|tab| tab.id == tab_id).map(|tab| tab.pane.clone());
    if let Some(pane) = pane {
        if *shell.focus.peek() != pane { shell.focus.set(pane); }
    }
    let eval = dioxus::document::eval(r#"
        const id = await dioxus.recv();
        const el = [...document.querySelectorAll('[data-xsftp-files]')].find(el => el.dataset.xsftpFiles === id);
        el?.focus({preventScroll: true});
    "#);
    let _ = eval.send(tab_id);
}

/// Opens `next` in the tab and remembers the folder it leaves for the back button.
fn navigate(shell: Shell, tab_id: &str, next: String) {
    go_to(shell, tab_id, next, true);
}

/// The path box and its button: a path that is already open just refreshes.
fn enter_path(shell: Shell, tab_id: &str, typed: String) {
    let typed = typed.trim().to_string();
    if typed.is_empty() {
        return;
    }
    let current = shell.tabs.peek().iter().find(|tab| tab.id == tab_id).and_then(|tab| tab.path.clone());
    if current.as_deref() == Some(typed.as_str()) {
        reload_browsers(shell, ReloadScope::Tab(tab_id.to_string()));
    } else {
        navigate(shell, tab_id, typed);
    }
}

/// Returns to the folder the tab was in before its last move.
fn go_back(mut shell: Shell, tab_id: &str) {
    let previous = shell.nav.write().get_mut(tab_id).and_then(|history| history.back());
    if let Some(previous) = previous {
        go_to(shell, tab_id, previous, false);
    }
}

fn go_to(mut shell: Shell, tab_id: &str, next: String, remember: bool) {
    let found = shell
        .tabs
        .peek()
        .iter()
        .find(|tab| tab.id == tab_id)
        .map(|tab| (tab.path.clone().unwrap_or_default(), tab.session_id.clone()));
    let Some((from, session_id)) = found else {
        return;
    };
    let protocol = session_id
        .and_then(|id| shell.sessions.peek().iter().find(|session| session.id == id).map(|session| session.protocol.clone()))
        .unwrap_or_else(|| xsftp_core::PROTOCOL_LOCAL.to_string());
    if remember && from != next {
        shell.nav.write().entry(tab_id.to_string()).or_default().leave(&from);
    }
    match entry_left_behind(&protocol, &from, &next) {
        Some(path) => {
            shell.reveal.write().insert(tab_id.to_string(), path);
        }
        None => {
            shell.reveal.write().remove(tab_id);
        }
    }
    shell.tabs.with_mut(|tabs| {
        if let Some(tab) = tabs.iter_mut().find(|tab| tab.id == tab_id) {
            tab.path = Some(next);
        }
    });
    super::state::persist_tabs(shell);
}

/// Arrived by going up or back: select the folder just left and bring it into view.
/// Consumes the pending request whichever way the list was obtained (fresh or cached).
fn reveal_left_behind(
    mut shell: Shell,
    tab_id: &str,
    list: &[DirEntry],
    selected: Signal<Vec<String>>,
    anchor: Signal<Option<usize>>,
) {
    let wanted = shell.reveal.try_write().ok().and_then(|mut map| map.remove(tab_id));
    let Some(path) = wanted.filter(|path| list.iter().any(|entry| &entry.path == path)) else {
        return;
    };
    set_alive(selected, vec![path.clone()]);
    set_alive(anchor, None);
    scroll_to_row(tab_id.to_string(), path);
}

/// Scrolls the row for `path` into the middle of the list. The row is rendered a little
/// after the list is stored, so the page is polled (up to about a second) until it exists.
fn scroll_to_row(tab_id: String, path: String) {
    spawn(async move {
        let code = dioxus::document::eval(
            r#"
            const [tabId, path] = await dioxus.recv();
            let tries = 0;
            const find = () => {
                const list = document.querySelector('[data-xsftp-files="' + CSS.escape(tabId) + '"]');
                const row = list && Array.from(list.querySelectorAll('[data-xsftp-row]'))
                    .find((candidate) => candidate.getAttribute('data-xsftp-row') === path);
                if (row) {
                    row.scrollIntoView({ block: 'center' });
                } else if (++tries < 60) {
                    requestAnimationFrame(find);
                }
            };
            requestAnimationFrame(find);
            "#,
        );
        let _ = code.send((tab_id, path));
    });
}

fn listing_parent(shell: Shell, session_id: &str, path: &str) -> Option<String> {
    let protocol = shell
        .sessions
        .peek()
        .iter()
        .find(|session| session.id == session_id)
        .map(|session| session.protocol.clone())?;
    xsftp_core::paths::parent(&protocol, path)
}

fn delete_entries(mut shell: Shell, session_id: &str, entries: &[DirEntry]) {
    if entries.is_empty() {
        return;
    }
    let label = if entries.len() == 1 {
        entries[0].name.clone()
    } else {
        format!("{} 项", entries.len())
    };
    let paths = entries.iter().map(|entry| (entry.path.clone(), entry.is_dir)).collect::<Vec<_>>();
    if shell.settings.read().confirm_delete {
        shell.dialog.set(Some(Dialog::Delete {
            session_id: session_id.to_string(),
            label,
            paths,
        }));
        return;
    }
    let session_id = session_id.to_string();
    // Queued as tasks: the list refreshes as each delete finishes, failures toast.
    spawn_core(
        async move { core().delete_paths(&session_id, &paths).await },
        move |result| {
            if let Err(err) = result {
                show_error(shell, err.to_string());
            }
        },
    );
}

fn copy_entries(mut shell: Shell, session_id: &str, entries: &[DirEntry], op: ClipOp) {
    if entries.is_empty() {
        return;
    }
    let items = entries
        .iter()
        .map(|entry| ClipItem {
            session_id: session_id.to_string(),
            path: entry.path.clone(),
            name: entry.name.clone(),
            is_dir: entry.is_dir,
            size: entry.size,
        })
        .collect::<Vec<_>>();
    let count = items.len();
    core().set_clipboard(op, items);
    shell.clip_count.set(count);
    let text = entries.iter().map(|entry| entry.path.as_str()).collect::<Vec<_>>().join("\n");
    let request = clipboard::claim_internal(text);
    spawn_core(async move { clipboard::receive(request).await }, move |result| {
        match result {
            Ok(()) => show_error(shell, format!("{} {count} 项", if op == ClipOp::Copy { "已复制" } else { "已准备移动" })),
            Err(error) => show_error(shell, error),
        }
    });
}

/// Copies remote entries into a local directory the user picks.
fn download_entries(shell: Shell, session_id: &str, entries: &[DirEntry]) {
    if entries.is_empty() {
        return;
    }
    let items = entries
        .iter()
        .map(|entry| ClipItem {
            session_id: session_id.to_string(),
            path: entry.path.clone(),
            name: entry.name.clone(),
            is_dir: entry.is_dir,
            size: entry.size,
        })
        .collect::<Vec<_>>();
    let count = items.len();
    // The native folder dialog runs off the UI thread; the UI stays responsive
    // and the download is queued as an ordinary transfer task afterwards.
    spawn_core(
        async { platform::pick_folder(t("browser.download_pick")).await },
        move |picked| {
            let folder = match picked {
                Ok(Some(folder)) => folder,
                Ok(None) => return,
                Err(message) => {
                    show_error(shell, message);
                    return;
                }
            };
            let dest_dir = folder.to_string_lossy().into_owned();
            let items = items.clone();
            let job_dir = dest_dir.clone();
            spawn_core(
                async move {
                    core()
                        .transfer(ClipOp::Copy, &items, xsftp_core::LOCAL_SESSION_ID, &job_dir)
                        .await
                },
                move |result| match result {
                    Ok(()) => {
                        show_error(shell, format!("已开始下载 {count} 项"));
                        reload_browsers(
                            shell,
                            ReloadScope::Dirs(vec![(
                                xsftp_core::LOCAL_SESSION_ID.to_string(),
                                dest_dir.clone(),
                            )]),
                        );
                    }
                    Err(err) => show_error(shell, err.to_string()),
                },
            );
        },
    );
}

fn open_entry_default(
    shell: Shell,
    session_id: &str,
    listing_dir: &str,
    entry: DirEntry,
    is_local: bool,
) {
    if xsftp_core::text::is_recognized_text(&entry.name) {
        open_in_editor(shell, session_id, listing_dir, entry);
    } else {
        open_selected(shell, session_id, Some(entry), is_local, Opener::Default);
    }
}

fn open_in_editor(
    mut shell: Shell,
    session_id: &str,
    listing_dir: &str,
    entry: DirEntry,
) {
    if entry.is_dir || shell.opening.read().is_some() {
        return;
    }
    if let Err(err) = xsftp_core::text::check_editable_size(entry.size) {
        show_error(shell, err.to_string());
        return;
    }
    let job = OpenJob {
        name: entry.name.clone(),
        progress: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        total: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(entry.size.unwrap_or(0))),
        cancel: tokio_util::sync::CancellationToken::new(),
    };
    shell.opening.set(Some(job.clone()));
    let progress = std::sync::Arc::clone(&job.progress);
    let total = std::sync::Arc::clone(&job.total);
    let cancel = job.cancel.clone();
    let session = session_id.to_string();
    let dir = listing_dir.to_string();
    let path = entry.path.clone();
    let name = entry.name;
    spawn_core(
        async move {
            let session_ref = session;
            let path_ref = path;
            core()
                .read_text(&session_ref, &path_ref, &progress, &total, &cancel)
                .await
                .map(|text| (session_ref, path_ref, text))
        },
        move |result| {
            shell.opening.set(None);
            match result {
                Ok((session_id, path, text)) => {
                    shell.editor.set(Some(EditorDoc {
                        session_id,
                        listing_dir: dir.clone(),
                        path,
                        name: name.clone(),
                        text,
                    }));
                }
                Err(Error::Cancelled) => {}
                Err(err) => show_error(shell, err.to_string()),
            }
        },
    );
}

fn open_selected(
    mut shell: Shell,
    session_id: &str,
    entry: Option<DirEntry>,
    is_local: bool,
    opener: Opener,
) {
    let Some(entry) = entry else { return };
    if entry.is_dir || shell.opening.read().is_some() {
        return;
    }
    if is_local {
        if let Err(err) = platform::open(&opener, std::path::Path::new(&entry.path)) {
            show_error(shell, err);
        }
        return;
    }
    let name = xsftp_core::paths::sanitize_file_name(&entry.name);
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_nanos().to_string())
        .unwrap_or_else(|_| "open".into());
    let dest = core().data_dir.join("open").join(unique).join(&name);
    let job = OpenJob {
        name: entry.name.clone(),
        progress: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        total: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        cancel: tokio_util::sync::CancellationToken::new(),
    };
    shell.opening.set(Some(job.clone()));
    let progress = std::sync::Arc::clone(&job.progress);
    let total = std::sync::Arc::clone(&job.total);
    let cancel = job.cancel.clone();
    let remote = entry.path.clone();
    let session_id = session_id.to_string();
    spawn_core(
        async move {
            if let Some(parent) = dest.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            core()
                .download_open(&session_id, &remote, &dest, &progress, &total, &cancel)
                .await
                .map(|_| dest)
        },
        move |result| {
            shell.opening.set(None);
            match result {
                Ok(path) => {
                    if let Err(err) = platform::open(&opener, &path) {
                        show_error(shell, err);
                    }
                }
                Err(Error::Cancelled) => {}
                Err(err) => show_error(shell, err.to_string()),
            }
        },
    );
}
