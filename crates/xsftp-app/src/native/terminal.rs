use crate::i18n::{live, localized, tr};
use std::{
    cell::Cell,
    sync::Arc,
    time::{Duration, Instant},
};

use dioxus_terminal::{
    encode_key, indexed_color, Found, Input as TermKey, KeyPress, Run, ScrollState, Snapshot,
    TermColor, TerminalLink,
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use xsftp_core::{Core, Error, TermEvent, TermInput, TermRequest};
use zgui::prelude::*;
use zgui::reactive::ArcRwSignal;
use zgui_ui::prelude::*;

use super::state::{verify_host, HostRequests, Tab, Workbench};
use crate::platform;

const LINE: f32 = 19.0;
const PADDING: f32 = 9.0;
const CELL_PROBE_COLUMNS: u32 = 64;
const MULTI_CLICK_TIME: Duration = Duration::from_millis(450);
const MULTI_CLICK_DISTANCE: f32 = 6.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Connection {
    Connecting,
    Connected,
    Closed,
}

impl Connection {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Connecting => tr("Connecting"),
            Self::Connected => tr("Connected"),
            Self::Closed => tr("Disconnected"),
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        matches!(self, Self::Closed)
    }
}

pub struct TerminalSession {
    link: TerminalLink,
    pub(super) connection: ArcRwSignal<Connection>,
    retry: mpsc::UnboundedSender<()>,
    stop: CancellationToken,
}

impl TerminalSession {
    pub(super) fn retry(&self) {
        if self.connection.with_untracked(Connection::is_closed) && self.retry.send(()).is_ok() {
            self.connection.set(Connection::Connecting);
        }
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

pub fn start(
    app: Workbench,
    id: String,
    path: String,
    startup: Option<String>,
) -> Arc<TerminalSession> {
    let local = app
        .app
        .session(&id)
        .is_some_and(|session| session.is_local());
    let (link, mut backend) = TerminalLink::pair(24, 80);
    let connection = ArcRwSignal::new(Connection::Connecting);
    let (retry, mut retries) = mpsc::unbounded_channel();
    let stop = CancellationToken::new();
    let terminal = Arc::new(TerminalSession {
        link,
        connection: connection.clone(),
        retry,
        stop: stop.clone(),
    });
    let core = app.core();
    let hosts = app.hosts.get_value();
    let ui = zgui::task::ui();

    crate::runtime::runtime().spawn(async move {
        // The tab header and terminal share this state even when the tab is hidden or moves panes.
        let status = move |next| {
            let connection = connection.clone();
            ui.post(move || connection.set(next));
        };
        let shell = async {
            let mut initial = startup;
            loop {
                let (rows, cols) = backend.size().unwrap_or((24, 80));
                let request = TermRequest {
                    rows, cols,
                    work_dir: Some(path.clone()),
                    startup: initial.take(),
                };
                let error = match open_shell(&core, &hosts, &id, request).await {
                    Ok(mut channel) => {
                        status(Connection::Connected);
                        if let Some((rows, cols)) = backend.size() {
                            let _ = channel.input.send(TermInput::Resize { rows, cols });
                        }
                        loop {
                            tokio::select! {
                                input = backend.next_input() => {
                                    let input = match input {
                                        Some(TermKey::Data(bytes)) => TermInput::Data(bytes),
                                        Some(TermKey::Resize { rows, cols }) => TermInput::Resize { rows, cols },
                                        None => return,
                                    };
                                    if channel.input.send(input).is_err() {
                                        break {tr("Connection lost")}.to_string();
                                    }
                                }
                                event = channel.events.recv() => match event {
                                    Some(TermEvent::Data(bytes)) => { backend.feed(&bytes); }
                                    Some(TermEvent::Closed(error)) => break error.unwrap_or_else(|| {
                                        if local { tr("Local terminal exited") } else { tr("Connection closed") }.into()
                                    }),
                                    None => break {tr("Connection closed")}.into(),
                                }
                            }
                        }
                    }
                    Err(error) => match error { Error::Cancelled => {tr("Connection cancelled")}.into(), _ => error.to_string() },
                };
                let error = crate::i18n::message(&error);
                backend.feed_below_content(format!("\r\n\x1b[33m[{error}]\x1b[0m\r\n").as_bytes());
                status(Connection::Closed);
                // Consume keystrokes from the disconnected shell so they aren't sent after retry.
                // Resize already updates the link and the next shell starts at its actual size.
                loop {
                    tokio::select! {
                        retry = retries.recv() => {
                            if retry.is_none() { return }
                            while retries.try_recv().is_ok() {}
                            break;
                        }
                        input = backend.next_input() => if input.is_none() { return },
                    }
                }
            }
        };
        tokio::select! {
            _ = stop.cancelled() => {},
            _ = shell => {},
        }
    });
    terminal
}

async fn open_shell(
    core: &Core,
    hosts: &HostRequests,
    id: &str,
    request: TermRequest,
) -> xsftp_core::Result<xsftp_core::TermChannel> {
    verify_host(core, hosts, || {
        let request = request.clone();
        async move {
            tokio::time::timeout(Duration::from_secs(18), core.open_terminal(id, request))
                .await
                .map_err(|_| Error::message(tr("Timed out opening terminal")))?
        }
    })
    .await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mark {
    row: usize,
    column: usize,
    utf16: usize,
}

impl Mark {
    fn key(self) -> (usize, usize, usize) {
        (self.row, self.column, self.utf16)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectMode {
    Char,
    Word,
    Line,
}

#[derive(Clone, Copy)]
struct ClickState {
    at: Instant,
    point: (f32, f32),
    count: u8,
}

#[derive(Clone, Copy)]
struct TerminalView {
    app: Workbench,
    session: StoredValue<Arc<TerminalSession>, LocalStorage>,
    link: StoredValue<TerminalLink, LocalStorage>,
    body: NodeRef,
    input: NodeRef,
    cell_width: RwSignal<f32>,
    composing: RwSignal<bool>,
    scroll: RwSignal<ScrollState>,
    screen: RwSignal<Snapshot, LocalStorage>,
    connection: RwSignal<Connection>,
    selection: RwSignal<Option<(Mark, Mark)>>,
    select_mode: StoredValue<SelectMode, LocalStorage>,
    select_anchor: StoredValue<Option<(Mark, Mark)>, LocalStorage>,
    click: StoredValue<Option<ClickState>, LocalStorage>,
    dragging: RwSignal<bool>,
    last: StoredValue<Option<(f32, f32)>, LocalStorage>,
    wheel: StoredValue<f32, LocalStorage>,
    find: RwSignal<bool>,
    query: RwSignal<String, LocalStorage>,
    find_box: NodeRef,
    clipboard: StoredValue<Clipboards, LocalStorage>,
}

impl TerminalView {
    fn read(self) {
        let (snapshot, scroll) = self.link.with_value(TerminalLink::snapshot_with_scroll);
        if self.scroll.get_untracked() != scroll {
            self.scroll.set(scroll);
        }
        if self.screen.with_untracked(|old| old != &snapshot) {
            self.screen.set(snapshot);
        }
    }

    fn retry(self) {
        self.session.with_value(|session| session.retry());
        self.input.focus();
    }

    fn grid_position(self, x: f32, y: f32) -> Option<(f32, usize)> {
        let area = self.body.window_bounds()?;
        let scale = self.body.scale();
        let x = x - area.origin.x.0 / scale - PADDING;
        let y = y - area.origin.y.0 / scale - PADDING;
        let cell_width = self.cell_width.get_untracked();
        if cell_width <= 0.0 {
            return None;
        }
        let row_index = (y / LINE).floor().max(0.0) as usize;
        Some(((x / cell_width).max(0.0), row_index))
    }

    fn range_for_mode(self, x: f32, y: f32, mode: SelectMode) -> Option<(Mark, Mark)> {
        let (col_pos, row_index) = self.grid_position(x, y)?;
        self.screen.with_untracked(|screen| {
            let limit = screen.rows.len().checked_sub(1)?;
            let index = row_index.min(limit);
            let runs = &screen.rows[index];
            let scroll = self.scroll.get_untracked();
            let row = scroll.history.saturating_sub(scroll.offset) + index;
            match mode {
                SelectMode::Char => {
                    let (column, utf16) = mark_offsets(runs, col_pos.round() as usize);
                    let mark = Mark { row, column, utf16 };
                    Some((mark, mark))
                }
                SelectMode::Word => {
                    let cell_col = col_pos.floor() as usize;
                    if let Some(((start_col, start_utf16), (end_col, end_utf16))) =
                        word_bounds(runs, cell_col)
                    {
                        Some((
                            Mark {
                                row,
                                column: start_col,
                                utf16: start_utf16,
                            },
                            Mark {
                                row,
                                column: end_col,
                                utf16: end_utf16,
                            },
                        ))
                    } else {
                        let (column, utf16) = mark_offsets(runs, col_pos.round() as usize);
                        let mark = Mark { row, column, utf16 };
                        Some((mark, mark))
                    }
                }
                SelectMode::Line => Some((
                    Mark {
                        row,
                        column: 0,
                        utf16: 0,
                    },
                    Mark {
                        row,
                        column: usize::MAX,
                        utf16: usize::MAX,
                    },
                )),
            }
        })
    }

    fn next_select_mode(self, point: (f32, f32)) -> SelectMode {
        let now = Instant::now();
        let count = match self.click.get_value() {
            Some(prev)
                if now.duration_since(prev.at) <= MULTI_CLICK_TIME
                    && (point.0 - prev.point.0).hypot(point.1 - prev.point.1)
                        <= MULTI_CLICK_DISTANCE =>
            {
                match prev.count {
                    1 => 2,
                    2 => 3,
                    _ => 1,
                }
            }
            _ => 1,
        };
        self.click.set_value(Some(ClickState {
            at: now,
            point,
            count,
        }));
        match count {
            2 => SelectMode::Word,
            3 => SelectMode::Line,
            _ => SelectMode::Char,
        }
    }

    fn extend(self) {
        if !self.dragging.get_untracked() {
            return;
        }
        let Some(anchor) = self.select_anchor.get_value() else {
            return;
        };
        let mode = self.select_mode.get_value();
        if let Some((x, y)) = self.last.get_value() {
            if let Some(target) = self.range_for_mode(x, y, mode) {
                self.selection.set(Some(merge_ranges(anchor, target)));
            }
        }
    }

    fn scroll(self, lines: i32) {
        if self.link.with_value(|link| link.scroll(lines)) {
            self.read();
            self.extend();
        }
    }

    fn scroll_from_bar(self, at: f32) {
        let scroll = self.scroll.get_untracked();
        let offset = ((1.0 - at.clamp(0.0, 1.0)) * scroll.history as f32).round() as usize;
        if self.link.with_value(|link| link.scroll_to(offset)) {
            self.read();
        }
    }

    fn selected_text(self) -> String {
        self.selection
            .get_untracked()
            .filter(|(start, end)| start != end)
            .map_or_else(String::new, |(start, end)| {
                self.link.with_value(|link| {
                    link.selection_text((start.row, start.utf16), (end.row, end.utf16))
                })
            })
    }

    fn copy(self) {
        let text = self.selected_text();
        if !text.is_empty() {
            self.clipboard
                .with_value(|clip| clip.set_text(ClipboardKind::Standard, text));
        }
        self.input.focus();
    }

    fn paste(self, kind: ClipboardKind) {
        if !matches!(self.connection.get_untracked(), Connection::Connected) {
            return;
        }
        let link = self.link.get_value();
        self.clipboard.with_value(|clip| {
            clip.read_text(kind, move |text| {
                if let Some(text) = text {
                    link.paste(&text);
                }
            })
        });
        self.input.focus();
    }

    fn find(self) {
        self.find.set(true);
        let input = self.find_box;
        // The input is mounted on the next view update.
        spawn_local(async move {
            tokio::time::sleep(Duration::from_millis(24)).await;
            input.focus();
        });
    }

    fn close_find(self) {
        self.find.set(false);
        self.query.set(String::new());
        self.link.with_value(TerminalLink::clear_find);
        self.input.focus();
    }

    fn export(self) {
        let link = self.link.get_value();
        let app = self.app;
        app.run(
            async move {
                let Some(path) = platform::save_file(tr("Export terminal text"), "terminal.txt")
                    .await
                    .map_err(Error::message)?
                else {
                    return Ok(false);
                };
                let text = tokio::task::spawn_blocking(move || link.all_text())
                    .await
                    .map_err(|error| Error::message(error.to_string()))?;
                tokio::fs::write(path, text).await?;
                Ok(true)
            },
            move |saved| {
                if saved {
                    app.notice(tr("Terminal text exported"));
                }
            },
        );
    }

    fn key(self, event: &mut EventCx<'_, zgui::view::events::KeyDown>) {
        if self.composing.get_untracked() {
            return;
        }
        let plain = event
            .key_without_modifiers
            .as_str()
            .or_else(|| event.key.as_str())
            .unwrap_or("");
        let key = event.key.as_str().unwrap_or(plain);
        let modifiers = event.modifiers;
        let ctrl = modifiers.control() || modifiers.meta();
        let selected = self.selection.get_untracked().is_some_and(|(a, b)| a != b);
        if ctrl
            && plain.eq_ignore_ascii_case("c")
            && (selected || modifiers.shift() || modifiers.meta())
        {
            self.copy();
        } else if ctrl && plain.eq_ignore_ascii_case("v") && (modifiers.shift() || modifiers.meta())
            || modifiers.shift() && plain == "Insert"
        {
            self.paste(ClipboardKind::Standard);
        } else if ctrl && plain.eq_ignore_ascii_case("f") {
            self.find();
        } else if modifiers.shift() && matches!(plain, "PageUp" | "PageDown") {
            let count = self
                .screen
                .with_untracked(|screen| screen.rows.len().max(1)) as i32;
            self.scroll(if plain == "PageUp" { count } else { -count });
        } else if self.connection.with_untracked(Connection::is_closed)
            && plain.eq_ignore_ascii_case("r")
        {
            self.retry();
        } else {
            if !matches!(self.connection.get_untracked(), Connection::Connected) {
                return;
            }
            let text = event.key.inserted_text();
            let key = if ctrl { plain } else { key };
            let keypress = KeyPress {
                key: key.to_string(),
                ctrl: modifiers.control(),
                alt: modifiers.alt(),
                shift: modifiers.shift(),
            };
            let bytes =
                if !ctrl && !modifiers.alt() && text.is_some_and(|text| text.chars().count() > 1) {
                    text.map(|text| text.as_bytes().to_vec())
                } else {
                    self.link
                        .with_value(|link| encode_key(&keypress, link.application_cursor()))
                };
            let Some(bytes) = bytes else { return };
            self.selection.set(None);
            self.link.with_value(|link| link.send(bytes));
        }
        event.prevent_default();
        event.stop_propagation();
    }
}

#[component]
pub fn Terminal(tab: Tab) -> impl IntoView {
    let app = Workbench::current();
    let local = app
        .app
        .session(&tab.session)
        .is_some_and(|session| session.is_local());
    let Some(terminal) = tab.terminal else {
        return AnyView::new(view! { text { {live("Terminal is not connected")} } });
    };
    let (frame, scroll) = terminal.link.snapshot_with_scroll();
    let connection = RwSignal::from(terminal.connection.clone());
    let term = TerminalView {
        app,
        link: StoredValue::new_local(terminal.link.clone()),
        session: StoredValue::new_local(terminal),
        body: NodeRef::new(),
        input: NodeRef::new(),
        cell_width: RwSignal::new(0.0),
        composing: RwSignal::new(false),
        scroll: RwSignal::new(scroll),
        screen: RwSignal::new_local(frame),
        connection,
        selection: RwSignal::new(None),
        select_mode: StoredValue::new_local(SelectMode::Char),
        select_anchor: StoredValue::new_local(None),
        click: StoredValue::new_local(None),
        dragging: RwSignal::new(false),
        last: StoredValue::new_local(None),
        wheel: StoredValue::new_local(0.0),
        find: RwSignal::new(false),
        query: RwSignal::new_local(String::new()),
        find_box: NodeRef::new(),
        clipboard: StoredValue::new_local(use_clipboard()),
    };
    let visible = Signal::derive_local(move || {
        app.selected(tab.pane, &tab.id) && !app.collapsed.with(|set| set.contains(&tab.pane))
    });
    let changes = term.link.with_value(TerminalLink::subscribe);
    let resize = term.body.observe_border_size_while(move || visible.get());
    let cell_probe = NodeRef::new();
    let probe_size = cell_probe.observe_border_size_while(move || visible.get());
    let prev_size = Cell::new(None);
    super::track(move || {
        if let (Some(size), Some(probe)) = (resize.get(), probe_size.get()) {
            let scale = term.body.scale();
            // `ch` is the selected font's zero advance. Measuring several cells limits rounding
            // error when the window is on a surface with fractional scaling.
            let cell_width = probe.width.0 / scale / CELL_PROBE_COLUMNS as f32;
            if cell_width <= 0.0 {
                return;
            }
            if term.cell_width.get_untracked() != cell_width {
                term.cell_width.set(cell_width);
            }
            let width = size.width.0 / scale - 2.0 * PADDING;
            let height = size.height.0 / scale - 2.0 * PADDING;
            if width > cell_width && height > LINE {
                let next = (
                    (height / LINE).floor() as u16,
                    (width / cell_width).floor() as u16,
                );
                if prev_size.replace(Some(next)) != Some(next) {
                    term.selection.set(None);
                    term.link.with_value(|link| link.resize(next.0, next.1));
                }
            }
        }
    });
    let query = term.query;
    super::track(move || {
        let query = query.get();
        if !query.is_empty() {
            term.link.with_value(|link| link.set_find(&query));
        } else {
            term.link.with_value(TerminalLink::clear_find);
        }
    });
    spawn_local(async move {
        let mut changes = changes;
        while changes.changed().await.is_ok() {
            if visible.get_untracked() {
                term.read();
            }
            tokio::time::sleep(Duration::from_millis(12)).await;
        }
    });
    let owned_focus = app.focused;
    let pane = tab.pane;
    super::track(move || {
        if visible.get() && term.input.get().is_some() {
            term.read();
            if owned_focus.get_untracked() == pane {
                term.input.focus();
            }
        }
    });
    let rows = Memo::new(move |_| term.screen.with(|screen| screen.rows.len()));
    let caret = Memo::new(move |_| {
        term.screen.with(|screen| {
            screen
                .rows
                .iter()
                .enumerate()
                .find_map(|(row, runs)| {
                    let mut column = 0;
                    for run in runs {
                        if run.cursor {
                            return Some((column, row));
                        }
                        column += run.columns();
                    }
                    None
                })
                .unwrap_or_default()
        })
    });
    let retry = move || term.connection.with(Connection::is_closed);
    AnyView::new(view! {
        column(class = "terminal") {
            if move || term.find.get() {
                row(class = "terminal-find") {
                    {{localized(move || view! {
                        Input(value = query, node_ref = term.find_box, label = {tr("Find terminal output")}, placeholder = {tr("Find terminal output")},
                            class = "address", on:key_down = move |event| match event.key.as_str() {
                                Some("Enter") => {
                                    term.link.with_value(|link| link.find_step(!event.modifiers.shift()));
                                    event.prevent_default();
                                }
                                Some("Escape") => { term.close_find(); event.prevent_default(); }
                                _ => {}
                            }
                        )
                    })}}
                    text(class = "muted") {{move || {
                        term.scroll.track();
                        term.screen.track();
                        let found = term.link.with_value(TerminalLink::find_summary);
                        format!("{} / {}", found.current, found.total)
                    }}}
                    Button(size = ButtonSize::Sm, variant = ButtonVariant::Ghost, on:click = move |_| term.link.with_value(|link| link.find_step(false))) { {live("Previous")} }
                    Button(size = ButtonSize::Sm, variant = ButtonVariant::Ghost, on:click = move |_| term.link.with_value(|link| link.find_step(true))) { {live("Next")} }
                    Button(size = ButtonSize::Sm, variant = ButtonVariant::Ghost, on:click = move |_| term.close_find()) { {live("Close")} }
                }
            }
            row(class = "terminal-content") {
                ContextMenu {
                    ContextMenuTrigger(class = "terminal-trigger") {
                        box(class = "terminal-screen", node_ref = term.body,
                            on:key_down = move |event| term.key(event),
                            on:ime_preedit = move |event| {
                                if let zgui::vocab::ImeEvent::Preedit { text, .. } = &**event {
                                    term.composing.set(!text.is_empty());
                                }
                            },
                            on:ime_end = move |_| term.composing.set(false),
                            on:ime_commit = move |event| {
                                term.composing.set(false);
                                event.prevent_default();
                                if let zgui::vocab::ImeEvent::Commit(text) = &**event {
                                    if matches!(term.connection.get_untracked(), Connection::Connected) {
                                        term.selection.set(None);
                                        term.link.with_value(|link| link.send(text.as_bytes().to_vec()));
                                    }
                                }
                            },
                            on:pointer_down = move |event| {
                                term.input.focus();
                                match event.button {
                                    Some(PointerButton::Primary) => {
                                        let point = (event.position.x.0, event.position.y.0);
                                        term.last.set_value(Some(point));
                                        let mode = term.next_select_mode(point);
                                        if let Some(range) = term.range_for_mode(point.0, point.1, mode) {
                                            term.select_mode.set_value(mode);
                                            term.select_anchor.set_value(Some(range));
                                            term.selection.set(Some(range));
                                            term.dragging.set(true);
                                            event.capture_pointer();
                                        }
                                    }
                                    Some(PointerButton::Middle) => term.paste(ClipboardKind::Primary),
                                    _ => {}
                                }
                            },
                            on:pointer_move = move |event| {
                                if term.dragging.get_untracked() {
                                    term.last.set_value(Some((event.position.x.0, event.position.y.0)));
                                    term.extend();
                                }
                            },
                            on:pointer_up = move |event| {
                                if event.button == Some(PointerButton::Primary) && term.dragging.get_untracked() {
                                    term.last.set_value(Some((event.position.x.0, event.position.y.0)));
                                    term.extend();
                                    term.dragging.set(false);
                                    event.release_pointer();
                                    let text = term.selected_text();
                                    if !text.is_empty() {
                                        term.clipboard.with_value(|clip| clip.set_text(ClipboardKind::Primary, text));
                                    }
                                }
                            },
                            on:pointer_cancel = move |_| term.dragging.set(false),
                            on:wheel = move |event| {
                                let extra = match event.delta {
                                    ScrollDelta::Lines { y, .. } => y,
                                    ScrollDelta::Pixels(size) => size.height.0 / LINE,
                                    _ => 0.0,
                                };
                                let scroll = term.wheel.get_value() + extra;
                                let lines = scroll.trunc() as i32;
                                term.wheel.set_value(scroll.fract());
                                if lines != 0 {
                                    term.last.set_value(Some((event.position.x.0, event.position.y.0)));
                                    term.scroll(-lines);
                                }
                                event.prevent_default();
                            }
                        ) {
                            box(class = "terminal-cell-probe", node_ref = cell_probe,
                                style:width = Some(format!("{CELL_PROBE_COLUMNS}ch")))
                            for index in move || 0..rows.get(), key = |index: &usize| *index {
                                TerminalRow(term = term, index = index)
                            }
                            field(class = "terminal-input", node_ref = term.input, tabindex = Focus::Sequential,
                                a11y:role = Role::TextInput, a11y:label = live("Terminal input"),
                                style:left = move || Some(pixels(PADDING + caret.get().0 as f32 * term.cell_width.get())),
                                style:top = move || Some(pixels(PADDING + caret.get().1 as f32 * LINE)),
                                on:focus_out = move |_| term.composing.set(false)
                            )
                        }
                    }
                    ContextMenuContent {
                        MenuItem(on_select = UnsyncCallback::new(move |()| term.copy())) { {tr("Copy")} }
                        MenuItem(on_select = UnsyncCallback::new(move |()| term.paste(ClipboardKind::Standard))) { {tr("Paste")} }
                        MenuItem(on_select = UnsyncCallback::new(move |()| {
                            let count = term.screen.with_untracked(|screen| screen.rows.len());
                            let scroll = term.scroll.get_untracked();
                            term.selection.set(Some((
                                Mark { row: 0, column: 0, utf16: 0 },
                                Mark { row: scroll.history + count.saturating_sub(1), column: usize::MAX, utf16: usize::MAX },
                            )));
                            term.input.focus();
                        })) { {tr("Select all")} }
                        MenuItem(on_select = UnsyncCallback::new(move |()| term.find())) { {tr("Find")} }
                        MenuItem(on_select = UnsyncCallback::new(move |()| term.export())) { {tr("Export to file…")} }
                        if move || retry() {
                            MenuItem(on_select = UnsyncCallback::new(move |()| term.retry())) { {if local { tr("Restart") } else { tr("Reconnect") }} }
                        }
                    }
                }
                HistoryBar(term = term)
            }
        }
    })
}

#[component]
fn TerminalRow(term: TerminalView, index: usize) -> impl IntoView {
    let runs = Memo::new(move |_| {
        term.screen
            .with(|screen| screen.rows.get(index).cloned().unwrap_or_default())
    });
    let highlight = move || {
        let (start, end) = term.selection.get()?;
        let (start, end) = if (start.row, start.column) <= (end.row, end.column) {
            (start, end)
        } else {
            (end, start)
        };
        let scroll = term.scroll.get();
        let row = scroll.history.saturating_sub(scroll.offset) + index;
        if row < start.row || row > end.row {
            return None;
        }
        let from = if row == start.row { start.column } else { 0 };
        let to = if row == end.row {
            end.column
        } else {
            usize::MAX
        };
        let cell_width = term.cell_width.get();
        let width = if to == usize::MAX {
            "100%".into()
        } else {
            pixels(to.saturating_sub(from) as f32 * cell_width)
        };
        Some((pixels(from as f32 * cell_width), width))
    };
    view! {
        row(class = "terminal-row") {
            {move || {
                let content = runs.get();
                view! {
                    for entry in move || content.clone().into_iter().enumerate(),
                        key = |(i, _): &(usize, Run)| *i {
                        TerminalRun(run = entry.1, cell_width = term.cell_width)
                    }
                }
            }}
            if move || highlight().is_some() {
                box(class = "terminal-selection",
                    style:left = move || highlight().map(|(left, _)| left),
                    style:width = move || highlight().map(|(_, width)| width)
                )
            }
        }
    }
}

#[component]
fn TerminalRun(run: Run, cell_width: RwSignal<f32>) -> impl IntoView {
    let attrs = run.attrs;
    let ink = match attrs.fg {
        TermColor::Indexed(index) if attrs.bold && index < 8 => TermColor::Indexed(index + 8),
        ink => ink,
    };
    let (fg, bg) = if attrs.inverse != run.cursor {
        (color(attrs.bg, true), color(ink, false))
    } else {
        (color(ink, false), color(attrs.bg, true))
    };
    let (foreground, background) = match attrs.found {
        Found::No => (fg, bg),
        Found::Match => ("#171302".into(), "#ddbb55".into()),
        Found::Current => ("#171302".into(), "#ffd361".into()),
    };
    let columns = run.columns() as f32;
    let text_value = run.text;
    view! {
        text(class = "terminal-run",
            class:bold = attrs.bold, class:dim = attrs.dim, class:italic = attrs.italic, class:underline = attrs.underline,
            style:width = move || Some(pixels(columns * cell_width.get())),
            style:color = Some(foreground), style:background-color = Some(background)
        ) { {text_value} }
    }
}

#[component]
fn HistoryBar(term: TerminalView) -> impl IntoView {
    let held = RwSignal::new(false);
    let y = move || {
        let scroll = term.scroll.get();
        let rows = term.screen.with(|screen| screen.rows.len()).max(1);
        let thumb = (100.0 * rows as f32 / (scroll.history + rows) as f32).max(7.0);
        let position = 1.0 - scroll.offset as f32 / scroll.history.max(1) as f32;
        (
            format!("{}%", position * (100.0 - thumb)),
            format!("{thumb}%"),
        )
    };
    let seek = move |event: &mut EventCx<'_, zgui::view::events::PointerDown>| {
        term.scroll_from_bar(bar_position(
            event.bounds(),
            event.position.y.0,
            term.body.scale(),
        ));
    };
    view! {
        control(class = "terminal-history", tabindex = Focus::Sequential,
            a11y:label = live("Terminal history scrollbar"), a11y:role = Role::ScrollBar,
            on:pointer_down = move |event| {
                if event.button == Some(PointerButton::Primary) && term.scroll.get_untracked().history != 0 {
                    seek(event);
                    held.set(true);
                    event.capture_pointer();
                }
            },
            on:pointer_move = move |event| if held.get_untracked() {
                term.scroll_from_bar(bar_position(event.bounds(), event.position.y.0, term.body.scale()));
            },
            on:pointer_up = move |event| { held.set(false); event.release_pointer(); },
            on:pointer_cancel = move |_| held.set(false),
            on:key_down = move |event| {
                let page = term.screen.with_untracked(|screen| screen.rows.len().max(1)) as i32;
                match event.key.as_str() {
                    Some("ArrowUp") => term.scroll(1), Some("ArrowDown") => term.scroll(-1),
                    Some("PageUp") => term.scroll(page), Some("PageDown") => term.scroll(-page),
                    Some("Home") => term.scroll_from_bar(0.0), Some("End") => term.scroll_from_bar(1.0),
                    _ => return,
                }
                event.prevent_default();
            }
        ) {
            if move || term.scroll.get().history > 0 {
                box(class = "terminal-thumb", style:top = move || Some(y().0), style:height = move || Some(y().1))
            }
        }
    }
}

fn bar_position(
    area: Option<zgui::geom::Rect<zgui::geom::DevicePx, zgui::geom::Device>>,
    y: f32,
    scale: f32,
) -> f32 {
    area.map_or(1.0, |area| {
        (y * scale - area.origin.y.0) / area.size.height.0.max(1.0)
    })
}

fn pixels(number: f32) -> String {
    format!("{number}px")
}

pub(super) fn declare_ansi_palette(out: &mut zgui_ui_tokens::Declarations, dark: bool) {
    const LIGHT_ANSI: [&str; 16] = [
        "#18181b", "#b42318", "#146c43", "#785300", "#1d4ed8", "#8b328b", "#0d6675", "#6c727f",
        "#4b5563", "#bb3024", "#007a46", "#795d00", "#2456c4", "#9a378a", "#0b707b", "#737373",
    ];
    // A desktop can be dark while xsftp is light. Use the app's active scheme and update the
    // palette in one stylesheet change so existing cells pick up the colors without remounting.
    for (index, light) in (0u8..).zip(LIGHT_ANSI) {
        let key = format!("--terminal-ansi-{index}");
        if dark {
            out.push(&key, &indexed_color(index).to_hex());
        } else {
            out.push(&key, light);
        }
    }
}

fn color(value: TermColor, background: bool) -> String {
    match value {
        TermColor::Default if background => "var(--terminal-bg)".into(),
        TermColor::Default => "var(--terminal-fg)".into(),
        TermColor::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        TermColor::Indexed(index) if index < 16 => format!("var(--terminal-ansi-{index})"),
        TermColor::Indexed(index) => indexed_color(index).to_hex(),
    }
}

/// Translates the pointer's grid column into the terminal link's text offset.
/// The link and this viewport use the same text, including double-width glyphs.
fn mark_offsets(runs: &[Run], at: usize) -> (usize, usize) {
    let (mut column, mut utf16) = (0, 0);
    for run in runs {
        let width = run.columns();
        if at.saturating_sub(column) < width {
            if run.wide {
                if at > column {
                    return (column + 2, utf16 + run.text.encode_utf16().count());
                }
                return (column, utf16);
            }
            return (
                at,
                utf16
                    + run
                        .graphemes()
                        .take(at - column)
                        .map(|cell| cell.encode_utf16().count())
                        .sum::<usize>(),
            );
        }
        column += width;
        utf16 += run.text.encode_utf16().count();
    }
    (at, utf16)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WordClass {
    Whitespace,
    Word,
    Cjk,
    Punct(char),
}

struct CellSpan<'a> {
    text: &'a str,
    start_col: usize,
    end_col: usize,
    start_utf16: usize,
    end_utf16: usize,
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x309F // Hiragana
            | 0x30A0..=0x30FF // Katakana
            | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xAC00..=0xD7AF // Hangul Syllables
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0x20000..=0x2EBEF // CJK Extensions B-F
    )
}

fn word_class(grapheme: &str) -> WordClass {
    let Some(first) = grapheme.chars().next() else {
        return WordClass::Whitespace;
    };
    if first.is_whitespace() {
        WordClass::Whitespace
    } else if is_cjk(first) {
        WordClass::Cjk
    } else if first.is_alphanumeric() || matches!(first, '_' | '-' | '.' | '/' | '~' | '+') {
        WordClass::Word
    } else {
        WordClass::Punct(first)
    }
}

/// Finds the inclusive-start, exclusive-end `(column, utf16)` bounds of the word under `cell_col`.
fn word_bounds(runs: &[Run], cell_col: usize) -> Option<((usize, usize), (usize, usize))> {
    let mut cells = Vec::new();
    let (mut col, mut utf16) = (0usize, 0usize);
    for run in runs {
        if run.wide {
            let len = run.text.encode_utf16().count();
            cells.push(CellSpan {
                text: run.text.as_str(),
                start_col: col,
                end_col: col + 2,
                start_utf16: utf16,
                end_utf16: utf16 + len,
            });
            col += 2;
            utf16 += len;
        } else {
            for grapheme in run.graphemes() {
                let len = grapheme.encode_utf16().count();
                cells.push(CellSpan {
                    text: grapheme,
                    start_col: col,
                    end_col: col + 1,
                    start_utf16: utf16,
                    end_utf16: utf16 + len,
                });
                col += 1;
                utf16 += len;
            }
        }
    }
    let hit = cells
        .iter()
        .position(|cell| cell_col >= cell.start_col && cell_col < cell.end_col)?;
    let class = word_class(cells[hit].text);
    let mut start = hit;
    while start > 0 && word_class(cells[start - 1].text) == class {
        start -= 1;
    }
    let mut end = hit;
    while end + 1 < cells.len() && word_class(cells[end + 1].text) == class {
        end += 1;
    }
    Some((
        (cells[start].start_col, cells[start].start_utf16),
        (cells[end].end_col, cells[end].end_utf16),
    ))
}

fn merge_ranges((a_start, a_end): (Mark, Mark), (b_start, b_end): (Mark, Mark)) -> (Mark, Mark) {
    let start = if a_start.key() <= b_start.key() {
        a_start
    } else {
        b_start
    };
    let end = if a_end.key() >= b_end.key() {
        a_end
    } else {
        b_end
    };
    (start, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_offsets_include_combining_text_and_wide_cells() {
        let (link, backend) = TerminalLink::pair(4, 20);
        backend.feed("a\u{0301}b界c\r\n".as_bytes());
        let snapshot = link.snapshot();
        let row = &snapshot.rows[0];
        let first = mark_offsets(row, 1);
        let last = mark_offsets(row, 3);
        assert_eq!(first, (1, 2));
        assert_eq!(last, (4, 4));
        assert_eq!(link.selection_text((0, first.1), (0, last.1)), "b界");
    }

    #[test]
    fn word_selection_segments_paths_identifiers_cjk_and_punctuation() {
        let (link, backend) = TerminalLink::pair(4, 80);
        backend.feed("root@192.168.1.10:~/app/config.toml key=\"value\"\r\n".as_bytes());
        backend.feed("错误: 打开文件/tmp/test.txt失败\r\n".as_bytes());
        let snapshot = link.snapshot();

        let pick = |row_idx: usize, col: usize| {
            let (start, end) = word_bounds(&snapshot.rows[row_idx], col).expect("word hit");
            link.selection_text((row_idx, start.1), (row_idx, end.1))
        };

        // Row 0: user, host IP, path, key, quoted value, punctuation, whitespace
        assert_eq!(pick(0, 1), "root");
        assert_eq!(pick(0, 4), "@");
        assert_eq!(pick(0, 8), "192.168.1.10");
        assert_eq!(pick(0, 17), ":");
        assert_eq!(pick(0, 22), "~/app/config.toml");
        assert_eq!(pick(0, 35), " ");
        assert_eq!(pick(0, 37), "key");
        assert_eq!(pick(0, 40), "\"");
        assert_eq!(pick(0, 43), "value");
        assert!(word_bounds(&snapshot.rows[0], 60).is_none());

        // Row 1: wide CJK characters (each 2 cols wide) separated from ASCII paths and punctuation
        assert_eq!(pick(1, 0), "错误");
        assert_eq!(pick(1, 3), "错误"); // right half of 2nd wide char '误'
        assert_eq!(pick(1, 4), ":");
        assert_eq!(pick(1, 6), "打开文件");
        assert_eq!(pick(1, 13), "打开文件"); // right half of '件'
        assert_eq!(pick(1, 16), "/tmp/test.txt");
        assert_eq!(pick(1, 27), "失败");
    }

    #[test]
    fn word_selection_handles_combining_marks_and_backward_drag_merge() {
        let (link, backend) = TerminalLink::pair(4, 40);
        backend.feed("a\u{0301}bc def\r\n".as_bytes());
        let snapshot = link.snapshot();
        let row = &snapshot.rows[0];

        let (s1, e1) = word_bounds(row, 1).expect("first word");
        assert_eq!(s1, (0, 0));
        assert_eq!(e1, (3, 4));
        assert_eq!(link.selection_text((0, s1.1), (0, e1.1)), "a\u{0301}bc");

        let (s2, e2) = word_bounds(row, 5).expect("second word");
        assert_eq!(link.selection_text((0, s2.1), (0, e2.1)), "def");

        // Double-click "def", then drag backward onto "a\u{0301}bc" keeps both words selected.
        let anchor = (
            Mark {
                row: 0,
                column: s2.0,
                utf16: s2.1,
            },
            Mark {
                row: 0,
                column: e2.0,
                utf16: e2.1,
            },
        );
        let target = (
            Mark {
                row: 0,
                column: s1.0,
                utf16: s1.1,
            },
            Mark {
                row: 0,
                column: e1.0,
                utf16: e1.1,
            },
        );
        let merged = merge_ranges(anchor, target);
        assert_eq!(
            link.selection_text(
                (merged.0.row, merged.0.utf16),
                (merged.1.row, merged.1.utf16)
            ),
            "a\u{0301}bc def"
        );
    }
}
