use std::sync::atomic::Ordering;

use dioxus::prelude::*;
use xsftp_core::archive::ArchiveFormat;
use xsftp_core::Reply;

use super::select::{Choice, Select};
use super::state::{copy_text, reload_browsers, set_alive, show_error, spawn_core, Dialog, ReloadScope, Shell};
use crate::format::format_bytes;
use crate::i18n::{reply_label, t};
use crate::runtime::core;

const NAME_INPUT_ID: &str = "dialog-name-input";

#[component]
fn CopyLocation(value: String) -> Element {
    let shell = use_context::<Shell>();
    rsx! {
        div { class: "prop-location",
            span { title: "{value}", "{value}" }
            button {
                class: "prop-copy", r#type: "button", title: t("browser.copy_path"), "aria-label": t("browser.copy_path"),
                onclick: move |_| copy_text(shell, value.clone()),
                svg { width: "16", height: "16", view_box: "0 0 20 20", fill: "none", stroke: "currentColor", stroke_width: "1.5", "aria-hidden": "true",
                    rect { x: "7", y: "7", width: "10", height: "10", rx: "2" }
                    path { d: "M13 7V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v6a2 2 0 0 0 2 2h2" }
                }
            }
        }
    }
}

/// Puts the caret in the dialog's name field with the whole current value selected.
fn focus_and_select() {
    let _ = dioxus::document::eval(&format!(
        "requestAnimationFrame(() => {{ const el = document.getElementById('{NAME_INPUT_ID}'); if (el) {{ el.focus(); el.select(); }} }});"
    ));
}

#[component]
pub fn DialogLayer() -> Element {
    let mut shell = use_context::<Shell>();
    let Some(dialog) = shell.dialog.read().clone() else {
        return rsx! {};
    };
    match dialog {
        Dialog::Rename { session_id, path, name, dir } => rsx! {
            RenameDialog { key: "rename:{path}", session_id, path, name, dir }
        },
        Dialog::Mkdir { session_id, parent, name } => rsx! {
            MkdirDialog { key: "mkdir:{parent}", session_id, parent, name }
        },
        Dialog::NewFile { session_id, parent } => rsx! {
            NewFileDialog { key: "new-file:{parent}", session_id, parent }
        },
        Dialog::Delete { session_id, label, paths } => rsx! {
            div { class: "overlay",
                div { class: "dialog",
                    h3 { {t("dialog.delete")} }
                    p { "删除 {label}？" }
                    div { class: "actions",
                        button { onclick: move |_| shell.dialog.set(None), {t("dialog.cancel")} }
                        button { class: "danger", onclick: move |_| {
                            let session_id = session_id.clone();
                            let paths = paths.clone();
                            // Deleting is queued as tasks; the list refreshes as each one finishes.
                            shell.dialog.set(None);
                            spawn_core(async move { core().delete_paths(&session_id, &paths).await }, move |result| {
                                if let Err(err) = result {
                                    show_error(shell, err.to_string());
                                }
                            });
                        }, {t("dialog.ok")} }
                    }
                }
            }
        },
        Dialog::Compress { session_id, dir, names, archive_name, dest_dir, format } => rsx! {
            CompressDialog { key: "compress:{dir}:{archive_name}", session_id, dir, names, archive_name, dest_dir, format }
        },
        Dialog::Extract { session_id, archive_path, archive_name, dest_dir } => rsx! {
            ExtractDialog { key: "extract:{archive_path}", session_id, archive_path, archive_name, dest_dir }
        },
        Dialog::Properties { session_id, listing_dir, path, name, is_dir } => rsx! {
            PropertiesDialog { session_id, listing_dir, path, name, is_dir }
        },
    }
}

#[component]
fn RenameDialog(session_id: String, path: String, name: String, dir: String) -> Element {
    let mut shell = use_context::<Shell>();
        let mut value = use_signal(|| name);
        rsx! {
            div { class: "overlay",
                div { class: "dialog",
                    h3 { {t("dialog.rename")} }
                    input { id: NAME_INPUT_ID, value: "{value}", oninput: move |event| value.set(event.value()), onmounted: move |_| focus_and_select() }
                    div { class: "actions",
                        button { onclick: move |_| shell.dialog.set(None), {t("dialog.cancel")} }
                        button { class: "primary", onclick: move |_| {
                            let session_id = session_id.clone();
                            let path = path.clone();
                            let value = value();
                            let dir = dir.clone();
                            let listed = session_id.clone();
                            spawn_core(async move { core().rename(&session_id, &path, &value).await }, move |result| finish(shell, listed.clone(), dir.clone(), result));
                        }, {t("dialog.ok")} }
                    }
                }
            }
        }
}

#[component]
fn MkdirDialog(session_id: String, parent: String, name: String) -> Element {
    let mut shell = use_context::<Shell>();
        let mut value = use_signal(|| name);
        rsx! {
            div { class: "overlay",
                div { class: "dialog",
                    h3 { {t("dialog.mkdir")} }
                    input { id: NAME_INPUT_ID, value: "{value}", oninput: move |event| value.set(event.value()), onmounted: move |_| focus_and_select() }
                    div { class: "actions",
                        button { onclick: move |_| shell.dialog.set(None), {t("dialog.cancel")} }
                        button { class: "primary", onclick: move |_| {
                            let session_id = session_id.clone();
                            let parent = parent.clone();
                            let value = value();
                            let dir = parent.clone();
                            let listed = session_id.clone();
                            spawn_core(async move { core().mkdir(&session_id, &parent, &value).await }, move |result| finish(shell, listed.clone(), dir.clone(), result));
                        }, {t("dialog.ok")} }
                    }
                }
            }
        }
}

#[component]
fn NewFileDialog(session_id: String, parent: String) -> Element {
    let mut shell = use_context::<Shell>();
    let mut value = use_signal(String::new);
    rsx! {
        div { class: "overlay",
            div { class: "dialog",
                h3 { {t("dialog.new_file")} }
                input { id: NAME_INPUT_ID, value: "{value}", oninput: move |event| value.set(event.value()), onmounted: move |_| focus_and_select() }
                div { class: "actions",
                    button { onclick: move |_| shell.dialog.set(None), {t("dialog.cancel")} }
                    button { class: "primary", onclick: move |_| {
                        let session_id = session_id.clone();
                        let parent = parent.clone();
                        let value = value();
                        let dir = parent.clone();
                        let listed = session_id.clone();
                        spawn_core(async move { core().create_file(&session_id, &parent, &value).await }, move |result| finish(shell, listed.clone(), dir.clone(), result));
                    }, {t("dialog.ok")} }
                }
            }
        }
    }
}

#[component]
fn CompressDialog(session_id: String, dir: String, names: Vec<String>, archive_name: String, dest_dir: String, format: ArchiveFormat) -> Element {
    let mut shell = use_context::<Shell>();
        let mut name = use_signal(|| archive_name);
        let mut dest = use_signal(|| dest_dir);
        let mut kind = use_signal(|| format);
        let count = names.len();
        rsx! {
            div { class: "overlay",
                div { class: "dialog",
                    h3 { {t("dialog.compress")} }
                    p { class: "muted", "将压缩 {count} 项。本地需要 zip 或 tar，SFTP 服务器上也要有对应命令。" }
                    label { class: "field",
                        span { {t("dialog.compress_name")} }
                        input { id: NAME_INPUT_ID, value: "{name}", oninput: move |event| name.set(event.value()), onmounted: move |_| focus_and_select() }
                    }
                    label { class: "field",
                        span { {t("dialog.compress_format")} }
                        Select {
                            value: kind().id().to_string(),
                            choices: ArchiveFormat::ALL.into_iter().map(|format| Choice { value: format.id().into(), label: format.label().into() }).collect::<Vec<_>>(),
                            on_change: move |id: String| {
                                if let Some(next) = ArchiveFormat::parse(&id) {
                                    kind.set(next);
                                }
                            },
                        }
                    }
                    label { class: "field",
                        span { {t("dialog.compress_dest")} }
                        input { value: "{dest}", oninput: move |event| dest.set(event.value()) }
                    }
                    div { class: "actions",
                        button { onclick: move |_| shell.dialog.set(None), {t("dialog.cancel")} }
                        button { class: "primary", onclick: move |_| {
                            let session_id = session_id.clone();
                            let dir = dir.clone();
                            let names = names.clone();
                            let archive_name = name();
                            let dest_dir = dest();
                            let format = kind();
                            let listed = session_id.clone();
                            let reload_dir = dir.clone();
                            let saved_dir = dest_dir.clone();
                            shell.dialog.set(None);
                            spawn_core(async move {
                                core().compress(&session_id, &dir, &dest_dir, &names, &archive_name, format).await
                            }, move |result| {
                                match result {
                                    Ok(_) => reload_browsers(shell, ReloadScope::Dirs(vec![(listed.clone(), reload_dir.clone()), (listed.clone(), saved_dir.clone())])),
                                    Err(err) => show_error(shell, err.to_string()),
                                }
                            });
                        }, {t("dialog.ok")} }
                    }
                }
            }
        }
}

#[component]
fn ExtractDialog(session_id: String, archive_path: String, archive_name: String, dest_dir: String) -> Element {
    let mut shell = use_context::<Shell>();
        let mut dest = use_signal(|| dest_dir);
        let mut overwrite = use_signal(|| true);
        rsx! {
            div { class: "overlay",
                div { class: "dialog",
                    h3 { {t("dialog.extract")} }
                    p { class: "muted", "{archive_name}" }
                    p { class: "muted", "在 SFTP 服务器上解压，需要有对应的 unzip 或 tar。" }
                    label { class: "field",
                        span { {t("dialog.extract_dest")} }
                        input { value: "{dest}", oninput: move |event| dest.set(event.value()) }
                    }
                    label { class: "checks",
                        input { r#type: "checkbox", checked: overwrite(), onchange: move |event| overwrite.set(event.checked()) }
                        " {t(\"dialog.extract_overwrite\")}"
                    }
                    div { class: "actions",
                        button { onclick: move |_| shell.dialog.set(None), {t("dialog.cancel")} }
                        button { class: "primary", onclick: move |_| {
                            let session_id = session_id.clone();
                            let archive_path = archive_path.clone();
                            let dest_dir = dest();
                            let overwrite = overwrite();
                            shell.dialog.set(None);
                            spawn_core(async move {
                                core().extract_sftp(&session_id, &archive_path, &dest_dir, overwrite).await
                            }, move |result| {
                                if let Err(err) = result {
                                    show_error(shell, err.to_string());
                                }
                            });
                        }, {t("dialog.ok")} }
                    }
                }
            }
        }
}

#[component]
fn PropertiesDialog(session_id: String, listing_dir: String, path: String, name: String, is_dir: bool) -> Element {
    let mut shell = use_context::<Shell>();
    let mut started = use_signal(|| false);
    let ready = use_signal(|| false);
    let failed = use_signal(|| None::<String>);
    let mode = use_signal(|| None::<u32>);
    let mut tab = use_signal(|| "general".to_string());
    let kind_text = use_signal(|| "—".to_string());
    let location_text = use_signal(|| "—".to_string());
    let size_text = use_signal(|| "—".to_string());
    let items_text = use_signal(|| "—".to_string());
    let modified_text = use_signal(|| "—".to_string());
    let accessed_text = use_signal(|| "—".to_string());
    let mode_text = use_signal(|| "—".to_string());
    let protocol_text = use_signal(|| "—".to_string());
    let owner_name = use_signal(|| "—".to_string());
    let group_name = use_signal(|| "—".to_string());
    let mut owner = use_signal(|| 0u8);
    let mut group = use_signal(|| 0u8);
    let mut other = use_signal(|| 0u8);
    let mut sticky_on = use_signal(|| false);
    let mut executable_on = use_signal(|| false);
    let mut recursive = use_signal(|| false);
    let session_for_load = session_id.clone();
    let path_for_load = path.clone();
    use_effect(move || {
        if started() {
            return;
        }
        started.set(true);
        let session_for_load = session_for_load.clone();
        let path_for_load = path_for_load.clone();
        let session_for_count = session_for_load.clone();
        let path_for_count = path_for_load.clone();
        spawn_core(async move { core().stat(&session_for_load, &path_for_load).await }, move |result| {
            match result {
                Ok(stat) => {
                    set_alive(kind_text, if stat.is_dir { t("prop.folder").into() } else { t("prop.file").into() });
                    set_alive(
                        location_text,
                        xsftp_core::paths::parent(&stat.protocol, &stat.path).unwrap_or_else(|| stat.path.clone()),
                    );
                    set_alive(size_text, stat.size.map(format_bytes).unwrap_or_else(|| "—".into()));
                    set_alive(modified_text, stat.modified.clone().unwrap_or_else(|| "—".into()));
                    set_alive(accessed_text, stat.accessed.clone().unwrap_or_else(|| "—".into()));
                    set_alive(protocol_text, match stat.protocol.as_str() {
                        "local" => "本地".into(),
                        "sftp" => "SFTP".into(),
                        "ftp" => "FTP".into(),
                        other => other.to_string(),
                    });
                    if let Some(bits) = stat.mode {
                        let choose = |shift| {
                            let class = xsftp_core::perms::class_bits(bits, shift);
                            if stat.is_dir { class } else { xsftp_core::perms::file_choice(class) }
                        };
                        set_alive(owner, choose(6));
                        set_alive(group, choose(3));
                        set_alive(other, choose(0));
                        set_alive(sticky_on, xsftp_core::perms::sticky(bits));
                        set_alive(executable_on, xsftp_core::perms::executable(bits));
                        set_alive(mode, Some(bits));
                        set_alive(mode_text, format!("{:04o}  {}", bits & 0o7777, xsftp_core::perms::symbolic(bits, stat.is_dir)));
                    }
                    if let Some(value) = stat.owner {
                        set_alive(owner_name, value);
                    }
                    if let Some(value) = stat.group {
                        set_alive(group_name, value);
                    }
                    set_alive(ready, true);
                    if stat.is_dir {
                        let session_for_count = session_for_count.clone();
                        let path_for_count = path_for_count.clone();
                        spawn_core(async move { core().list_dir(&session_for_count, &path_for_count).await }, move |listed| {
                            if let Ok(entries) = listed {
                                set_alive(items_text, format!("{} 项", entries.len()));
                            }
                        });
                    }
                }
                Err(err) => {
                    set_alive(failed, Some(err.to_string()));
                    set_alive(ready, true);
                }
            }
        });
    });
    let can_edit = mode().is_some();
    rsx! {
        div { class: "overlay",
            div { class: "dialog",
                h3 { {t("dialog.properties")} }
                p { "{name}" }
                div { class: "dialog-tabs",
                    button {
                        class: if tab() == "general" { "current" } else { "" },
                        onclick: move |_| tab.set("general".into()),
                        {t("prop.general")}
                    }
                    button {
                        class: if tab() == "permissions" { "current" } else { "" },
                        onclick: move |_| tab.set("permissions".into()),
                        {t("prop.permissions")}
                    }
                    button {
                        class: if tab() == "details" { "current" } else { "" },
                        onclick: move |_| tab.set("details".into()),
                        {t("prop.details")}
                    }
                }
                if !ready() {
                    p { class: "muted", {t("perm.loading")} }
                } else if let Some(message) = failed() {
                    p { class: "muted", {message} }
                } else if tab() == "permissions" {
                    if !can_edit {
                        p { class: "muted", {t("perm.unavailable")} }
                    } else {
                        p { class: "perm-title", {t("perm.access")} }
                        PermRow { label: t("perm.owner"), is_dir, value: owner, on_change: move |bits| owner.set(bits) }
                        PermRow { label: t("perm.group"), is_dir, value: group, on_change: move |bits| group.set(bits) }
                        PermRow { label: t("perm.other"), is_dir, value: other, on_change: move |bits| other.set(bits) }
                        if is_dir {
                            label { class: "checks",
                                input { r#type: "checkbox", checked: sticky_on(), onchange: move |event| sticky_on.set(event.checked()) }
                                span { {t("perm.sticky")} }
                            }
                        } else {
                            label { class: "checks",
                                input { r#type: "checkbox", checked: executable_on(), onchange: move |event| executable_on.set(event.checked()) }
                                span { {t("perm.executable")} }
                            }
                        }
                        p { class: "perm-title", {t("perm.owner")} }
                        div { class: "perm-row", span { {t("perm.user")} } span { {owner_name()} } }
                        div { class: "perm-row", span { {t("perm.group_name")} } span { {group_name()} } }
                        if is_dir {
                            label { class: "checks",
                                input { r#type: "checkbox", checked: recursive(), onchange: move |event| recursive.set(event.checked()) }
                                span { {t("perm.recursive")} }
                            }
                        }
                    }
                } else if tab() == "details" {
                    div { class: "prop-grid",
                        span { class: "k", {t("prop.protocol")} }
                        span { {protocol_text()} }
                        span { class: "k", {t("perm.user")} }
                        span { {owner_name()} }
                        span { class: "k", {t("perm.group_name")} }
                        span { {group_name()} }
                        span { class: "k", {t("prop.mode")} }
                        span { {mode_text()} }
                        span { class: "k", {t("prop.location")} }
                        CopyLocation { value: path.clone() }
                    }
                } else {
                    div { class: "prop-grid",
                        span { class: "k", {t("prop.type")} }
                        span { {kind_text()} }
                        span { class: "k", {t("prop.location")} }
                        CopyLocation { value: location_text() }
                        span { class: "k", {t("prop.size")} }
                        span { {size_text()} }
                        if is_dir {
                            span { class: "k", {t("prop.items")} }
                            span { {items_text()} }
                        }
                        span { class: "k", {t("prop.modified")} }
                        span { {modified_text()} }
                        span { class: "k", {t("prop.accessed")} }
                        span { {accessed_text()} }
                    }
                }
                div { class: "actions",
                    button { onclick: move |_| shell.dialog.set(None), {t("dialog.cancel")} }
                    button {
                        class: "primary",
                        onclick: move |_| {
                            let session_for_job = session_id.clone();
                            let path_for_job = path.clone();
                            let listed = session_id.clone();
                            let dir = listing_dir.clone();
                            let owner = owner();
                            let group = group();
                            let other = other();
                            let sticky_on = sticky_on();
                            let executable_on = executable_on();
                            let recursive = recursive();
                            if !can_edit {
                                shell.dialog.set(None);
                                return;
                            }
                            spawn_core(async move {
                                core().set_permissions(&session_for_job, &path_for_job, owner, group, other, sticky_on, executable_on, recursive).await
                            }, move |result| {
                                match result {
                                    Ok(()) => {
                                        shell.dialog.set(None);
                                        reload_browsers(shell, ReloadScope::Dirs(vec![(listed.clone(), dir.clone())]));
                                    }
                                    Err(err) => show_error(shell, err.to_string()),
                                }
                            });
                        },
                        {t("dialog.ok")}
                    }
                }
            }
        }
    }
}

#[component]
fn PermRow(label: &'static str, is_dir: bool, value: Signal<u8>, on_change: EventHandler<u8>) -> Element {
    let current = value();
    let mut options = if is_dir {
        vec![
            (0u8, t("perm.none").to_string()),
            (1, t("perm.enter").to_string()),
            (5, t("perm.view_dir").to_string()),
            (7, t("perm.modify_dir").to_string()),
        ]
    } else {
        vec![
            (0u8, t("perm.none").to_string()),
            (4, t("perm.view_file").to_string()),
            (6, t("perm.modify_file").to_string()),
        ]
    };
    if !options.iter().any(|(bits, _)| *bits == current) {
        options.push((current, format!("{} ({})", t("perm.custom"), xsftp_core::perms::rwx(current))));
    }
    rsx! {
        div { class: "perm-row",
            span { {label} }
            Select {
                value: current.to_string(),
                choices: options.into_iter().map(|(bits, text)| Choice { value: bits.to_string(), label: text }).collect::<Vec<_>>(),
                on_change: move |raw: String| {
                    if let Ok(bits) = raw.parse::<u8>() {
                        on_change.call(bits);
                    }
                },
            }
        }
    }
}

fn finish(mut shell: Shell, session_id: String, dir: String, result: Result<(), xsftp_core::Error>) {
    shell.dialog.set(None);
    match result {
        Ok(()) => reload_browsers(shell, ReloadScope::Dirs(vec![(session_id, dir)])),
        Err(err) => show_error(shell, err.to_string()),
    }
}

#[component]
pub fn HostKeyDialog() -> Element {
    let shell = use_context::<Shell>();
    let mut saving = use_signal(|| false);
    // Browser and terminal prompts have independent owners. A browser finishing
    // its connection cannot replace the key a waiting terminal is asking about.
    let browser_info = shell.host_key.read().clone();
    let terminal = browser_info.is_none();
    let info = browser_info.or_else(|| shell.terminal_host_key.read().as_ref().map(|pending| pending.info.clone()));
    let Some(info) = info else {
        return rsx! {};
    };
    rsx! {
        div { class: "overlay",
            div {
                class: "dialog", role: "dialog", tabindex: "-1",
                "aria-modal": "true", "aria-label": t("dialog.host_key"),
                onmounted: move |event| async move { let _ = event.set_focus(true).await; },
                onkeydown: move |event| {
                    if event.key() == Key::Escape && !saving() {
                        event.prevent_default();
                        event.stop_propagation();
                        finish_host_key(shell, terminal, false);
                    }
                },
                h3 { {t("dialog.host_key")} }
                p { "{info.host}:{info.port}" }
                p { class: "muted", "{info.key_type}" }
                p { "{info.fingerprint}" }
                div { class: "actions",
                    button {
                        disabled: saving(), "aria-label": t("dialog.reject"),
                        onclick: move |_| finish_host_key(shell, terminal, false),
                        {t("dialog.reject")}
                    }
                    button { class: "primary", disabled: saving(), "aria-label": t("dialog.trust"), onclick: move |_| {
                        saving.set(true);
                        let info = info.clone();
                        spawn_core(async move { core().trust_host(&info).await }, move |result| {
                            set_alive(saving, false);
                            finish_host_key(shell, terminal, result.is_ok());
                            if let Err(err) = result { show_error(shell, err.to_string()); }
                            else if !terminal { reload_browsers(shell, ReloadScope::All); }
                        });
                    }, {t("dialog.trust")} }
                }
            }
        }
    }
}

fn finish_host_key(mut shell: Shell, terminal: bool, accepted: bool) {
    if terminal {
        if let Some(pending) = shell.terminal_host_key.write().take() {
            let _ = pending.reply.send(accepted);
        }
        let _ = dioxus::document::eval(
            "requestAnimationFrame(() => [...document.querySelectorAll('.terminal-tab .term-input')].find(el => el.getClientRects().length)?.focus({preventScroll: true}));"
        );
    } else {
        shell.host_key.set(None);
    }
}

/// The question a task is waiting on. Draws whatever the task asked: title,
/// subject, optional second line and the offered replies.
#[component]
pub fn PromptDialog() -> Element {
    let shell = use_context::<Shell>();
    let Some(prompt) = shell.prompt.read().clone() else {
        return rsx! {};
    };
    rsx! {
        PromptCard { key: "{prompt.task_id}", prompt }
    }
}

/// Keyed by task so the checkbox starts unticked for every new question.
#[component]
fn PromptCard(prompt: xsftp_core::Prompt) -> Element {
    let mut apply_all = use_signal(|| false);
    let task_id = prompt.task_id.clone();
    let answer = move |reply: Reply| {
        let id = task_id.clone();
        move |_| core().answer(&id, reply, apply_all())
    };
    rsx! {
        div { class: "overlay",
            div { class: "dialog",
                h3 { "{prompt.title}" }
                p { class: "path", title: "{prompt.subject}", "{prompt.subject}" }
                if let Some(context) = prompt.context.clone() {
                    p { class: "muted path", title: "{context}", "{context}" }
                }
                if prompt.batchable {
                    label { class: "checks",
                        input { r#type: "checkbox", checked: apply_all(), onchange: move |event| apply_all.set(event.checked()) }
                        " {t(\"dialog.apply_all\")}"
                    }
                }
                div { class: "actions",
                    for reply in prompt.options.iter().copied() {
                        button {
                            key: "{reply_label(reply)}",
                            class: if matches!(reply, Reply::Overwrite | Reply::Proceed) { "primary" } else { "" },
                            onclick: answer(reply),
                            {reply_label(reply)}
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn OpenOverlay() -> Element {
    let mut shell = use_context::<Shell>();
    let _ = (shell.tick)();
    let Some(job) = shell.opening.read().clone() else {
        return rsx! {};
    };
    let done = job.progress.load(Ordering::Relaxed);
    let total = job.total.load(Ordering::Relaxed);
    let ratio = if total == 0 { 0.0 } else { (done as f64 / total as f64 * 100.0).min(100.0) };
    let name = job.name.clone();
    let cancel = job.cancel.clone();
    rsx! {
        div { class: "overlay blocking",
            div { class: "dialog",
                h3 { {t("open.downloading")} }
                p { {name} }
                div { class: "bar", span { style: "width: {ratio}%" } }
                p { class: "muted", "{crate::format::format_progress(done, Some(total).filter(|value| *value > 0))}" }
                div { class: "actions",
                    button { onclick: move |_| {
                        cancel.cancel();
                        shell.opening.set(None);
                    }, {t("open.cancel")} }
                }
            }
        }
    }
}
