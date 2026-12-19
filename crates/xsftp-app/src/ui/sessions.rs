use dioxus::prelude::*;
use xsftp_core::{
    MoveDirection, NewSession, Session, AUTH_PASSWORD, AUTH_PRIVATE_KEY, LOCAL_SESSION_ID, PROTOCOL_FTP, PROTOCOL_SFTP, TAB_BROWSER,
};

use super::select::{Choice, Select};
use super::state::{copy_text, finish_copy, set_alive, show_error, spawn_core, Shell};
use super::terminal::open_terminal;
use crate::i18n::{t, tr};
use crate::platform;
use crate::runtime::core;

#[derive(Clone)]
enum Page {
    List,
    New,
    Edit(Session),
}

#[component]
pub fn SessionManager() -> Element {
    let shell = use_context::<Shell>();
    let mut page = use_signal(|| Page::List);
    let saving = use_signal(|| false);
    let listing = matches!(*page.read(), Page::List);
    let title = match &*page.read() {
        Page::List => t("sessions.title"),
        Page::New => t("sessions.new_title"),
        Page::Edit(session) if session.id == LOCAL_SESSION_ID => t("sessions.edit_local_title"),
        Page::Edit(_) => t("sessions.edit_title"),
    };

    rsx! {
        div { class: "overlay session-overlay",
            onkeydown: move |event| {
                if event.key() == Key::Escape {
                    event.stop_propagation();
                    event.prevent_default();
                    if saving() { return; }
                    if matches!(*page.peek(), Page::List) { close_manager(shell); }
                    else { page.set(Page::List); }
                }
            },
            div {
                id: "session-manager",
                class: "dialog session-manager",
                role: "dialog",
                "aria-modal": "true",
                "aria-labelledby": "session-manager-title",
                onmounted: move |_| { let _ = dioxus::document::eval(include_str!("sessions.js")); },
                header { class: "session-header",
                    if !listing {
                        button {
                            id: "session-back", class: "menu-btn session-back", disabled: saving(),
                            title: t("sessions.back"),
                            "aria-label": t("sessions.back"),
                            onclick: move |_| page.set(Page::List),
                            svg {
                                width: "16", height: "16", view_box: "0 0 20 20",
                                fill: "none", stroke: "currentColor", stroke_width: "1.5",
                                stroke_linecap: "round", stroke_linejoin: "round",
                                "aria-hidden": "true",
                                path { d: "M16 10H4M9 5l-5 5 5 5" }
                            }
                        }
                    }
                    h2 { id: "session-manager-title", "{title}" }
                    if listing {
                        button {
                            id: "session-new", class: "primary",
                            "aria-label": t("sessions.new"),
                            onclick: move |_| page.set(Page::New),
                            onmounted: move |_| focus_control("session-new"),
                            {t("sessions.new")}
                        }
                    }
                    button {
                        id: "session-close", class: "menu-btn session-close", disabled: saving(),
                        title: t("sessions.close"), "aria-label": t("sessions.close"),
                        onclick: move |_| close_manager(shell),
                        "×"
                    }
                }
                // The list keeps its scroll position while an editor page is open.
                div { class: "session-list", hidden: !listing,
                    SessionList {
                        on_edit: move |session| page.set(Page::Edit(session)),
                    }
                }
                match page() {
                    Page::List => rsx! {},
                    Page::New => rsx! { SessionEditor { key: "{title}", session: None, saving, on_back: move |_| page.set(Page::List) } },
                    Page::Edit(session) => rsx! { SessionEditor { key: "{session.id}", session: Some(session), saving, on_back: move |_| page.set(Page::List) } },
                }
            }
        }
    }
}

fn focus_control(id: &str) {
    let _ = dioxus::document::eval(&format!(
        "requestAnimationFrame(() => document.getElementById('{id}')?.focus());"
    ));
}

fn close_manager(mut shell: Shell) {
    shell.session_manager.set(false);
    focus_control("sessions-trigger");
}

#[component]
fn SessionList(on_edit: EventHandler<Session>) -> Element {
    let mut shell = use_context::<Shell>();
    let sessions = shell.sessions.read().clone();
    let last = sessions.len().saturating_sub(1);
    rsx! {
        p { class: "muted session-hint", {t("sessions.local_hint")} }
        for (index, session) in sessions.into_iter().enumerate() {
            div { class: "session-item", key: "{session.id}",
                div { class: "session-info",
                    div { class: "session-name",
                        strong { "{session.name}" }
                        span { class: "session-protocol",
                            if session.id == LOCAL_SESSION_ID { {t("tab.local")} }
                            else if session.protocol == PROTOCOL_SFTP { "SSH / SFTP" }
                            else if session.ftp_explicit_tls { "FTPS" }
                            else { "FTP" }
                        }
                    }
                    div { class: "meta", "{session.endpoint()}" }
                    div { class: "meta session-home", title: "{session.home_dir}", "{session.home_dir}" }
                }
                div { class: "row-actions",
                    button {
                        "aria-label": format!("{} {}", t("sessions.open"), session.name),
                        onclick: {
                            let id = session.id.clone();
                            let home = session.home_dir.clone();
                            move |_| {
                                open_browser(shell, &id, &home);
                                shell.session_manager.set(false);
                            }
                        },
                        {t("sessions.open")}
                    }
                    if session.protocol == PROTOCOL_SFTP {
                        button {
                            "aria-label": format!("{} {}", t("sessions.terminal"), session.name),
                            onclick: {
                                let id = session.id.clone();
                                let home = xsftp_core::paths::normalize_home(&session.home_dir);
                                move |_| {
                                    open_terminal(shell, None, &id, &home, None);
                                    shell.session_manager.set(false);
                                }
                            },
                            {t("sessions.terminal")}
                        }
                    }
                    button {
                        "aria-label": format!("{} {}", t("sessions.edit"), session.name),
                        onclick: {
                            let session = session.clone();
                            move |_| on_edit.call(session.clone())
                        },
                        {t("sessions.edit")}
                    }
                    if session.id != LOCAL_SESSION_ID {
                        SessionCopyMenu { session: session.clone() }
                        button {
                            disabled: index <= 1,
                            title: t("sessions.up_tip"),
                            "aria-label": format!("{} {}", t("sessions.up"), session.name),
                            onclick: {
                                let id = session.id.clone();
                                move |_| move_session(shell, &id, MoveDirection::Up)
                            },
                            "↑"
                        }
                        button {
                            disabled: index >= last,
                            title: t("sessions.down_tip"),
                            "aria-label": format!("{} {}", t("sessions.down"), session.name),
                            onclick: {
                                let id = session.id.clone();
                                move |_| move_session(shell, &id, MoveDirection::Down)
                            },
                            "↓"
                        }
                        button {
                            class: "danger",
                            "aria-label": format!("{} {}", t("sessions.delete"), session.name),
                            onclick: {
                                let id = session.id.clone();
                                move |_| {
                                    let id = id.clone();
                                    spawn_core(async move { core().delete_session(&id).await }, move |result| {
                                        if let Err(err) = result { show_error(shell, err.to_string()); }
                                    });
                                }
                            },
                            {t("sessions.delete")}
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn SessionCopyMenu(session: Session) -> Element {
    let shell = use_context::<Shell>();
    let address = session.host_port();
    let mut choices = Vec::new();
    if address.is_some() {
        choices.push(Choice { value: "address".into(), label: tr("Copy IP:port").into() });
    }
    if session.username.as_deref().is_some_and(|user| !user.trim().is_empty()) {
        choices.push(Choice { value: "username".into(), label: tr("Copy username").into() });
    }
    if session.has_saved_password() {
        choices.push(Choice { value: "password".into(), label: tr("Copy password").into() });
    }
    rsx! {
        Select {
            value: tr("Copy").to_owned(),
            choices,
            on_change: move |field: String| match field.as_str() {
                "address" => copy_text(shell, address.clone().unwrap_or_default()),
                "username" => copy_text(shell, session.username.clone().unwrap_or_default()),
                "password" => finish_copy(shell, platform::clipboard::write_password(&core().secrets, &session)),
                _ => {}
            }
        }
    }
}

#[component]
fn SessionEditor(session: Option<Session>, mut saving: Signal<bool>, on_back: EventHandler) -> Element {
    let shell = use_context::<Shell>();
    let existing = session.as_ref();
    let editing = existing.map(|session| session.id.clone());
    let editing_local = editing.as_deref() == Some(LOCAL_SESSION_ID);
    let mut name = use_signal(|| existing.map(|session| session.name.clone()).unwrap_or_default());
    let mut protocol = use_signal(|| existing.map(|session| session.protocol.clone()).unwrap_or_else(|| PROTOCOL_SFTP.into()));
    let mut host = use_signal(|| existing.and_then(|session| session.host.clone()).unwrap_or_default());
    let mut port = use_signal(|| existing.and_then(|session| session.port).map(|port| port.to_string()).unwrap_or_else(|| if protocol() == PROTOCOL_FTP { "21".into() } else { "22".into() }));
    let mut username = use_signal(|| existing.and_then(|session| session.username.clone()).unwrap_or_default());
    let mut password = use_signal(String::new);
    let mut key_path = use_signal(|| existing.and_then(|session| session.key_path.clone()).unwrap_or_default());
    let mut passive = use_signal(|| existing.is_none_or(|session| session.ftp_passive));
    let mut ftps = use_signal(|| existing.is_some_and(|session| session.ftp_explicit_tls));
    let mut auth = use_signal(|| existing.map(|session| session.auth_kind.clone()).unwrap_or_else(|| AUTH_PASSWORD.into()));
    let mut home_dir = use_signal(|| existing.map(|session| xsftp_core::paths::normalize_home(&session.home_dir)).unwrap_or_else(|| "~".into()));
    let keep_secret = existing.is_some_and(|session| session.keyring_id.is_some() || session.secret_blob.is_some());

    rsx! {
        form {
            id: "session-form", class: "session-form",
            onmounted: move |_| focus_control(if editing_local { "session-home" } else { "session-name" }),
            onsubmit: move |event| {
                event.prevent_default();
                if saving() { return; }
                saving.set(true);
                let on_done = move |success| {
                    set_alive(saving, false);
                    if success { on_back.call(()); }
                };
                if editing_local {
                    save_local_home(shell, home_dir(), on_done);
                } else {
                    save_session(shell, editing.clone(), name(), protocol(), host(), port(), username(), password(), key_path(), auth(), passive(), ftps(), home_dir(), on_done);
                }
            },
            fieldset { class: "session-fields", disabled: saving(),
                if !editing_local {
                    label { class: "field", span { {t("sessions.name")} } input { id: "session-name", "aria-label": t("sessions.name"), value: "{name}", required: true, oninput: move |event| name.set(event.value()) } }
                    label { class: "field", span { {t("sessions.protocol")} }
                        Select {
                            value: protocol(),
                            choices: vec![
                                Choice { value: PROTOCOL_SFTP.into(), label: "SFTP".into() },
                                Choice { value: PROTOCOL_FTP.into(), label: "FTP".into() },
                            ],
                            on_change: move |next: String| {
                                if next == PROTOCOL_FTP { port.set("21".into()); }
                                if next == PROTOCOL_SFTP { port.set("22".into()); }
                                protocol.set(next);
                            },
                        }
                    }
                    label { class: "field", span { {t("sessions.host")} } input { id: "session-host", "aria-label": t("sessions.host"), value: "{host}", required: true, oninput: move |event| host.set(event.value()) } }
                    label { class: "field", span { {t("sessions.port")} } input { id: "session-port", value: "{port}", inputmode: "numeric", oninput: move |event| port.set(event.value()) } }
                    label { class: "field full-width", span { {t("sessions.username")} } input { id: "session-username", "aria-label": t("sessions.username"), value: "{username}", oninput: move |event| username.set(event.value()) } }
                }
                label { class: "field full-width", span { {t("sessions.home")} } input { id: "session-home", "aria-label": t("sessions.home"), value: "{home_dir}", placeholder: "~", oninput: move |event| home_dir.set(event.value()) } }
                p { class: "muted full-width session-hint", if editing_local { {t("sessions.home_hint_local")} } else { {t("sessions.home_hint_remote")} } }
                if !editing_local {
                    label { class: "field", span { {t("sessions.auth")} }
                        Select {
                            value: auth(),
                            choices: vec![
                                Choice { value: AUTH_PASSWORD.into(), label: t("sessions.auth_password").into() },
                                Choice { value: AUTH_PRIVATE_KEY.into(), label: t("sessions.auth_key").into() },
                            ],
                            on_change: move |next: String| auth.set(next),
                        }
                    }
                    if auth() == AUTH_PASSWORD {
                        label { class: "field", span { {t("sessions.password")} }
                            input { id: "session-password", r#type: "password", value: "{password}",
                                placeholder: if keep_secret { t("sessions.password_keep") } else { "" },
                                oninput: move |event| password.set(event.value()),
                            }
                        }
                    } else {
                        label { class: "field", span { {t("sessions.password")} }
                            input { id: "session-password", r#type: "password", value: "{password}",
                                placeholder: if keep_secret { t("sessions.password_keep") } else { "passphrase" },
                                oninput: move |event| password.set(event.value()),
                            }
                        }
                        label { class: "field full-width", span { {t("sessions.key")} }
                            div { class: "row-actions session-key",
                                input { id: "session-key", value: "{key_path}", oninput: move |event| key_path.set(event.value()) }
                                button { r#type: "button", onclick: move |_| {
                                    spawn_core(async { platform::pick_key_file().await }, move |picked| {
                                        match picked {
                                            Ok(Some(path)) => set_alive(key_path, path.display().to_string()),
                                            Ok(None) => {}
                                            Err(message) => show_error(shell, message),
                                        }
                                    });
                                }, {t("sessions.pick_key")} }
                            }
                        }
                    }
                    if protocol() == PROTOCOL_FTP {
                        div { class: "checks full-width",
                            label { input { r#type: "checkbox", checked: passive(), onchange: move |event| passive.set(event.checked()) } span { {t("sessions.passive")} } }
                            label { input { r#type: "checkbox", checked: ftps(), onchange: move |event| ftps.set(event.checked()) } span { {t("sessions.ftps")} } }
                        }
                    }
                }
            }
            footer { class: "actions session-footer",
                button { r#type: "button", disabled: saving(), onclick: move |_| on_back.call(()), {t("dialog.cancel")} }
                button { id: "session-save", class: "primary", r#type: "submit", disabled: saving(),
                    if saving() { {t("sessions.saving")} } else { {t("sessions.save")} }
                }
            }
        }
    }
}

fn save_session(
    shell: Shell,
    editing: Option<String>,
    name: String,
    protocol: String,
    host: String,
    port: String,
    username: String,
    password: String,
    key_path: String,
    auth: String,
    passive: bool,
    ftps: bool,
    home_dir: String,
    mut on_done: impl FnMut(bool) + 'static,
) {
    let secret = if password.is_empty() { None } else { Some(password) };
    let new = NewSession {
        name,
        protocol,
        host: Some(host),
        port: port.parse().ok(),
        username: Some(username),
        auth_kind: auth,
        key_path: if key_path.is_empty() { None } else { Some(key_path) },
        secret,
        ftp_passive: passive,
        ftp_explicit_tls: ftps,
        home_dir: xsftp_core::paths::normalize_home(&home_dir),
    };
    spawn_core(
        async move {
            core().save_session(editing, new).await?;
            core().sessions().await
        },
        move |result| match result {
            Ok(sessions) => { set_alive(shell.sessions, sessions); on_done(true); }
            Err(err) => { show_error(shell, err.to_string()); on_done(false); }
        },
    );
}

/// The local session can only change where it opens.
fn save_local_home(shell: Shell, home_dir: String, mut on_done: impl FnMut(bool) + 'static) {
    spawn_core(
        async move {
            core().set_local_home(&home_dir).await?;
            core().sessions().await
        },
        move |result| match result {
            Ok(sessions) => { set_alive(shell.sessions, sessions); on_done(true); }
            Err(err) => { show_error(shell, err.to_string()); on_done(false); }
        },
    );
}

fn move_session(shell: Shell, id: &str, direction: MoveDirection) {
    let id = id.to_string();
    spawn_core(async move { core().move_session(&id, direction).await }, move |result| {
        if let Err(err) = result {
            show_error(shell, err.to_string());
        }
    });
}

pub(super) fn open_browser(mut shell: Shell, session_id: &str, home_dir: &str) {
    // `~` and `~/sub` are resolved by the browser tab once it loads.
    let path = xsftp_core::paths::normalize_home(home_dir);
    let window_id = shell.window_id.read().clone();
    let pane = shell.focus.read().clone();
    shell.pane_collapsed.write().remove(&xsftp_core::pane_index(&pane));
    shell.tabs.with_mut(|tabs| {
        for tab in tabs.iter_mut() {
            if tab.pane == pane {
                tab.active = false;
            }
        }
        tabs.push(xsftp_core::TabModel {
            id: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_nanos().to_string()).unwrap_or_else(|_| "tab".into()),
            window_id,
            kind: TAB_BROWSER.into(),
            session_id: Some(session_id.to_string()),
            path: Some(path),
            sort_index: tabs.len() as i32,
            active: true,
            pane,
        });
    });
    super::state::persist_tabs(shell);
}
