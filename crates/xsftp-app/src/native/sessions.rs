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

use super::{dialogs::CheckRowProps, state::Workbench};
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
                    Page::List => AnyView::new(view! { SessionList(page = page, filter = search) }),
                    Page::Add => AnyView::new(view! { SessionForm(page = page) }),
                    Page::Edit(session) => AnyView::new(view! { SessionForm(page = page, session = session) }),
                    Page::Delete(session) => AnyView::new(view! { DeleteSession(page = page, session = session) }),
                }}
            }
        }
    }
}

#[component]
fn SessionList(
    page: RwSignal<Page, LocalStorage>,
    filter: RwSignal<String, LocalStorage>,
) -> impl IntoView {
    let app = Workbench::current();
    let matches = Memo::new(move |_| {
        let filter = filter.with(|value| value.trim().to_lowercase());
        app.app.sessions.with(|sessions| {
            sessions
                .iter()
                .filter(|session| {
                    filter.is_empty()
                        || format!("{} {}", session.name, session.endpoint())
                            .to_lowercase()
                            .contains(&filter)
                })
                .map(|session| session.id.clone())
                .collect::<Vec<_>>()
        })
    });
    let count = Signal::derive_local(move || matches.with(Vec::len));
    view! {
        column(class = "session-page") {
            DialogHeader {
                DialogTitle { "会话管理" }
                DialogDescription { "在当前分栏打开文件或终端，常用连接可保存在这里。" }
            }
            row(class = "session-search") {
                Input(value = filter, placeholder = "按名称或地址搜索", label = "搜索会话", class = "address")
                Button(size = ButtonSize::Sm, on:click = move |_| page.set(Page::Add)) { "新建会话" }
            }
            VirtualList(count = count, row_size = 62.0, label = "已保存的会话", class = "session-list",
                row = move |index: usize| {
                    let session = move || matches.with(|matches| matches.get(index).and_then(|id| {
                        app.app.sessions.with(|sessions| sessions.iter().find(|session| &session.id == id).cloned())
                    }));
                    view! { {move || session().map(|session| AnyView::new(view! { SessionRow(session = session, page = page) })).unwrap_or_else(|| AnyView::new(()))} }
                }
            )
            if move || count.get() == 0 {
                text(class = "muted") { "没有找到匹配的会话" }
            }
        }
    }
}

#[component]
fn SessionRow(session: Session, page: RwSignal<Page, LocalStorage>) -> impl IntoView {
    let app = Workbench::current();
    let local = session.is_local();
    let ssh = session.protocol == PROTOCOL_SFTP;
    let name = session.name.clone();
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
            Button(size = ButtonSize::Sm, variant = ButtonVariant::Outline, on:click = move |_| open_browser()) { "打开文件" }
            if move || ssh {
                Button(size = ButtonSize::Sm, variant = ButtonVariant::Ghost,
                    on:click = move |_| stored.with_value(|session| {
                        app.open_terminal(app.focused.get_untracked(), session, session.home_dir.clone(), None);
                        app.session_dialog.set(false);
                    })
                ) { "终端" }
            }
            DropdownMenu {
                DropdownMenuTrigger(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, a11y:label = "会话操作") {
                    Icon(icon = ELLIPSIS, size = IconSize::Sm)
                }
                DropdownMenuContent {
                    MenuItem(on_select = UnsyncCallback::new(move |()| page.set(Page::Edit(stored.get_value())))) { "编辑" }
                    if move || !local {
                        MenuItem(on_select = UnsyncCallback::new(move |()| step(MoveDirection::Up))) { "上移" }
                        MenuItem(on_select = UnsyncCallback::new(move |()| step(MoveDirection::Down))) { "下移" }
                        MenuSeparator()
                        MenuItem(on_select = UnsyncCallback::new(move |()| page.set(Page::Delete(stored.get_value())))) { "删除会话…" }
                    }
                }
            }
        }
    }
}

#[component]
fn Back(page: RwSignal<Page, LocalStorage>) -> impl IntoView {
    view! {
        Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, a11y:label = "返回会话列表",
            attr:title = "返回会话列表", on:click = move |_| page.set(Page::List)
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
                    error.set("端口必须在 1–65535 之间".into());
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
            error.set("请输入密码".into());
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
                    app.notice("会话已保存");
                }
                Err(error_msg) => error.set(error_msg.to_string()),
            }
        });
    };
    let is_ftp = move || protocol.with(|protocol| protocol == PROTOCOL_FTP);
    view! {
        column(class = "session-page") {
            row(class = "dialog-navigation") {
                Back(page = page)
                DialogTitle { {if !exists { "新建会话" } else if local { "本地会话" } else { "编辑会话" }} }
            }
            scroll(class = "session-fields") {
                column(class = "form-stack") {
                    if move || !local {
                        text(class = "field-label") { "会话名称" }
                        Input(value = name, label = "会话名称", placeholder = "例如：开发服务器")
                        text(class = "field-label") { "协议" }
                        Select(value = protocol) {
                            SelectTrigger(class = "form-select") { SelectValue() }
                            SelectContent {
                                SelectItem(value = PROTOCOL_SFTP, text = "SFTP（SSH）") { "SFTP（SSH）" }
                                SelectItem(value = PROTOCOL_FTP, text = "FTP / FTPS") { "FTP / FTPS" }
                            }
                        }
                        row(class = "field-pair") {
                            column(class = "field-grow") {
                                text(class = "field-label") { "主机" }
                                Input(value = host, label = "主机", placeholder = "IP 或域名")
                            }
                            column(class = "field-port") {
                                text(class = "field-label") { "端口" }
                                Input(value = port, label = "端口",
                                    placeholder = "默认")
                            }
                        }
                        text(class = "field-label") { "用户名" }
                        Input(value = user, label = "用户名")
                        text(class = "field-label") { "身份验证" }
                        Select(value = auth) {
                            SelectTrigger(class = "form-select") { SelectValue() }
                            SelectContent {
                                SelectItem(value = AUTH_PASSWORD, text = "密码") { "密码" }
                                if move || !is_ftp() {
                                    SelectItem(value = AUTH_PRIVATE_KEY, text = "SSH 私钥") { "SSH 私钥" }
                                }
                            }
                        }
                        if move || !is_ftp() && auth.with(|auth| auth == AUTH_PRIVATE_KEY) {
                            text(class = "field-label") { "私钥路径" }
                            row(class = "property-path") {
                                Input(value = key, label = "私钥路径", class = "address")
                                Button(size = ButtonSize::Sm, variant = ButtonVariant::Outline, on:click = move |_| {
                                    spawn_local(async move {
                                        match background(platform::pick_key_file()).await {
                                            Ok(Some(path)) => key.set(path.to_string_lossy().into_owned()),
                                            Ok(None) => {},
                                            Err(message) => error.set(message),
                                        }
                                    });
                                }) { "浏览…" }
                            }
                        }
                        text(class = "field-label") {{move || if auth.with(|auth| auth == AUTH_PRIVATE_KEY) { "私钥口令（可选）" } else { "密码" }}}
                        Input(value = secret, label = "密码或私钥口令", secure = true,
                            placeholder = if saved { "留空保留已保存的凭据" } else { "" })
                        if move || is_ftp() {
                            CheckRow(value = passive, label = "被动模式")
                            CheckRow(value = tls, label = "使用显式 TLS")
                        }
                    }
                    text(class = "field-label") { "起始目录" }
                    row(class = "property-path") {
                        Input(value = home, label = "起始目录", placeholder = "~", class = "address")
                        if move || local {
                            Button(size = ButtonSize::Sm, variant = ButtonVariant::Outline, on:click = move |_| {
                                spawn_local(async move {
                                    match background(platform::pick_folder("选择本地起始目录")).await {
                                        Ok(Some(path)) => home.set(path.to_string_lossy().into_owned()),
                                        Ok(None) => {},
                                        Err(message) => error.set(message),
                                    }
                                });
                            }) { "浏览…" }
                        }
                    }
                }
            }
            text(class = "error-text") {{move || error.get()}}
            DialogFooter {
                Button(variant = ButtonVariant::Outline, disabled = busy, on:click = move |_| page.set(Page::List)) { "取消" }
                Button(disabled = busy, on:click = move |_| submit()) { {move || if busy.get() { "正在保存…" } else { "保存" }} }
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
            row(class = "dialog-navigation") { Back(page = page) DialogTitle { "删除会话" } }
            DialogDescription { {format!("要删除「{name}」及其保存的凭据吗？")} }
            DialogFooter {
                Button(variant = ButtonVariant::Outline, on:click = move |_| page.set(Page::List)) { "取消" }
                Button(variant = ButtonVariant::Destructive, on:click = move |_| {
                    let core = app.core();
                    let id = id.get_value();
                    let removed = id.clone();
                    app.run(async move { core.delete_session(&id).await?; core.sessions().await }, move |sessions| {
                        app.app.sessions.set(sessions);
                        app.remove_session_tabs(&removed);
                        page.try_set(Page::List);
                    });
                }) { "删除" }
            }
        }
    }
}
