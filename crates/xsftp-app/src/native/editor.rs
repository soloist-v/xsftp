use crate::i18n::{live, live_title, localized, tf, tr};
use std::{ops::Range, sync::atomic::AtomicU64};

use tokio_util::sync::CancellationToken;
use xsftp_core::Error;
use zgui::geom::{Css, CssPx, DevicePx, Point};
use zgui::prelude::*;
use zgui::vocab::PointerButton;
use zgui_ui::prelude::*;
use zgui_ui_icons::prelude::*;

use super::{
    browser::COPY_ICON,
    icon,
    state::{verify_host, Workbench},
    AppearanceProps, STYLE,
};

mod gutter;
mod highlight;
mod scrollbar;

use gutter::LineNumbersProps;

const EDITOR_PADDING: f32 = 12.0;
const EDITOR_LINE_HEIGHT: f32 = 20.0;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct EditRequest {
    pub session: String,
    pub path: String,
}

pub fn open(workbench: Workbench, request: EditRequest) {
    let editors = workbench.app.editors;
    if let Some(window) = editors.with_value(|open| open.get(&request).cloned()) {
        window.set_visible(true);
        window.focus();
        return;
    }

    let label = workbench
        .app
        .session(&request.session)
        .map(|session| xsftp_core::paths::file_name(&session.protocol, &request.path))
        .unwrap_or_else(|| request.path.clone());
    let core = workbench.core();
    let hosts = workbench.hosts.get_value();
    let file = request.clone();
    let window = use_windows().open(
        WindowOptions::new(tf("{name} · Text editor", &[("name", label.clone())]))
            .with_size(980.0, 720.0)
            .with_min_size(480.0, 320.0)
            .with_icon(icon())
            .with_stylesheet(STYLE),
        move || {
            let window = use_window();
            let id = window.id();
            let key = file.clone();
            // Re-register when a suspended platform rebuilds the window too.
            editors.update_value(|open| {
                open.insert(key.clone(), window);
            });
            on_cleanup_local(move || {
                editors.try_update_value(|open| {
                    if open.get(&key).is_some_and(|window| window.id() == id) {
                        open.remove(&key);
                    }
                });
            });
            let (request, core, hosts) = (file.clone(), core.clone(), hosts.clone());
            let name = label.clone();
            view! { Appearance { Editor(name = name, request = request, core = core, hosts = hosts) } }
        },
    );
    // Register pending windows immediately so a batch cannot open duplicates
    // before the event loop has created their surfaces.
    editors.update_value(|open| {
        open.insert(request, window);
    });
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
    let pointer = RwSignal::new(None::<Point<CssPx, Css>>);
    let scroll = text.field.observe_scroll();
    let scrollbar_hover = Memo::new(move |_| {
        let scroll = scroll.get();
        let Some(pointer) = pointer.get() else {
            return false;
        };
        scrollbar::hit(text.field, scroll, pointer).is_some()
    });
    highlight::bind(name.clone(), text.value, text.field);
    super::track(localized(move || {
        let title = tf("{name} · Text editor", &[("name", name.clone())]);
        window.with_value(|window| window.set_title(title));
    }));
    let save_message = RwSignal::new_local(None::<&'static str>);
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
            Err(error_msg) => error.set(crate::i18n::message(&error_msg.to_string())),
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
                    save_message.set(Some(if queued.is_some() {
                        "Save added to transfer queue"
                    } else {
                        "Saved"
                    }));
                    if exit && !text.is_dirty() {
                        window.with_value(WindowHandle::close);
                    }
                }
                Err(err) => error.set(crate::i18n::message(&err.to_string())),
            }
        });
    };
    let query_open = text.query_open;
    let query_sig = text.query;
    let value_sig = text.value;
    let cursor = RwSignal::new(0usize);
    let line_count = Memo::new(move |_| text.value.with(|source| gutter::line_count(source)));
    let sync_cursor = move || {
        let at = text.field.selection().map_or(0, |range| range.end);
        if cursor.get_untracked() != at {
            cursor.set(at);
        }
    };
    let find_counts = move || {
        let needle = query_sig.get();
        let at = cursor.get();
        value_sig.with(|source| find_match_counts(source, &needle, at))
    };
    let metrics = Memo::new(move |_| {
        let at = cursor.get();
        value_sig.with(|source| cursor_line_col(source, at))
    });
    let cursor_metrics = move || {
        let (line, col, total) = metrics.get();
        tf(
            "Line {line}, column {column} · {total} lines",
            &[
                ("line", line.to_string()),
                ("column", col.to_string()),
                ("total", total.to_string()),
            ],
        )
    };
    view! {
        column(class = "editor-window") {
            row(class = "editor-toolbar") {
                text(class = "editor-path") {{move || req.with_value(|req| req.path.clone())}}
                Button(size = ButtonSize::IconSm, variant = ButtonVariant::Ghost, attr:title = live_title("Copy path"), a11y:label = live("Copy path"),
                    on:click = move |_| req.with_value(|req| {
                        text.clip.with_value(|clip| clip.set_text(ClipboardKind::Standard, req.path.clone()));
                    })
                ) { Icon(icon = COPY_ICON, size = IconSize::Sm) }
                spacer()
                Button(variant = ButtonVariant::Ghost, size = ButtonSize::Sm, on:click = move |_| text.show_find()) { {live("Find")} }
                Button(size = ButtonSize::Sm, disabled = Signal::derive_local(move || !loaded.get() || saving.get() || !text.is_dirty()),
                    on:click = move |_| save(false)
                ) { {live("Save")} }
            }
            if move || query_open.get() {
                row(class = "editor-find") {
                    {{localized(move || view! {
                        Input(value = text.query, node_ref = text.query_ref, label = {tr("Find")}, placeholder = {tr("Find (case sensitive)")}, class = "address",
                            on:key_down = move |event| match event.key.as_str() {
                                Some("Enter") => {
                                    save_message.set((!text.search(event.modifiers.shift())).then_some("No matches found"));
                                    sync_cursor();
                                    event.prevent_default();
                                }
                                Some("Escape") => { text.query_open.set(false); text.field.focus(); }
                                _ => {}
                            }
                        )
                    })}}
                    text(class = "muted") {{move || {
                        let (current, total) = find_counts();
                        format!("{current} / {total}")
                    }}}
                    Button(variant = ButtonVariant::Ghost, size = ButtonSize::Sm, on:click = move |_| {
                        save_message.set((!text.search(true)).then_some("No matches found"));
                        sync_cursor();
                    }) { {live("Previous")} }
                    Button(variant = ButtonVariant::Ghost, size = ButtonSize::Sm, on:click = move |_| {
                        save_message.set((!text.search(false)).then_some("No matches found"));
                        sync_cursor();
                    }) { {live("Next")} }
                    Button(variant = ButtonVariant::Ghost, size = ButtonSize::Sm, on:click = move |_| { text.query_open.set(false); text.field.focus(); }) { {live("Close")} }
                }
            }
            ContextMenu {
                ContextMenuTrigger(class = "editor-field-wrap") {
                    LineNumbers(
                        field = text.field,
                        lines = Signal::derive_local(move || line_count.get()),
                        current = Signal::derive_local(move || metrics.get().0),
                        position = scroll
                    )
                    Textarea(value = text.value, node_ref = text.field, label = {tr("Text editor")}, class = "editor-field",
                        style:padding = format!("{EDITOR_PADDING}px"),
                        style:line-height = format!("{EDITOR_LINE_HEIGHT}px"),
                        class:scrollbar-hover = move || scrollbar_hover.get(),
                        disabled = Signal::derive_local(move || !loaded.get()),
                        on:pointer_down = move |event| {
                            if event.button == Some(PointerButton::Primary) {
                                if let Some(bar) = scrollbar::hit(text.field, text.field.scroll_position(), event.position) {
                                    // zgui has already captured the native bar. Cancel the text
                                    // selection default without interfering with its thumb drag.
                                    event.prevent_default();
                                    if let Some(delta) = bar.page_delta() {
                                        text.field.scroll_to(ScrollTarget::By(delta), ScrollBehavior::Instant);
                                    }
                                }
                            }
                        },
                        on:pointer_enter = move |event| pointer.set(Some(event.position)),
                        on:pointer_move = move |event| pointer.set(Some(event.position)),
                        on:pointer_leave = move |_| pointer.set(None),
                        on:pointer_up = move |_| sync_cursor(),
                        on:key_up = move |_| sync_cursor(),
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
                    MenuItem(on_select = UnsyncCallback::new(move |()| { text.field.focus(); text.field.select_all(); sync_cursor(); })) { {tr("Select all")} }
                    MenuItem(on_select = UnsyncCallback::new(move |()| { text.copy(true); sync_cursor(); })) { {tr("Cut")} }
                    MenuItem(on_select = UnsyncCallback::new(move |()| text.copy(false))) { {tr("Copy")} }
                    MenuItem(on_select = UnsyncCallback::new(move |()| { text.paste(); sync_cursor(); })) { {tr("Paste")} }
                    MenuSeparator()
                    MenuItem(on_select = UnsyncCallback::new(move |()| text.show_find())) { {live("Find")} }
                }
            }
            row(class = "editor-status") {
                text(class:error-text = move || error.with(|error| !error.is_empty())) {{localized(move || {
                    if !error.with(String::is_empty) { error.get() }
                    else if !loaded.get() { {tr("Opening file…")}.into() }
                    else if saving.get() { {tr("Saving changes…")}.into() }
                    else if text.is_dirty() { {tr("Unsaved changes")}.into() }
                    else { save_message.get().map(tr).unwrap_or_default().to_owned() }
                })}}
                spacer()
                if move || loaded.get() {
                    text(class = "muted editor-metrics") {{localized(cursor_metrics)}}
                }
            }
            Dialog(open = close) {
                DialogContent(class = "file-dialog", dismiss_on_outside_press = false) {
                    DialogTitle { {tr("Close text editor?")} }
                    DialogDescription { {tr("This file has unsaved changes.")} }
                    DialogFooter {
                        DialogClose(variant = ButtonVariant::Outline) { {tr("Keep editing")} }
                        Button(variant = ButtonVariant::Destructive, disabled = saving,
                            on:click = move |_| window.with_value(WindowHandle::close)) { {tr("Discard changes")} }
                        Button(disabled = saving, on:click = move |_| save(true)) { {tr("Save and close")} }
                    }
                }
            }
        }
    }
}

fn cursor_line_col(text: &str, byte_offset: usize) -> (usize, usize, usize) {
    let at = floor_boundary(text, byte_offset);
    let prefix = &text[..at];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let line_start = prefix.rfind('\n').map_or(0, |pos| pos + 1);
    let col = prefix[line_start..].chars().count() + 1;
    let total = text.bytes().filter(|&b| b == b'\n').count() + 1;
    (line, col, total)
}

fn find_match_counts(text: &str, needle: &str, cursor_end: usize) -> (usize, usize) {
    if needle.is_empty() {
        return (0, 0);
    }
    let mut total = 0usize;
    let mut current = 0usize;
    let at = floor_boundary(text, cursor_end);
    for (start, _) in text.match_indices(needle) {
        total += 1;
        if start + needle.len() == at {
            current = total;
        }
    }
    (current, total)
}

#[cfg(test)]
mod tests {
    use super::{cursor_line_col, find_match_counts};

    #[test]
    fn cursor_line_col_counts_utf8_chars_and_total_lines() {
        let sample = "alpha\n你好世界\nend";
        assert_eq!(cursor_line_col(sample, 0), (1, 1, 3));
        assert_eq!(cursor_line_col(sample, 5), (1, 6, 3));
        // Right after "你好" (6 bytes after newline at index 5 -> byte 12)
        assert_eq!(cursor_line_col(sample, 12), (2, 3, 3));
        assert_eq!(cursor_line_col(sample, sample.len()), (3, 4, 3));
    }

    #[test]
    fn find_match_counts_tracks_total_and_selected_occurrence() {
        let sample = "foo bar foo baz foo";
        assert_eq!(find_match_counts(sample, "", 0), (0, 0));
        assert_eq!(find_match_counts(sample, "foo", 3), (1, 3));
        assert_eq!(find_match_counts(sample, "foo", 11), (2, 3));
        assert_eq!(find_match_counts(sample, "foo", 19), (3, 3));
        assert_eq!(find_match_counts(sample, "foo", 5), (0, 3));
    }
}
