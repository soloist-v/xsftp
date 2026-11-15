use std::{ops::Range, sync::atomic::AtomicU64};

use tokio_util::sync::CancellationToken;
use xsftp_core::Error;
use zgui::geom::{DevicePx, Point};
use zgui::prelude::*;
use zgui_ui::prelude::*;
use zgui_ui_icons::prelude::*;

use super::{
    browser::COPY_ICON,
    icon,
    state::{verify_host, Workbench},
    AppearanceProps, STYLE,
};

mod highlight;

#[derive(Clone)]
pub struct EditRequest {
    pub session: String,
    pub path: String,
}

#[component]
pub fn EditorDialog() -> impl IntoView {
    let app = Workbench::current();
    let windows = use_windows();
    super::track(move || {
        if let Some(request) = app.edit.get() {
            app.edit.set(None);
            let label = app
                .app
                .session(&request.session)
                .map(|session| xsftp_core::paths::file_name(&session.protocol, &request.path))
                .unwrap_or_else(|| request.path.clone());
            let core = app.core();
            let hosts = app.hosts.get_value();
            windows.open(
                WindowOptions::new(format!("{label} · 文本编辑器"))
                    .with_size(980.0, 720.0)
                    .with_min_size(480.0, 320.0)
                    .with_icon(icon())
                    .with_stylesheet(STYLE),
                move || {
                    let (request, core, hosts) = (request.clone(), core.clone(), hosts.clone());
                    let name = label.clone();
                    view! { Appearance { Editor(name = name, request = request, core = core, hosts = hosts) } }
                },
            );
        }
    });
    view! {}
}

#[derive(Clone, Copy)]
struct TextDoc {
    value: RwSignal<String, LocalStorage>,
    original: RwSignal<String, LocalStorage>,
    field: NodeRef,
    clip: StoredValue<Clipboards, LocalStorage>,
    query_open: RwSignal<bool>,
    query: RwSignal<String, LocalStorage>,
    query_ref: NodeRef,
}

impl TextDoc {
    fn is_dirty(self) -> bool {
        self.value
            .with(|text| self.original.with(|original| text != original))
    }

    fn scroll_page(self, down: bool) {
        let page = self.field.scroll_position().scrollport.height.0;
        let dy = if down { page } else { -page };
        self.field.scroll_to(
            ScrollTarget::By(Point::new(DevicePx(0.0), DevicePx(dy))),
            ScrollBehavior::Instant,
        );
    }

    fn scroll_to_edge(self, end: bool) {
        let scroll = self.field.scroll_position();
        let y = if end {
            DevicePx(scroll.offset.y.0 + scroll.remaining().height.0)
        } else {
            DevicePx(0.0)
        };
        self.field.scroll_to(
            ScrollTarget::Offset(Point::new(DevicePx(0.0), y)),
            ScrollBehavior::Instant,
        );
    }

    fn range(self, source: &str) -> Range<usize> {
        let mut range = self.field.selection().unwrap_or(0..0);
        range.start = floor_boundary(source, range.start);
        range.end = floor_boundary(source, range.end).max(range.start);
        range
    }

    fn replace(self, text: &str) {
        let mut source = self.value.get_untracked();
        let range = self.range(&source);
        let cursor = range.start + text.len();
        source.replace_range(range, text);
        self.field.set_value(&source);
        self.value.set(source);
        self.field.focus();
        self.field.set_selection(cursor..cursor);
    }

    fn copy(self, cut: bool) {
        let picked = self
            .value
            .with_untracked(|text| text[self.range(text)].to_owned());
        if !picked.is_empty() {
            self.clip
                .with_value(|clip| clip.set_text(ClipboardKind::Standard, picked));
            if cut {
                self.replace("");
            }
        }
        self.field.focus();
    }

    fn paste(self) {
        self.clip.with_value(|clip| {
            clip.read_text(ClipboardKind::Standard, move |text| {
                if let Some(text) = text.filter(|_| self.value.try_get_untracked().is_some()) {
                    self.replace(&text);
                }
            })
        });
    }

    fn show_find(self) {
        self.query_open.set(true);
        spawn_local(async move {
            tokio::time::sleep(std::time::Duration::from_millis(24)).await;
            self.query_ref.focus();
        });
    }

    fn search(self, backwards: bool) -> bool {
        let needle = self.query.get_untracked();
        if needle.is_empty() {
            return false;
        }
        let found = self.value.with_untracked(|text| {
            let range = self.range(text);
            if backwards {
                text[..range.start]
                    .rfind(&needle)
                    .or_else(|| text.rfind(&needle))
            } else {
                text[range.end..]
                    .find(&needle)
                    .map(|at| at + range.end)
                    .or_else(|| text.find(&needle))
            }
        });
        if let Some(at) = found {
            self.field.set_selection(at..at + needle.len());
            self.field.focus();
        }
        found.is_some()
    }
}

fn floor_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

#[component]
fn Editor(
    name: String,
    request: EditRequest,
    core: std::sync::Arc<xsftp_core::Core>,
    hosts: super::state::HostRequests,
) -> impl IntoView {
    let window = StoredValue::new_local(use_window());
    let close = RwSignal::new_local(false);
    let text = TextDoc {
        value: RwSignal::new_local(String::new()),
        original: RwSignal::new_local(String::new()),
        field: NodeRef::new(),
        clip: StoredValue::new_local(use_clipboard()),
        query_open: RwSignal::new(false),
        query: RwSignal::new_local(String::new()),
        query_ref: NodeRef::new(),
    };
    highlight::bind(name, text.value, text.field);
    let save_message = RwSignal::new_local(String::new());
    let error = RwSignal::new_local(String::new());
    let loaded = RwSignal::new(false);
    let saving = RwSignal::new_local(false);
    let close_guard = on_close_request(move || {
        if text.is_dirty() || saving.get_untracked() {
            close.set(true);
            CloseResponse::Veto
        } else {
            CloseResponse::Close
        }
    });
    on_cleanup_local(move || drop(close_guard));

    let req = StoredValue::new_local(request.clone());
    let stored_core = StoredValue::new_local(core.clone());
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    on_cleanup_local(move || stop.cancel());
    spawn_local(async move {
        let result = background(async move {
            tokio::select! {
                _ = cancel.cancelled() => Err(Error::Cancelled),
                result = verify_host(&core, &hosts, || async { core.read_text(
                    &request.session, &request.path, &AtomicU64::new(0), &AtomicU64::new(0), &cancel,
                ).await }) => result
            }
        }).await;
        match result {
            Ok(value) => {
                text.original.set(value.clone());
                text.value.set(value);
                loaded.set(true);
                text.field.focus();
            }
            Err(error_msg) => error.set(error_msg.to_string()),
        }
    });
    let save = move |exit: bool| {
        if saving.get_untracked() || !loaded.get_untracked() {
            return;
        }
        saving.set(true);
        error.set(String::new());
        let version = text.value.get_untracked();
        let contents = version.clone();
        let file = req.get_value();
        let core = stored_core.get_value();
        spawn_local(async move {
            let result =
                background(
                    async move { core.save_text(&file.session, &file.path, &contents).await },
                )
                .await;
            saving.set(false);
            match result {
                Ok(queued) => {
                    text.original.set(version);
                    save_message.set(
                        if queued.is_some() {
                            "保存已加入传输队列"
                        } else {
                            "已保存"
                        }
                        .into(),
                    );
                    if exit && !text.is_dirty() {
                        window.with_value(WindowHandle::close);
                    }
                }
                Err(err) => error.set(err.to_string()),
            }
        });
    };
    view! {
        column(class = "editor-window") {
            row(class = "editor-toolbar") {
                text(class = "editor-path") {{move || req.with_value(|req| req.path.clone())}}
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = "复制路径", a11y:label = "复制路径",
                    on:click = move |_| req.with_value(|req| {
                        text.clip.with_value(|clip| clip.set_text(ClipboardKind::Standard, req.path.clone()));
                    })
                ) { Icon(icon = COPY_ICON, size = IconSize::Sm) }
                spacer()
                Button(variant = ButtonVariant::Ghost, size = ButtonSize::Sm, on:click = move |_| text.show_find()) { "查找" }
                Button(size = ButtonSize::Sm, disabled = Signal::derive_local(move || !loaded.get() || saving.get() || !text.is_dirty()),
                    on:click = move |_| save(false)
                ) { "保存" }
            }
            if move || text.query_open.get() {
                row(class = "editor-find") {
                    Input(value = text.query, node_ref = text.query_ref, label = "查找", placeholder = "查找（区分大小写）", class = "address",
                        on:key_down = move |event| match event.key.as_str() {
                            Some("Enter") => {
                                save_message.set(if text.search(event.modifiers.shift()) { "" } else { "没有找到匹配项" }.into());
                                event.prevent_default();
                            }
                            Some("Escape") => { text.query_open.set(false); text.field.focus(); }
                            _ => {}
                        }
                    )
                    Button(variant = ButtonVariant::Ghost, size = ButtonSize::Sm, on:click = move |_| {
                        save_message.set(if text.search(true) { "" } else { "没有找到匹配项" }.into());
                    }) { "上一个" }
                    Button(variant = ButtonVariant::Ghost, size = ButtonSize::Sm, on:click = move |_| {
                        save_message.set(if text.search(false) { "" } else { "没有找到匹配项" }.into());
                    }) { "下一个" }
                    Button(variant = ButtonVariant::Ghost, size = ButtonSize::Sm, on:click = move |_| { text.query_open.set(false); text.field.focus(); }) { "关闭" }
                }
            }
            ContextMenu {
                ContextMenuTrigger(class = "editor-field-wrap") {
                    Textarea(value = text.value, node_ref = text.field, label = "文本编辑区", class = "editor-field",
                        disabled = Signal::derive_local(move || !loaded.get()),
                        on:key_down = move |event| {
                            let key = event.key_without_modifiers.as_str().unwrap_or("");
                            if event.modifiers.control() || event.modifiers.meta() {
                                if key.eq_ignore_ascii_case("s") { save(false); event.prevent_default(); }
                                else if key.eq_ignore_ascii_case("f") { text.show_find(); event.prevent_default(); }
                                else if matches!(key, "Home" | "End") && !event.modifiers.alt() {
                                    // Keep the native editor's caret movement and selection.
                                    text.scroll_to_edge(key == "End");
                                }
                            } else if !event.modifiers.alt() && !event.modifiers.shift()
                                && matches!(key, "PageUp" | "PageDown")
                            {
                                text.scroll_page(key == "PageDown");
                                event.prevent_default();
                            }
                        }
                    )
                }
                ContextMenuContent {
                    MenuItem(on_select = UnsyncCallback::new(move |()| { text.field.focus(); text.field.select_all(); })) { "全选" }
                    MenuItem(on_select = UnsyncCallback::new(move |()| text.copy(true))) { "剪切" }
                    MenuItem(on_select = UnsyncCallback::new(move |()| text.copy(false))) { "复制" }
                    MenuItem(on_select = UnsyncCallback::new(move |()| text.paste())) { "粘贴" }
                    MenuSeparator()
                    MenuItem(on_select = UnsyncCallback::new(move |()| text.show_find())) { "查找" }
                }
            }
            text(class = "editor-status", class:error-text = move || error.with(|error| !error.is_empty())) {{move || {
                if !error.with(String::is_empty) { error.get() }
                else if !loaded.get() { "正在打开文件…".into() }
                else if saving.get() { "正在保存…".into() }
                else if text.is_dirty() { "有未保存的修改".into() }
                else { save_message.get() }
            }}}
            Dialog(open = close) {
                DialogContent(class = "file-dialog", dismiss_on_outside_press = false) {
                    DialogTitle { "关闭文本编辑器？" }
                    DialogDescription { "此文件有尚未保存的修改。" }
                    DialogFooter {
                        DialogClose(variant = ButtonVariant::Outline) { "继续编辑" }
                        Button(variant = ButtonVariant::Destructive, disabled = saving,
                            on:click = move |_| window.with_value(WindowHandle::close)) { "放弃修改" }
                        Button(disabled = saving, on:click = move |_| save(true)) { "保存并关闭" }
                    }
                }
            }
        }
    }
}
