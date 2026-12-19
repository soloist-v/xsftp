use crate::i18n::{tf, tr};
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
            Self::Mkdir => tr("New folder"),
            Self::Create => tr("New file"),
            Self::Rename => tr("Rename"),
            Self::Properties => tr("File properties"),
            Self::Delete => tr("Delete selected items"),
            Self::Compress => tr("Compress to"),
            Self::Extract => tr("Extract to"),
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
    finish_copy(app, clipboard::write_text(text));
}

pub fn finish_copy(app: Workbench, request: clipboard::Request<()>) {
    app.scope(async move {
        match clipboard::receive(request).await {
            Ok(()) => app.notice(tr("Copied to clipboard")),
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
    let extract_stem = StoredValue::new_local(
        first
            .and_then(|entry| archive::stem(&entry.name))
            .unwrap_or_else(|| "archive".into()),
    );
    let destination = RwSignal::new_local(command.directory.clone());
    let format = RwSignal::new_local(ArchiveFormat::TarGz.label().to_string());
    let create_subdir = RwSignal::new_local(false);
    let replace = RwSignal::new_local(false);
    let protocol = StoredValue::new_local(command.session.protocol.clone());
    if matches!(action, FileAction::Extract) {
        let prev = std::cell::Cell::new(false);
        super::track(move || {
            let enabled = create_subdir.get();
            if prev.replace(enabled) == enabled {
                return;
            }
            let current = destination.get_untracked();
            let stem = extract_stem.get_value();
            let updated = protocol
                .with_value(|protocol| toggle_extract_subdir(protocol, &current, &stem, enabled));
            if updated != current {
                destination.set(updated);
            }
        });
    }
    let location = command.directory.clone();
    let count = command.entries.len();
    let display = command
        .entries
        .iter()
        .take(5)
        .map(|item| item.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let delete_label = StoredValue::new_local(tf(
        "Delete {count} items: {names}{more}",
        &[
            ("count", count.to_string()),
            ("names", display),
            (
                "more",
                if count > 5 { tr(" and more") } else { "" }.to_string(),
            ),
        ],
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
                            core.extract_sftp(&id, &command.entries[0].path, dest.trim(), replace)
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
                Err(Error::Cancelled) => error.set({ tr("Operation cancelled") }.into()),
                Err(message) => error.set(crate::i18n::message(&message.to_string())),
            }
        });
    };
    AnyView::new(view! {
        column(class = "form-stack") {
            DialogTitle { {action.title()} }
            DialogDescription { {location.clone()} }
            if move || matches!(action, FileAction::Mkdir | FileAction::Create | FileAction::Rename | FileAction::Compress) {
                text(class = "field-label") { {tr("Name")} }
                Input(value = name, label = {tr("Name")}, disabled = busy,
                    on:key_down = move |event| if event.key.as_str() == Some("Enter") { event.prevent_default(); finish(); })
            }
            if move || matches!(action, FileAction::Delete) {
                text {{move || delete_label.get_value()}}
                text(class = "muted") { {tr("Deletion cannot be undone.")} }
            }
            if move || matches!(action, FileAction::Compress | FileAction::Extract) {
                text(class = "field-label") { {tr("Destination folder")} }
                Input(value = destination, label = {tr("Destination folder")}, disabled = busy,
                    on:key_down = move |event| if event.key.as_str() == Some("Enter") { event.prevent_default(); finish(); })
            }
            if move || matches!(action, FileAction::Compress) {
                text(class = "field-label") { {tr("Format")} }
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
                CheckRow(value = create_subdir, label = {tr("Create a subfolder with the same name")}, disabled = busy)
                CheckRow(value = replace, label = {tr("Overwrite existing files")}, disabled = busy)
            }
            text(class = "error-text") {{move || error.get()}}
            DialogFooter {
                Button(variant = ButtonVariant::Outline, disabled = busy, on:click = move |_| app.command.set(None)) { {tr("Cancel")} }
                Button(variant = if matches!(action, FileAction::Delete) { ButtonVariant::Destructive } else { ButtonVariant::Default },
                    disabled = busy, on:click = move |_| finish()
                ) { {move || if busy.get() { tr("Processing…") } else { tr("OK") }} }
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
    let mode_bits = RwSignal::new(0o644u32);
    let mode_text = RwSignal::new_local(String::new());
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
                    let masked = bits & 0o7777;
                    mode_bits.set(masked);
                    mode_text.set(format!("{masked:04o}"));
                }
                status.set(Some(stat));
            }
            Err(err) => error.set(crate::i18n::message(&err.to_string())),
        }
    });
    let apply_bits = move |next: u32| {
        let masked = next & 0o7777;
        mode_bits.set(masked);
        mode_text.set(format!("{masked:04o}"));
        error.set(String::new());
    };
    let toggle_bit = move |mask: u32| {
        if !saving.get_untracked() {
            apply_bits(toggle_mode_bit(mode_bits.get_untracked(), mask));
        }
    };
    let mode_binding = Binding::controlled(
        Signal::derive_local(move || mode_text.get()),
        move |next: String| {
            mode_text.set(next.clone());
            if let Some(parsed) = parse_octal_mode(&next) {
                mode_bits.set(parsed);
                error.set(String::new());
            }
        },
    );
    let save_mode = move || {
        if saving.get_untracked() {
            return;
        }
        let raw = mode_text.get_untracked();
        let Some(bits) = parse_octal_mode(&raw) else {
            error.set({ tr("Enter octal permissions from 0000 to 7777, for example 0755") }.into());
            return;
        };
        let owner = ((bits >> 6) & 7) as u8;
        let group = ((bits >> 3) & 7) as u8;
        let other = (bits & 7) as u8;
        let (path, id) = (path.get_value(), id.get_value());
        let nested = recursive.get_untracked();
        let core = app.core();
        error.set(String::new());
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
                    app.notice(tr("Permissions updated"));
                }
                Err(err) => error.set(crate::i18n::message(&err.to_string())),
            }
        });
    };
    let has_mode =
        move || status.with(|stat| stat.as_ref().is_some_and(|stat| stat.mode.is_some()));
    let perm_valid = move || parse_octal_mode(&mode_text.get()).is_some();
    view! {
        column(class = "form-stack") {
            DialogTitle { {tr("File properties")} }
            DialogDescription { {entry.name.clone()} }
            row(class = "property-path") {
                text(class = "muted") { {tr("Location")} }
                Input(value = Binding::controlled(Signal::derive_local(move || path.get_value()), |_: String| {}), label = {tr("Location")}, read_only = true, class = "address")
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = {tr("Copy path")}, a11y:label = {tr("Copy path")},
                    on:click = move |_| copy_text(app, path.get_value())
                ) { Icon(icon = COPY_ICON, size = IconSize::Sm) }
            }
            if move || status.with(Option::is_none) && error.with(String::is_empty) {
                text(class = "muted") { {tr("Reading file properties…")} }
            }
            {move || status.get().map(|stat| {
                let size = stat.size.map(crate::format::format_bytes_exact).unwrap_or_else(|| "—".into());
                let modified = stat.modified.unwrap_or_else(|| "—".into());
                let accessed = stat.accessed.unwrap_or_else(|| "—".into());
                let owner = stat.owner.unwrap_or_else(|| "—".into());
                let group = stat.group.unwrap_or_else(|| "—".into());
                let is_dir = stat.is_dir;
                let editable_mode = stat.mode.is_some();
                AnyView::new(view! {
                    column(class = "file-properties") {
                        column(class = "property-meta") {
                            row(class = "property-row") { text(class = "muted") { {tr("Size")} } spacer() text(class = "property-value") { {size} } }
                            row(class = "property-row") { text(class = "muted") { {tr("Modified")} } spacer() text(class = "property-value") { {modified} } }
                            row(class = "property-row") { text(class = "muted") { {tr("Accessed")} } spacer() text(class = "property-value") { {accessed} } }
                            row(class = "property-row") { text(class = "muted") { {tr("Owner / group")} } spacer() text(class = "property-value") { {format!("{owner} / {group}")} } }
                        }
                        if move || editable_mode {
                            column(class = "perm-card") {
                                row(class = "perm-header") {
                                    text(class = "field-label") { {tr("File permissions")} }
                                    spacer()
                                    text(class = "perm-symbolic") {{move || format_symbolic_mode(mode_bits.get())}}
                                    Input(value = mode_binding.clone(), label = {tr("Octal permissions")}, class = "perm-octal", disabled = saving,
                                        on:key_down = move |event| if event.key.as_str() == Some("Enter") { event.prevent_default(); save_mode(); }
                                    )
                                }
                                column(class = "perm-matrix") {
                                    row(class = "perm-row perm-head") {
                                        text(class = "perm-role muted") { {tr("Role")} }
                                        text(class = "perm-col muted") { {tr("Read (r)")} }
                                        text(class = "perm-col muted") { {tr("Write (w)")} }
                                        text(class = "perm-col muted") { {tr("Execute (x)")} }
                                    }
                                    PermMatrixRow(role = {tr("Owner")}, bits = mode_bits, masks = [0o400, 0o200, 0o100], disabled = saving, on_toggle = toggle_bit)
                                    PermMatrixRow(role = {tr("Owning group")}, bits = mode_bits, masks = [0o040, 0o020, 0o010], disabled = saving, on_toggle = toggle_bit)
                                    PermMatrixRow(role = {tr("Other users")}, bits = mode_bits, masks = [0o004, 0o002, 0o001], disabled = saving, on_toggle = toggle_bit)
                                }
                                row(class = "perm-special") {
                                    text(class = "perm-role muted") { {tr("Special bits")} }
                                    PermBitCheck(label = "SUID", bits = mode_bits, mask = 0o4000, disabled = saving, on_toggle = toggle_bit)
                                    PermBitCheck(label = "SGID", bits = mode_bits, mask = 0o2000, disabled = saving, on_toggle = toggle_bit)
                                    PermBitCheck(label = "Sticky", bits = mode_bits, mask = 0o1000, disabled = saving, on_toggle = toggle_bit)
                                }
                                row(class = "perm-presets") {
                                    text(class = "muted") { {tr("Common presets")} }
                                    PermPresetButton(label = "0644", hint = {tr("Regular file")}, value = 0o644, bits = mode_bits, disabled = saving, on_apply = apply_bits)
                                    PermPresetButton(label = "0755", hint = {tr("Directory / executable")}, value = 0o755, bits = mode_bits, disabled = saving, on_apply = apply_bits)
                                    PermPresetButton(label = "0600", hint = {tr("Owner only: read and write")}, value = 0o600, bits = mode_bits, disabled = saving, on_apply = apply_bits)
                                    PermPresetButton(label = "0700", hint = {tr("Owner only: full access")}, value = 0o700, bits = mode_bits, disabled = saving, on_apply = apply_bits)
                                }
                            }
                            if move || is_dir {
                                CheckRow(value = recursive, label = {tr("Apply to subfolders and files (execute bits depend on file type)")}, disabled = saving)
                            }
                        }
                    }
                })
            }).unwrap_or_else(|| AnyView::new(()))}
            text(class = "error-text") {{move || error.get()}}
            DialogFooter {
                DialogClose(variant = ButtonVariant::Outline, disabled = saving) { {tr("Close")} }
                if move || has_mode() {
                    Button(disabled = Signal::derive_local(move || saving.get() || !perm_valid()),
                        on:click = move |_| save_mode()
                    ) { {move || if saving.get() { tr("Applying…") } else { tr("Apply permissions") }} }
                }
            }
        }
    }
}

#[component]
fn PermMatrixRow<F: Fn(u32) + Copy + 'static>(
    role: &'static str,
    bits: RwSignal<u32>,
    masks: [u32; 3],
    disabled: RwSignal<bool, LocalStorage>,
    on_toggle: F,
) -> impl IntoView {
    let [read, write, exec] = masks;
    view! {
        row(class = "perm-row") {
            text(class = "perm-role") { {role} }
            PermCell(bits = bits, mask = read, disabled = disabled, on_toggle = on_toggle)
            PermCell(bits = bits, mask = write, disabled = disabled, on_toggle = on_toggle)
            PermCell(bits = bits, mask = exec, disabled = disabled, on_toggle = on_toggle)
        }
    }
}

#[component]
fn PermCell<F: Fn(u32) + Copy + 'static>(
    bits: RwSignal<u32>,
    mask: u32,
    disabled: RwSignal<bool, LocalStorage>,
    on_toggle: F,
) -> impl IntoView {
    view! {
        row(class = "perm-col") {
            Checkbox(
                disabled = disabled,
                checked = Binding::controlled(
                    Signal::derive_local(move || if bits.get() & mask != 0 { Checked::Yes } else { Checked::No }),
                    move |_| on_toggle(mask),
                )
            )
        }
    }
}

#[component]
fn PermBitCheck<F: Fn(u32) + Copy + 'static>(
    label: &'static str,
    bits: RwSignal<u32>,
    mask: u32,
    disabled: RwSignal<bool, LocalStorage>,
    on_toggle: F,
) -> impl IntoView {
    let label_ref = NodeRef::new();
    view! {
        row(class = "perm-special-item") {
            Checkbox(
                labelled_by = label_ref,
                disabled = disabled,
                checked = Binding::controlled(
                    Signal::derive_local(move || if bits.get() & mask != 0 { Checked::Yes } else { Checked::No }),
                    move |_| on_toggle(mask),
                )
            )
            text(node_ref = label_ref, class = "muted", on:click = move |_| on_toggle(mask)) { {label} }
        }
    }
}

#[component]
fn PermPresetButton<F: Fn(u32) + Copy + 'static>(
    label: &'static str,
    hint: &'static str,
    value: u32,
    bits: RwSignal<u32>,
    disabled: RwSignal<bool, LocalStorage>,
    on_apply: F,
) -> impl IntoView {
    view! {
        Button(size = ButtonSize::Sm,
            variant = ButtonVariant::Outline,
            class = "perm-preset",
            class:active = move || bits.get() == value,
            attr:title = hint,
            disabled = disabled,
            on:click = move |_| on_apply(value)
        ) { {label} }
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
                    DialogTitle { {tr("Verify SSH host")} }
                    DialogDescription { {tr("Verify this fingerprint with your server administrator before continuing.")} }
                }
                text(class = "host-fingerprint") {{move || app.host_questions.with(|questions| questions.front().map(|question| {
                    let info = &question.info;
                    format!("{}:{}  {}\n{}", info.host, info.port, info.key_type, info.fingerprint)
                }).unwrap_or_default())}}
                DialogFooter {
                    Button(variant = ButtonVariant::Outline, on:click = move |_| answer(false)) { {tr("Reject")} }
                    Button(on:click = move |_| answer(true)) { {tr("Trust and connect")} }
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
    let title = StoredValue::new_local(crate::i18n::message(&question.title));
    let subject = StoredValue::new_local(question.subject);
    let context = StoredValue::new_local(
        question
            .context
            .map(|context| crate::i18n::prompt_context(&context)),
    );
    let batchable = question.batchable;
    view! {
        column(class = "form-stack") {
            DialogTitle {{move || title.get_value()}}
            DialogDescription {{move || subject.get_value()}}
            text(class = "muted") {{move || context.get_value().unwrap_or_default()}}
            if move || batchable { CheckRow(value = batch, label = {tr("Apply to similar conflicts in this batch")}) }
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

fn parse_octal_mode(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 4 {
        return None;
    }
    let bits = u32::from_str_radix(trimmed, 8).ok()?;
    (bits <= 0o7777).then_some(bits)
}

fn toggle_mode_bit(bits: u32, mask: u32) -> u32 {
    (bits ^ mask) & 0o7777
}

fn format_symbolic_mode(bits: u32) -> String {
    let mut out = String::with_capacity(9);
    let specs = [
        (0o400, 0o200, 0o100, 0o4000, 's', 'S'),
        (0o040, 0o020, 0o010, 0o2000, 's', 'S'),
        (0o004, 0o002, 0o001, 0o1000, 't', 'T'),
    ];
    for (r, w, x, special, lower, upper) in specs {
        out.push(if bits & r != 0 { 'r' } else { '-' });
        out.push(if bits & w != 0 { 'w' } else { '-' });
        let has_x = bits & x != 0;
        let has_special = bits & special != 0;
        out.push(match (has_x, has_special) {
            (true, true) => lower,
            (false, true) => upper,
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    out
}

fn toggle_extract_subdir(protocol: &str, current: &str, stem: &str, enabled: bool) -> String {
    let trimmed = current.trim();
    if trimmed.is_empty() {
        return current.to_string();
    }
    let has_stem = paths::file_name(protocol, trimmed) == stem;
    if enabled {
        if has_stem {
            trimmed.to_string()
        } else {
            paths::join(protocol, trimmed, stem)
        }
    } else if has_stem {
        paths::parent(protocol, trimmed).unwrap_or_else(|| trimmed.to_string())
    } else {
        current.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::{format_symbolic_mode, parse_octal_mode, toggle_extract_subdir, toggle_mode_bit};

    #[test]
    fn toggle_extract_subdir_updates_destination_in_place() {
        assert_eq!(
            toggle_extract_subdir("sftp", "/data", "app", true),
            "/data/app"
        );
        assert_eq!(
            toggle_extract_subdir("sftp", "/data/app", "app", true),
            "/data/app"
        );
        assert_eq!(
            toggle_extract_subdir("sftp", "/data/app", "app", false),
            "/data"
        );
        assert_eq!(toggle_extract_subdir("sftp", "/app", "app", false), "/");
        assert_eq!(toggle_extract_subdir("sftp", "~/app", "app", false), "~");
        assert_eq!(
            toggle_extract_subdir("sftp", "/data/custom", "app", false),
            "/data/custom"
        );
        assert_eq!(toggle_extract_subdir("sftp", "   ", "app", true), "   ");
    }

    #[test]
    fn permissions_parse_toggle_and_format_symbolic() {
        assert_eq!(parse_octal_mode("755"), Some(0o755));
        assert_eq!(parse_octal_mode("0644"), Some(0o644));
        assert_eq!(parse_octal_mode("4755"), Some(0o4755));
        assert_eq!(parse_octal_mode("888"), None);
        assert_eq!(parse_octal_mode("07555"), None);
        assert_eq!(parse_octal_mode(""), None);

        assert_eq!(toggle_mode_bit(0o644, 0o111), 0o755);
        assert_eq!(toggle_mode_bit(0o755, 0o020), 0o775);

        assert_eq!(format_symbolic_mode(0o644), "rw-r--r--");
        assert_eq!(format_symbolic_mode(0o755), "rwxr-xr-x");
        assert_eq!(format_symbolic_mode(0o4755), "rwsr-xr-x");
        assert_eq!(format_symbolic_mode(0o4644), "rwSr--r--");
        assert_eq!(format_symbolic_mode(0o1777), "rwxrwxrwt");
        assert_eq!(format_symbolic_mode(0o1666), "rw-rw-rwT");
    }
}
