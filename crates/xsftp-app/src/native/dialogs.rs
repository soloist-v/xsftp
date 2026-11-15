use xsftp_core::{
    archive::{self, ArchiveFormat},
    paths, DirEntry, Error, FileStat, Prompt, Reply, Session,
};
use zgui::prelude::*;
use zgui_ui::prelude::*;
use zgui_ui_icons::prelude::*;
use zgui_ui_primitives::Binding;

use super::{
    browser::COPY_ICON,
    state::{verify_host, Workbench},
};
use crate::{i18n::reply_label, platform::clipboard};

#[derive(Clone, Copy)]
pub enum FileAction {
    Mkdir,
    Create,
    Rename,
    Properties,
    Delete,
    Compress,
    Extract,
}

impl FileAction {
    fn title(self) -> &'static str {
        match self {
            Self::Mkdir => "新建文件夹",
            Self::Create => "新建文件",
            Self::Rename => "重命名",
            Self::Properties => "文件属性",
            Self::Delete => "删除所选项目",
            Self::Compress => "压缩到",
            Self::Extract => "解压到",
        }
    }
}

#[derive(Clone)]
pub struct FileDialog {
    pub action: FileAction,
    pub session: Session,
    pub directory: String,
    pub entries: Vec<DirEntry>,
}

pub fn copy_text(app: Workbench, text: String) {
    if text.is_empty() {
        return;
    }
    let request = clipboard::write_text(text);
    app.scope(async move {
        match clipboard::receive(request).await {
            Ok(()) => app.notice("已复制到剪贴板"),
            Err(error) => app.error(error),
        }
    });
}

#[component]
pub fn FileCommandDialog() -> impl IntoView {
    let app = Workbench::current();
    let opened = Signal::derive_local(move || app.command.with(Option::is_some));
    view! {
        Dialog(open = Binding::controlled(opened, move |open: bool| if !open { app.command.set(None); })) {
            DialogContent(class = "file-dialog", dismiss_on_outside_press = false) {
                {move || app.command.get().map(|command| AnyView::new(view! { FileCommand(command = command) })).unwrap_or_else(|| AnyView::new(()))}
            }
        }
    }
}

#[component]
fn FileCommand(command: FileDialog) -> impl IntoView {
    if matches!(command.action, FileAction::Properties) {
        return AnyView::new(view! { Properties(command = command) });
    }
    let app = Workbench::current();
    let action = command.action;
    let first = command.entries.first();
    let name = RwSignal::new_local(match action {
        FileAction::Rename => first.map(|entry| entry.name.clone()).unwrap_or_default(),
        FileAction::Compress => first
            .filter(|_| command.entries.len() == 1)
            .map(|entry| entry.name.clone())
            .unwrap_or_else(|| "archive".into()),
        _ => String::new(),
    });
    let destination = RwSignal::new_local(if matches!(action, FileAction::Extract) {
        let stem = first
            .and_then(|entry| archive::stem(&entry.name))
            .unwrap_or_else(|| "archive".into());
        paths::join(&command.session.protocol, &command.directory, &stem)
    } else {
        command.directory.clone()
    });
    let format = RwSignal::new_local(ArchiveFormat::TarGz.label().to_string());
    let replace = RwSignal::new_local(false);
    let location = command.directory.clone();
    let count = command.entries.len();
    let display = command
        .entries
        .iter()
        .take(5)
        .map(|item| item.name.as_str())
        .collect::<Vec<_>>()
        .join("、");
    let delete_label = StoredValue::new_local(format!(
        "将删除 {count} 个项目：{display}{}",
        if count > 5 { " 等" } else { "" }
    ));
    let data = StoredValue::new_local(command);
    let error = RwSignal::new_local(String::new());
    let busy = RwSignal::new_local(false);
    let finish = move || {
        if busy.get_untracked() {
            return;
        }
        let command = data.get_value();
        let id = command.session.id.clone();
        let core = app.core();
        let file_name = name.get_untracked();
        let dest = destination.get_untracked();
        let format = ArchiveFormat::ALL
            .into_iter()
            .find(|format_type| format_type.label() == format.get_untracked())
            .unwrap_or(ArchiveFormat::TarGz);
        let replace = replace.get_untracked();
        let hosts = app.hosts.get_value();
        error.set(String::new());
        busy.set(true);
        // Abandon the local form when it closes; queued file actions still belong to Core.
        spawn_local(async move {
            let result = background(async move {
                verify_host(&core, &hosts, || async {
                    let directory = &command.directory;
                    match action {
                        FileAction::Mkdir => {
                            let name = paths::checked_file_name(&file_name)?;
                            core.mkdir(&id, directory, name).await?;
                        }
                        FileAction::Create => core.create_file(&id, directory, &file_name).await?,
                        FileAction::Rename => {
                            core.rename(&id, &command.entries[0].path, &file_name)
                                .await?
                        }
                        FileAction::Delete => {
                            let items = command
                                .entries
                                .iter()
                                .map(|item| (item.path.clone(), item.is_dir))
                                .collect::<Vec<_>>();
                            core.delete_paths(&id, &items).await?;
                        }
                        FileAction::Compress => {
                            let names = command
                                .entries
                                .iter()
                                .map(|item| item.name.clone())
                                .collect::<Vec<_>>();
                            core.compress(&id, directory, &dest, &names, &file_name, format)
                                .await?;
                        }
                        FileAction::Extract => {
                            core.extract_sftp(&id, &command.entries[0].path, &dest, replace)
                                .await?;
                        }
                        FileAction::Properties => unreachable!(),
                    }
                    Ok(())
                })
                .await
            })
            .await;
            busy.set(false);
            match result {
                Ok(()) => {
                    app.command.set(None);
                    app.refresh_tasks();
                    if matches!(
                        action,
                        FileAction::Mkdir | FileAction::Create | FileAction::Rename
                    ) {
                        app.reload();
                    }
                }
                Err(Error::Cancelled) => error.set("已取消操作".into()),
                Err(message) => error.set(message.to_string()),
            }
        });
    };
    AnyView::new(view! {
        column(class = "form-stack") {
            DialogTitle { {action.title()} }
            DialogDescription { {location.clone()} }
            if move || matches!(action, FileAction::Mkdir | FileAction::Create | FileAction::Rename | FileAction::Compress) {
                text(class = "field-label") { "名称" }
                Input(value = name, label = "名称", disabled = busy,
                    on:key_down = move |event| if event.key.as_str() == Some("Enter") { event.prevent_default(); finish(); })
            }
            if move || matches!(action, FileAction::Delete) {
                text {{move || delete_label.get_value()}}
                text(class = "muted") { "删除操作不可撤销。" }
            }
            if move || matches!(action, FileAction::Compress | FileAction::Extract) {
                text(class = "field-label") { "保存目录" }
                Input(value = destination, label = "保存目录", disabled = busy)
            }
            if move || matches!(action, FileAction::Compress) {
                text(class = "field-label") { "格式" }
                Select(value = format) {
                    SelectTrigger(class = "form-select") { SelectValue() }
                    SelectContent {
                        for archive in || ArchiveFormat::ALL, key = |archive: &ArchiveFormat| archive.label() {
                            SelectItem(value = archive.label().to_owned(), text = archive.label()) { {archive.label()} }
                        }
                    }
                }
            }
            if move || matches!(action, FileAction::Extract) {
                CheckRow(value = replace, label = "覆盖已有文件")
            }
            text(class = "error-text") {{move || error.get()}}
            DialogFooter {
                Button(variant = ButtonVariant::Outline, disabled = busy, on:click = move |_| app.command.set(None)) { "取消" }
                Button(variant = if matches!(action, FileAction::Delete) { ButtonVariant::Destructive } else { ButtonVariant::Default },
                    disabled = busy, on:click = move |_| finish()
                ) { {move || if busy.get() { "处理中…" } else { "确定" }} }
            }
        }
    })
}

#[component]
pub fn CheckRow(
    value: RwSignal<bool, LocalStorage>,
    label: &'static str,
    #[prop(into, default = Signal::stored_local(false))] disabled: Signal<bool, LocalStorage>,
) -> impl IntoView {
    let checked = Signal::derive_local(move || {
        if value.get() {
            Checked::Yes
        } else {
            Checked::No
        }
    });
    let label_ref = NodeRef::new();
    view! {
        row(class = "check-row") {
            Checkbox(labelled_by = label_ref, disabled = disabled,
                checked = Binding::controlled(checked, move |checked| value.set(checked == Checked::Yes))
            )
            text(node_ref = label_ref, on:click = move |_| {
                if !disabled.get_untracked() {
                    value.update(|checked| *checked = !*checked);
                }
            }) { {label} }
        }
    }
}

#[component]
fn Properties(command: FileDialog) -> impl IntoView {
    let app = Workbench::current();
    let entry = command.entries[0].clone();
    let path = StoredValue::new_local(entry.path);
    let id = StoredValue::new_local(command.session.id);
    let status = RwSignal::new_local(None::<FileStat>);
    let mode = RwSignal::new_local(String::new());
    let recursive = RwSignal::new_local(false);
    let error = RwSignal::new_local(String::new());
    let saving = RwSignal::new_local(false);
    let core = app.core();
    let hosts = app.hosts.get_value();
    let (target, session) = (path.get_value(), id.get_value());
    spawn_local(async move {
        match background(async move {
            verify_host(&core, &hosts, || core.stat(&session, &target)).await
        })
        .await
        {
            Ok(stat) => {
                if let Some(bits) = stat.mode {
                    mode.set(format!("{:04o}", bits & 0o7777));
                }
                status.set(Some(stat));
            }
            Err(err) => error.set(err.to_string()),
        }
    });
    let save_mode = move || {
        let raw = mode.get_untracked();
        let Ok(bits) = u32::from_str_radix(raw.trim(), 8) else {
            error.set("请输入八进制权限，例如 0755".into());
            return;
        };
        if bits > 0o7777 {
            error.set("请输入 0000–7777 之间的权限".into());
            return;
        }
        let owner = ((bits >> 6) & 7) as u8;
        let group = ((bits >> 3) & 7) as u8;
        let other = (bits & 7) as u8;
        let (path, id) = (path.get_value(), id.get_value());
        let nested = recursive.get_untracked();
        let core = app.core();
        saving.set(true);
        spawn_local(async move {
            let result = background(async move {
                if nested {
                    core.set_permissions(
                        &id,
                        &path,
                        owner,
                        group,
                        other,
                        bits & 0o1000 != 0,
                        bits & 0o111 != 0,
                        true,
                    )
                    .await
                } else {
                    core.chmod(&id, &path, bits).await
                }
            })
            .await;
            saving.set(false);
            match result {
                Ok(()) => {
                    app.command.set(None);
                    app.notice("权限已更新");
                }
                Err(err) => error.set(err.to_string()),
            }
        });
    };
    view! {
        column(class = "form-stack") {
            DialogTitle { "文件属性" }
            DialogDescription { {entry.name.clone()} }
            row(class = "property-path") {
                text(class = "muted") { "位置" }
                Input(value = Binding::controlled(Signal::derive_local(move || path.get_value()), |_: String| {}), label = "位置", read_only = true, class = "address")
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = "复制路径", a11y:label = "复制路径",
                    on:click = move |_| copy_text(app, path.get_value())
                ) { Icon(icon = COPY_ICON, size = IconSize::Sm) }
            }
            {move || status.get().map(|stat| {
                let size = stat.size.map(crate::format::format_bytes_exact).unwrap_or_else(|| "—".into());
                let modified = stat.modified.unwrap_or_else(|| "—".into());
                let accessed = stat.accessed.unwrap_or_else(|| "—".into());
                let owner = stat.owner.unwrap_or_else(|| "—".into());
                let group = stat.group.unwrap_or_else(|| "—".into());
                AnyView::new(view! {
                    column(class = "file-properties") {
                        row { text(class = "muted") { "大小" } spacer() text { {size} } }
                        row { text(class = "muted") { "修改时间" } spacer() text { {modified} } }
                        row { text(class = "muted") { "访问时间" } spacer() text { {accessed} } }
                        row { text(class = "muted") { "所有者 / 组" } spacer() text { {format!("{owner} / {group}")} } }
                        if move || stat.mode.is_some() {
                            row(class = "property-path") {
                                text(class = "muted") { "权限" }
                                Input(value = mode, label = "八进制权限", class = "address", disabled = saving)
                                Button(variant = ButtonVariant::Outline, size = ButtonSize::Sm, disabled = saving,
                                    on:click = move |_| save_mode()
                                ) { "应用" }
                            }
                            if move || stat.is_dir { CheckRow(value = recursive, label = "同时应用到子目录和文件（执行位按文件类型处理）") }
                        }
                    }
                })
            }).unwrap_or_else(|| AnyView::new(()))}
            text(class = "error-text") {{move || error.get()}}
            DialogFooter { DialogClose(variant = ButtonVariant::Outline) { "关闭" } }
        }
    }
}

#[component]
pub fn HostDialog() -> impl IntoView {
    let app = Workbench::current();
    let opened = Signal::derive_local(move || app.host_questions.with(|queue| !queue.is_empty()));
    let answer = move |yes: bool| app.answer_host(yes);
    view! {
        Dialog(open = Binding::controlled(opened, move |open: bool| if !open { answer(false); })) {
            DialogContent(class = "file-dialog", dismiss_on_outside_press = false, dismiss_control = false) {
                DialogHeader {
                    DialogTitle { "验证 SSH 主机" }
                    DialogDescription { "请与服务器管理员提供的指纹核对一致后再继续。" }
                }
                text(class = "host-fingerprint") {{move || app.host_questions.with(|questions| questions.front().map(|question| {
                    let info = &question.info;
                    format!("{}:{}  {}\n{}", info.host, info.port, info.key_type, info.fingerprint)
                }).unwrap_or_default())}}
                DialogFooter {
                    Button(variant = ButtonVariant::Outline, on:click = move |_| answer(false)) { "拒绝" }
                    Button(on:click = move |_| answer(true)) { "信任并连接" }
                }
            }
        }
    }
}

#[component]
pub fn TaskPrompt() -> impl IntoView {
    let app = Workbench::current();
    let opened = Signal::derive_local(move || app.prompt.with(Option::is_some));
    view! {
        Dialog(open = Binding::controlled(opened, move |_: bool| {})) {
            DialogContent(class = "file-dialog", dismiss_on_outside_press = false, dismiss_on_escape = false, dismiss_control = false) {
                {move || app.prompt.get().map(|question| AnyView::new(view! { Question(question = question) })).unwrap_or_else(|| AnyView::new(()))}
            }
        }
    }
}

#[component]
fn Question(question: Prompt) -> impl IntoView {
    let app = Workbench::current();
    let batch = RwSignal::new_local(false);
    let task = StoredValue::new_local(question.task_id);
    let options = StoredValue::new_local(question.options);
    let title = StoredValue::new_local(question.title);
    let subject = StoredValue::new_local(question.subject);
    let context = StoredValue::new_local(question.context);
    let batchable = question.batchable;
    view! {
        column(class = "form-stack") {
            DialogTitle {{move || title.get_value()}}
            DialogDescription {{move || subject.get_value()}}
            text(class = "muted") {{move || context.get_value().unwrap_or_default()}}
            if move || batchable { CheckRow(value = batch, label = "应用到本批次的同类冲突") }
            DialogFooter {
                for reply in move || options.get_value(), key = |reply: &Reply| *reply as u8 {
                    Button(variant = if matches!(reply, Reply::Overwrite) { ButtonVariant::Destructive } else { ButtonVariant::Outline },
                        on:click = move |_| {
                            task.with_value(|id| app.core().answer(id, reply, batch.get_untracked()));
                            app.prompt.set(app.core().prompt());
                            app.refresh_tasks();
                        }
                    ) { {reply_label(reply)} }
                }
            }
        }
    }
}
