use crate::i18n::{tf, tr};
use xsftp_core::{
    MoveDirection, NewSession, Session, AUTH_PASSWORD, AUTH_PRIVATE_KEY, PROTOCOL_FTP,
    PROTOCOL_SFTP,
};
use zgui::prelude::*;
use zgui_ui::prelude::*;
use zgui_ui_icons::{
    prelude::*,
    set::{arrow::ARROW_LEFT, ui::ELLIPSIS},
};

use super::{
    dialogs::{copy_text, finish_copy, CheckRowProps},
    state::Workbench,
};
use crate::platform;

#[derive(Clone)]
enum Page {
    List,
    Add,
    Edit(Session),
    Delete(Session),
}

#[component]
pub fn Sessions() -> impl IntoView {
    let app = Workbench::current();
    let page = RwSignal::new_local(Page::List);
    let search = RwSignal::new_local(String::new());
    let open = app.session_dialog;
    let pending_terminal = StoredValue::new_local(None::<(u32, Session)>);
    let terminal = UnsyncCallback::new(move |session: Session| {
        pending_terminal.set_value(Some((app.focused.get_untracked(), session)));
        open.set(false);
    });
    super::track(move || {
        if !open.get() {
            page.set(Page::List);
            search.set(String::new());
        }
    });
    view! {
        Dialog(open = open) {
            DialogContent(class = "session-dialog", dismiss_on_outside_press = false) {
                {move || match page.get() {
                    Page::List => AnyView::new(view! { SessionList(page = page, filter = search, terminal = terminal) }),
                    Page::Add => AnyView::new(view! { SessionForm(page = page) }),
                    Page::Edit(session) => AnyView::new(view! { SessionForm(page = page, session = session) }),
                    Page::Delete(session) => AnyView::new(view! { DeleteSession(page = page, session = session) }),
                }}
                OpenPendingTerminal(request = pending_terminal)
            }
        }
    }
}

#[component]
fn OpenPendingTerminal(
    request: StoredValue<Option<(u32, Session)>, LocalStorage>,
) -> impl IntoView {
    let app = Workbench::current();
    on_cleanup_local(move || {
        if let Some((pane, session)) = request.try_update_value(Option::take).flatten() {
            // Let the dialog release its focus trap before mounting the terminal.
            app.scope(async move {
                tokio::task::yield_now().await;
                app.open_terminal(pane, &session, session.home_dir.clone(), None);
            });
        }
    });
}

#[component]
fn SessionList(
    page: RwSignal<Page, LocalStorage>,
    filter: RwSignal<String, LocalStorage>,
    terminal: UnsyncCallback<Session>,
) -> impl IntoView {
    let app = Workbench::current();
    let matches = Memo::new(move |_| {
        let filter = filter.with(|value| value.trim().to_lowercase());
        app.app.sessions.with(|sessions| {
            sessions
                .iter()
                .filter(|session| {
                    filter.is_empty()
                        || format!(
                            "{} {}",
                            crate::i18n::session_name(session),
                            session.endpoint()
                        )
                        .to_lowercase()
                        .contains(&filter)
                })
                .map(|session| session.id.clone())
                .collect::<Vec<_>>()
        })
    });
    let count = Signal::derive_local(move || matches.with(Vec::len));
    let search_ref = NodeRef::new();
    spawn_local(async move {
        tokio::time::sleep(std::time::Duration::from_millis(24)).await;
        search_ref.focus();
    });
    view! {
        column(class = "session-page") {
            DialogHeader {
                DialogTitle { {tr("Session manager")} }
                DialogDescription { {tr("Open files or terminals in the current pane. Save frequently used connections here.")} }
            }
            row(class = "session-search") {
                Input(value = filter, node_ref = search_ref, placeholder = {tr("Search by name or address; Enter opens the first result")}, label = {tr("Search sessions")}, class = "address",
                    on:key_down = move |event| {
                        if event.key.as_str() == Some("Enter") {
                            let first = matches.with_untracked(|ids| ids.first().cloned());
                            if let Some(session) = first.and_then(|id| app.app.session(&id)) {
                                app.open_browser(
                                    app.focused.get_untracked(),
                                    &session,
                                    session.home_dir.clone(),
                                );
                                app.session_dialog.set(false);
                                event.prevent_default();
                            }
                        }
                    }
                )
                Button(size = ButtonSize::Sm, on:click = move |_| page.set(Page::Add)) { {tr("New session")} }
            }
            if move || count.get() == 0 {
                text(class = "muted empty-note") { {tr("No matching sessions")} }
            } else {
                VirtualList(count = count, row_size = 62.0, label = {tr("Saved sessions")}, class = "session-list",
                    row = move |index: usize| {
                        let session = move || matches.with(|matches| matches.get(index).and_then(|id| {
                            app.app.sessions.with(|sessions| sessions.iter().find(|session| &session.id == id).cloned())
                        }));
                        view! { {move || session().map(|session| AnyView::new(view! { SessionRow(session = session, page = page, terminal = terminal) })).unwrap_or_else(|| AnyView::new(()))} }
                    }
                )
            }
        }
    }
}

#[component]
fn SessionRow(
    session: Session,
    page: RwSignal<Page, LocalStorage>,
    terminal: UnsyncCallback<Session>,
) -> impl IntoView {
    let app = Workbench::current();
    let local = session.is_local();
    let ssh = session.protocol == PROTOCOL_SFTP;
    let no_address = session.host_port().is_none();
    let no_username = session.username.as_deref().is_none_or(|user| user.trim().is_empty());
    let no_password = !session.has_saved_password();
    let name = crate::i18n::session_name(&session).to_owned();
    let detail = if local {
        session.home_dir.clone()
    } else {
        format!(
            "{}  ·  {}",
            session.protocol.to_uppercase(),
            session.endpoint()
        )
    };
    let stored = StoredValue::new_local(session);
    let open_browser = move || {
        stored.with_value(|session| {
            app.open_browser(
                app.focused.get_untracked(),
                session,
                session.home_dir.clone(),
            );
            app.session_dialog.set(false);
        })
    };
    let step = move |direction: MoveDirection| {
        let core = app.core();
        let id = stored.with_value(|session| session.id.clone());
        app.run(
            async move { core.move_session(&id, direction).await },
            move |_| app.refresh_sessions(),
        );
    };
    view! {
        row(class = "session-row") {
            box(class = "session-badge") { {if local { "PC" } else if ssh { "SSH" } else { "FTP" }} }
            column(class = "session-description", on:double_click = move |_| open_browser()) {
                text(class = "session-name") { {name} }
                text(class = "muted session-endpoint") { {detail} }
            }
            Button(size = ButtonSize::Sm, variant = ButtonVariant::Outline, on:click = move |_| open_browser()) { {tr("Open files")} }
            if move || local || ssh {
                Button(size = ButtonSize::Sm, variant = ButtonVariant::Ghost,
                    on:click = move |_| terminal.run(stored.get_value())
                ) { {tr("Terminal")} }
            }
            DropdownMenu {
                DropdownMenuTrigger(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, a11y:label = {tr("Session actions")}) {
                    Icon(icon = ELLIPSIS, size = IconSize::Sm)
                }
                DropdownMenuContent {
                    MenuItem(on_select = UnsyncCallback::new(move |()| page.set(Page::Edit(stored.get_value())))) { {tr("Edit")} }
                    if move || !local {
                        MenuSeparator()
                        MenuItem(disabled = no_address, on_select = UnsyncCallback::new(move |()| {
                            if let Some(address) = stored.with_value(Session::host_port) {
                                copy_text(app, address);
                            }
                        })) { {tr("Copy IP:port")} }
                        MenuItem(disabled = no_username, on_select = UnsyncCallback::new(move |()| {
                            if let Some(username) = stored.with_value(|session| session.username.clone()) {
                                copy_text(app, username);
                            }
                        })) { {tr("Copy username")} }
                        MenuItem(disabled = no_password, on_select = UnsyncCallback::new(move |()| {
                            let request = stored.with_value(|session| platform::clipboard::write_password(&app.core().secrets, session));
                            finish_copy(app, request);
                        })) { {tr("Copy password")} }
                        MenuSeparator()
                        MenuItem(on_select = UnsyncCallback::new(move |()| step(MoveDirection::Up))) { {tr("Move up")} }
                        MenuItem(on_select = UnsyncCallback::new(move |()| step(MoveDirection::Down))) { {tr("Move down")} }
                        MenuSeparator()
                        MenuItem(on_select = UnsyncCallback::new(move |()| page.set(Page::Delete(stored.get_value())))) { {tr("Delete session…")} }
                    }
                }
            }
        }
    }
}

#[component]
fn Back(page: RwSignal<Page, LocalStorage>) -> impl IntoView {
    view! {
        Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, a11y:label = {tr("Back to sessions")},
            attr:title = {tr("Back to sessions")}, on:click = move |_| page.set(Page::List)
        ) { Icon(icon = ARROW_LEFT, size = IconSize::Sm) }
    }
}

#[component]
fn SessionForm(
    page: RwSignal<Page, LocalStorage>,
    #[prop(optional)] session: Option<Session>,
) -> impl IntoView {
    let app = Workbench::current();
    let exists = session.is_some();
    let local = session.as_ref().is_some_and(Session::is_local);
    let id = StoredValue::new_local(session.as_ref().map(|session| session.id.clone()));
    let name = RwSignal::new_local(
        session
            .as_ref()
            .map(|session| session.name.clone())
            .unwrap_or_default(),
    );
    let protocol = RwSignal::new_local(
        session
            .as_ref()
            .map(|session| session.protocol.clone())
            .unwrap_or_else(|| PROTOCOL_SFTP.into()),
    );
    let host = RwSignal::new_local(
        session
            .as_ref()
            .and_then(|session| session.host.clone())
            .unwrap_or_default(),
    );
    let port = RwSignal::new_local(
        session
            .as_ref()
            .and_then(|session| session.port.map(|port| port.to_string()))
            .unwrap_or_default(),
    );
    let user = RwSignal::new_local(
        session
            .as_ref()
            .and_then(|session| session.username.clone())
            .unwrap_or_default(),
    );
    let auth = RwSignal::new_local(
        session
            .as_ref()
            .map(|session| session.auth_kind.clone())
            .unwrap_or_else(|| AUTH_PASSWORD.into()),
    );
    let key = RwSignal::new_local(
        session
            .as_ref()
            .and_then(|session| session.key_path.clone())
            .unwrap_or_default(),
    );
    let secret = RwSignal::new_local(String::new());
    let home = RwSignal::new_local(
        session
            .as_ref()
            .map(|session| session.home_dir.clone())
            .unwrap_or_else(|| "~".into()),
    );
    let passive = RwSignal::new_local(session.as_ref().is_none_or(|session| session.ftp_passive));
    let tls = RwSignal::new_local(
        session
            .as_ref()
            .is_some_and(|session| session.ftp_explicit_tls),
    );
    let saved = session
        .as_ref()
        .is_some_and(|session| session.keyring_id.is_some() || session.secret_blob.is_some());
    let busy = RwSignal::new_local(false);
    let error = RwSignal::new_local(String::new());

    let submit = move || {
        if busy.get_untracked() {
            return;
        }
        let prt = port.get_untracked();
        let port = if !local && !prt.trim().is_empty() {
            match prt.trim().parse::<u16>() {
                Ok(port) if port > 0 => Some(port),
                _ => {
                    error.set({ tr("Port must be between 1 and 65535") }.into());
                    return;
                }
            }
        } else {
            None
        };
        let nonempty = |s: String| {
            let s = s.trim();
            (!s.is_empty()).then(|| s.to_owned())
        };
        let secret_value = secret.get_untracked();
        let protocol = protocol.get_untracked();
        let use_password = protocol == PROTOCOL_FTP || auth.get_untracked() != AUTH_PRIVATE_KEY;
        if !local && use_password && secret_value.is_empty() && !saved {
            error.set({ tr("Enter a password") }.into());
            return;
        }
        let new = NewSession {
            name: name.get_untracked().trim().into(),
            protocol: protocol.clone(),
            host: nonempty(host.get_untracked()),
            port,
            username: nonempty(user.get_untracked()),
            auth_kind: if protocol == PROTOCOL_FTP {
                AUTH_PASSWORD.into()
            } else {
                auth.get_untracked()
            },
            key_path: if protocol == PROTOCOL_FTP {
                None
            } else {
                nonempty(key.get_untracked())
            },
            secret: (!secret_value.is_empty()).then_some(secret_value),
            ftp_passive: passive.get_untracked(),
            ftp_explicit_tls: tls.get_untracked(),
            home_dir: home.get_untracked().trim().into(),
        };
        let core = app.core();
        let id = id.get_value();
        busy.set(true);
        error.set(String::new());
        spawn_local(async move {
            let result = background(async move {
                if local {
                    core.set_local_home(&new.home_dir).await?;
                } else {
                    core.save_session(id, new).await?;
                }
                core.sessions().await
            })
            .await;
            busy.set(false);
            match result {
                Ok(sessions) => {
                    app.app.sessions.set(sessions);
                    page.set(Page::List);
                    app.notice(tr("Session saved"));
                }
                Err(error_msg) => error.set(crate::i18n::message(&error_msg.to_string())),
            }
        });
    };
    let is_ftp = move || protocol.with(|protocol| protocol == PROTOCOL_FTP);
    view! {
        column(class = "session-page") {
            row(class = "dialog-navigation") {
                Back(page = page)
                DialogTitle { {if !exists { tr("New session") } else if local { tr("Local session") } else { tr("Edit session") }} }
            }
            scroll(class = "session-fields") {
                column(class = "form-stack") {
                    if move || !local {
                        text(class = "field-label") { {tr("Session name")} }
                        Input(value = name, label = {tr("Session name")}, placeholder = {tr("For example: development server")})
                        text(class = "field-label") { {tr("Protocol")} }
                        Select(value = protocol) {
                            SelectTrigger(class = "form-select") { SelectValue() }
                            SelectContent {
                                SelectItem(value = PROTOCOL_SFTP, text = "SFTP（SSH）") { "SFTP（SSH）" }
                                SelectItem(value = PROTOCOL_FTP, text = "FTP / FTPS") { "FTP / FTPS" }
                            }
                        }
                        row(class = "field-pair") {
                            column(class = "field-grow") {
                                text(class = "field-label") { {tr("Host")} }
                                Input(value = host, label = {tr("Host")}, placeholder = {tr("IP address or hostname")})
                            }
                            column(class = "field-port") {
                                text(class = "field-label") { {tr("Port")} }
                                Input(value = port, label = {tr("Port")},
                                    placeholder = {tr("Default")})
                            }
                        }
                        text(class = "field-label") { {tr("Username")} }
                        Input(value = user, label = {tr("Username")})
                        text(class = "field-label") { {tr("Authentication")} }
                        Select(value = auth) {
                            SelectTrigger(class = "form-select") { SelectValue() }
                            SelectContent {
                                SelectItem(value = AUTH_PASSWORD, text = {tr("Password")}) { {tr("Password")} }
                                if move || !is_ftp() {
                                    SelectItem(value = AUTH_PRIVATE_KEY, text = {tr("SSH private key")}) { {tr("SSH private key")} }
                                }
                            }
                        }
                        if move || !is_ftp() && auth.with(|auth| auth == AUTH_PRIVATE_KEY) {
                            text(class = "field-label") { {tr("Private key path")} }
                            row(class = "property-path") {
                                Input(value = key, label = {tr("Private key path")}, class = "address")
                                Button(size = ButtonSize::Sm, variant = ButtonVariant::Outline, on:click = move |_| {
                                    spawn_local(async move {
                                        match background(platform::pick_key_file()).await {
                                            Ok(Some(path)) => key.set(path.to_string_lossy().into_owned()),
                                            Ok(None) => {},
                                            Err(message) => error.set(message),
                                        }
                                    });
                                }) { {tr("Browse…")} }
                            }
                        }
                        text(class = "field-label") {{move || if auth.with(|auth| auth == AUTH_PRIVATE_KEY) { tr("Key passphrase (optional)") } else { tr("Password") }}}
                        Input(value = secret, label = {tr("Password or key passphrase")}, secure = true,
                            placeholder = if saved { tr("Leave blank to keep saved credentials") } else { "" })
                        if move || is_ftp() {
                            CheckRow(value = passive, label = {tr("Passive mode")})
                            CheckRow(value = tls, label = {tr("Use explicit TLS")})
                        }
                    }
                    text(class = "field-label") { {tr("Starting directory")} }
                    row(class = "property-path") {
                        Input(value = home, label = {tr("Starting directory")}, placeholder = "~", class = "address")
                        if move || local {
                            Button(size = ButtonSize::Sm, variant = ButtonVariant::Outline, on:click = move |_| {
                                spawn_local(async move {
                                    match background(platform::pick_folder(tr("Choose local starting directory"))).await {
                                        Ok(Some(path)) => home.set(path.to_string_lossy().into_owned()),
                                        Ok(None) => {},
                                        Err(message) => error.set(message),
                                    }
                                });
                            }) { {tr("Browse…")} }
                        }
                    }
                }
            }
            text(class = "error-text") {{move || error.get()}}
            DialogFooter {
                Button(variant = ButtonVariant::Outline, disabled = busy, on:click = move |_| page.set(Page::List)) { {tr("Cancel")} }
                Button(disabled = busy, on:click = move |_| submit()) { {move || if busy.get() { tr("Saving changes…") } else { tr("Save") }} }
            }
        }
    }
}

#[component]
fn DeleteSession(page: RwSignal<Page, LocalStorage>, session: Session) -> impl IntoView {
    let app = Workbench::current();
    let id = StoredValue::new_local(session.id);
    let name = session.name;
    view! {
        column(class = "form-stack") {
            row(class = "dialog-navigation") { Back(page = page) DialogTitle { {tr("Delete session")} } }
            DialogDescription { {tf("Delete “{name}” and its saved credentials?", &[("name", name.clone())])} }
            DialogFooter {
                Button(variant = ButtonVariant::Outline, on:click = move |_| page.set(Page::List)) { {tr("Cancel")} }
                Button(variant = ButtonVariant::Destructive, on:click = move |_| {
                    let core = app.core();
                    let id = id.get_value();
                    let removed = id.clone();
                    app.run(async move { core.delete_session(&id).await?; core.sessions().await }, move |sessions| {
                        app.app.sessions.set(sessions);
                        app.remove_session_tabs(&removed);
                        page.try_set(Page::List);
                    });
                }) { {tr("Delete")} }
            }
        }
    }
}
