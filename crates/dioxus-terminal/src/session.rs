//! The screen and the channels between a terminal widget and whatever feeds it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use tokio::sync::{mpsc, watch};
use vt100::Callbacks;

use crate::find::{
    CellText, Line, Match, all_text, find_matches, is_in_view, scroll_offset_for, visible_highlights,
};
use crate::render::{Snapshot, snapshot_of};

/// Lines of history kept above the visible screen.
const SCROLLBACK_LINES: usize = 5000;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// What the user did that the transport has to know about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// Bytes typed or pasted.
    Data(Vec<u8>),
    /// The visible area changed size.
    Resize { rows: u16, cols: u16 },
}

/// Answers the questions programs ask a terminal ("where is the cursor?").
#[derive(Default)]
struct Replies {
    out: Vec<u8>,
}

impl Callbacks for Replies {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        _i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        let first = params.first().and_then(|param| param.first()).copied().unwrap_or(0);
        if let Some(reply) = reply_for(i1, first, c, screen.cursor_position()) {
            self.out.extend_from_slice(&reply);
        }
    }
}

/// The answer to a status query, if `ESC [ i1 first c` is one.
fn reply_for(i1: Option<u8>, first: u16, c: char, cursor: (u16, u16)) -> Option<Vec<u8>> {
    match (i1, c, first) {
        (None, 'n', 5) => Some(b"\x1b[0n".to_vec()),
        (None, 'n', 6) => Some(format!("\x1b[{};{}R", cursor.0 + 1, cursor.1 + 1).into_bytes()),
        (None, 'c', 0) => Some(b"\x1b[?62;c".to_vec()),
        (Some(b'>'), 'c', 0) => Some(b"\x1b[>0;0;0c".to_vec()),
        _ => None,
    }
}

/// The search in progress, if any.
#[derive(Default)]
struct FindSession {
    query: String,
    matches: Vec<Match>,
    /// Index into `matches` of the hit in focus.
    current: usize,
    /// Lines above the live screen when `matches` was computed.
    history: usize,
    /// The content version `matches` belongs to; `None` when it must be computed.
    stamp: Option<u64>,
}

/// Where the search stands, for display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FindSummary {
    /// 1-based index of the hit in focus; 0 when there is none.
    pub current: usize,
    pub total: usize,
}

/// The local history available to the view, measured in terminal rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollState {
    /// Rows above the live screen (at most 5000).
    pub history: usize,
    /// Rows the view is above the live screen; zero follows new output.
    pub offset: usize,
}

struct Shared {
    id: u64,
    /// Bumped whenever the text on the screen or its size changes (not when only the view scrolls).
    content: AtomicU64,
    find: Mutex<FindSession>,
    parser: Mutex<vt100::Parser<Replies>>,
    redraw: watch::Sender<u64>,
    input: mpsc::UnboundedSender<Input>,
}

impl Shared {
    fn screen(&self) -> MutexGuard<'_, vt100::Parser<Replies>> {
        self.parser.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn find_session(&self) -> MutexGuard<'_, FindSession> {
        self.find.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn content_changed(&self) {
        self.content.fetch_add(1, Ordering::Relaxed);
    }

    /// Recomputes the hits if the screen changed since they were found.
    fn refresh_find(&self, parser: &mut vt100::Parser<Replies>, find: &mut FindSession) {
        if find.query.is_empty() {
            find.matches.clear();
            find.current = 0;
            return;
        }
        let stamp = self.content.load(Ordering::Relaxed);
        if find.stamp == Some(stamp) {
            return;
        }
        let (history, lines) = collect_lines(parser.screen_mut());
        find.matches = find_matches(&lines, &find.query);
        find.history = history;
        find.stamp = Some(stamp);
        find.current = find.current.min(find.matches.len().saturating_sub(1));
    }

    /// Scrolls the view to the hit in focus unless it is already visible.
    fn reveal_current(parser: &mut vt100::Parser<Replies>, find: &FindSession) {
        let Some(hit) = find.matches.get(find.current) else {
            return;
        };
        let screen = parser.screen_mut();
        let rows = screen.size().0;
        if !is_in_view(hit.line, find.history, screen.scrollback(), rows) {
            screen.set_scrollback(scroll_offset_for(hit.line, find.history, rows));
        }
    }

    fn request_redraw(&self) {
        self.redraw.send_modify(|version| *version = version.wrapping_add(1));
    }
}

/// The widget's side: what is on the screen, and where the user's input goes.
/// Cloning is cheap; every clone shows the same terminal.
#[derive(Clone)]
pub struct TerminalLink {
    shared: Arc<Shared>,
}

impl PartialEq for TerminalLink {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }
}

impl std::fmt::Debug for TerminalLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalLink").field("id", &self.shared.id).finish_non_exhaustive()
    }
}

/// The transport's side: feed it what the remote end sent, read what the user typed.
/// It does not keep the terminal alive: once every [`TerminalLink`] is dropped,
/// [`next_input`](Self::next_input) returns `None` and the transport should close.
pub struct TerminalBackend {
    shared: Weak<Shared>,
    input: mpsc::UnboundedReceiver<Input>,
}

impl TerminalLink {
    /// A blank screen of `rows` x `cols` and the two ends that talk to it.
    #[must_use]
    pub fn pair(rows: u16, cols: u16) -> (Self, TerminalBackend) {
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (redraw, _) = watch::channel(0);
        let shared = Arc::new(Shared {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            content: AtomicU64::new(0),
            find: Mutex::new(FindSession::default()),
            parser: Mutex::new(vt100::Parser::new_with_callbacks(
                rows.max(1),
                cols.max(2),
                SCROLLBACK_LINES,
                Replies::default(),
            )),
            redraw,
            input: input_tx,
        });
        let backend = TerminalBackend { shared: Arc::downgrade(&shared), input: input_rx };
        (Self { shared }, backend)
    }

    /// Identifies this terminal in the page (element ids).
    #[must_use]
    pub fn id(&self) -> u64 {
        self.shared.id
    }

    /// Changes whenever the screen does.
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.shared.redraw.subscribe()
    }

    /// What to draw now.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.snapshot_with_scroll().0
    }

    /// The row identities and rendered contents must come from the same frame.
    pub fn snapshot_with_scroll(&self) -> (Snapshot, ScrollState) {
        let mut parser = self.shared.screen();
        let mut find = self.shared.find_session();
        let highlights = if find.query.is_empty() {
            Vec::new()
        } else {
            self.shared.refresh_find(&mut parser, &mut find);
            let screen = parser.screen();
            visible_highlights(&find.matches, Some(find.current), find.history, screen.scrollback(), screen.size().0)
        };
        let snapshot = snapshot_of(parser.screen(), &highlights);
        let scroll = scroll_state_of(parser.screen_mut());
        (snapshot, scroll)
    }

    /// Everything on the terminal, history included, as plain text.
    #[must_use]
    pub fn all_text(&self) -> String {
        let mut parser = self.shared.screen();
        let (_, lines) = collect_lines(parser.screen_mut());
        all_text(&lines)
    }

    /// Reads a selection across virtualized rows. Offsets count UTF-16 code units,
    /// like DOM ranges, rather than terminal columns or UTF-8 bytes.
    pub fn selection_text(&self, start: (usize, usize), end: (usize, usize)) -> String {
        let (start, end) = if start <= end { (start, end) } else { (end, start) };
        let mut parser = self.shared.screen();
        let screen = parser.screen_mut();
        let original = screen.scrollback();
        screen.set_scrollback(usize::MAX);
        let history = screen.scrollback();
        let (rows, cols) = screen.size();
        let last = end.0.min(history + usize::from(rows) - 1);
        let mut text = String::new();
        for index in start.0..=last {
            let row = if index < history {
                screen.set_scrollback(history - index);
                0
            } else {
                screen.set_scrollback(0);
                (index - history) as u16
            };
            let line: String = row_cells(screen, row, cols).iter().map(|cell| cell.text.as_str()).collect();
            let utf16: Vec<u16> = line.encode_utf16().collect();
            let from = if index == start.0 { start.1.min(utf16.len()) } else { 0 };
            let to = if index == end.0 { end.1.min(utf16.len()) } else { utf16.len() };
            if index != start.0 {
                text.push('\n');
            }
            text.push_str(&String::from_utf16_lossy(&utf16[from..to]));
        }
        screen.set_scrollback(original);
        text
    }

    /// Starts (or changes) the search, and brings the latest hit into view.
    pub fn set_find(&self, query: &str) {
        {
            let mut parser = self.shared.screen();
            let mut find = self.shared.find_session();
            find.query = query.to_string();
            find.stamp = None;
            find.current = usize::MAX;
            self.shared.refresh_find(&mut parser, &mut find);
            Shared::reveal_current(&mut parser, &find);
        }
        self.shared.request_redraw();
    }

    /// Moves to the next (or previous) hit, wrapping around.
    pub fn find_step(&self, forward: bool) {
        {
            let mut parser = self.shared.screen();
            let mut find = self.shared.find_session();
            self.shared.refresh_find(&mut parser, &mut find);
            let total = find.matches.len();
            if total == 0 {
                return;
            }
            find.current = if forward { (find.current + 1) % total } else { (find.current + total - 1) % total };
            Shared::reveal_current(&mut parser, &find);
        }
        self.shared.request_redraw();
    }

    /// Ends the search and removes its highlights.
    pub fn clear_find(&self) {
        {
            let mut find = self.shared.find_session();
            *find = FindSession::default();
        }
        self.shared.request_redraw();
    }

    /// How many hits there are and which one is in focus.
    #[must_use]
    pub fn find_summary(&self) -> FindSummary {
        let mut parser = self.shared.screen();
        let mut find = self.shared.find_session();
        self.shared.refresh_find(&mut parser, &mut find);
        let total = find.matches.len();
        FindSummary { current: if total == 0 { 0 } else { find.current + 1 }, total }
    }

    /// Sends bytes the user produced and snaps the view back to the live screen.
    pub fn send(&self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        self.shared.screen().screen_mut().set_scrollback(0);
        // A closed transport simply drops the input.
        let _ = self.shared.input.send(Input::Data(bytes));
        self.shared.request_redraw();
    }

    /// Sends pasted text, as a bracketed paste when the program asked for it.
    pub fn paste(&self, text: &str) {
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        let bytes = if self.bracketed_paste() {
            let mut wrapped = b"\x1b[200~".to_vec();
            wrapped.extend_from_slice(text.as_bytes());
            wrapped.extend_from_slice(b"\x1b[201~");
            wrapped
        } else {
            text.into_bytes()
        };
        self.send(bytes);
    }

    /// Resizes the screen to the area the widget now covers and tells the transport.
    pub fn resize(&self, rows: u16, cols: u16) {
        let (rows, cols) = (rows.max(1), cols.max(2));
        {
            let mut parser = self.shared.screen();
            if parser.screen().size() == (rows, cols) {
                return;
            }
            parser.screen_mut().set_size(rows, cols);
        }
        self.shared.content_changed();
        let _ = self.shared.input.send(Input::Resize { rows, cols });
        self.shared.request_redraw();
    }

    /// Moves the view `lines` up (positive) or down into history. Returns whether it moved.
    pub fn scroll(&self, lines: i32) -> bool {
        let mut parser = self.shared.screen();
        let screen = parser.screen_mut();
        let current = screen.scrollback();
        let wanted = (i64::try_from(current).unwrap_or(0) + i64::from(lines)).clamp(0, SCROLLBACK_LINES as i64);
        screen.set_scrollback(usize::try_from(wanted).unwrap_or(0));
        let moved = screen.scrollback() != current;
        drop(parser);
        if moved {
            self.shared.request_redraw();
        }
        moved
    }

    /// Current history and position without walking or copying its contents.
    #[must_use]
    pub fn scroll_state(&self) -> ScrollState {
        scroll_state_of(self.shared.screen().screen_mut())
    }

    /// Shows `offset` rows above the live screen, clamped to available history.
    /// Zero returns to following output. This never sends input to the transport.
    pub fn scroll_to(&self, offset: usize) -> bool {
        let mut parser = self.shared.screen();
        let screen = parser.screen_mut();
        let current = screen.scrollback();
        screen.set_scrollback(offset);
        let moved = screen.scrollback() != current;
        drop(parser);
        if moved {
            self.shared.request_redraw();
        }
        moved
    }

    /// Whether a full-screen program (vim, less) has taken over the display.
    #[must_use]
    pub fn alternate_screen(&self) -> bool {
        self.shared.screen().screen().alternate_screen()
    }

    /// Whether the program asked for arrow keys as `ESC O x`.
    #[must_use]
    pub fn application_cursor(&self) -> bool {
        self.shared.screen().screen().application_cursor()
    }

    /// Whether the program asked for pasted text to be bracketed.
    #[must_use]
    pub fn bracketed_paste(&self) -> bool {
        self.shared.screen().screen().bracketed_paste()
    }
}

fn scroll_state_of(screen: &mut vt100::Screen) -> ScrollState {
    let offset = screen.scrollback();
    screen.set_scrollback(usize::MAX);
    let history = screen.scrollback();
    screen.set_scrollback(offset);
    ScrollState { history, offset }
}

impl TerminalBackend {
    /// Shows bytes the remote end sent. Returns `false` once the widget side is gone.
    pub fn feed(&self, bytes: &[u8]) -> bool {
        let Some(shared) = self.shared.upgrade() else {
            return false;
        };
        let replies = {
            let mut parser = shared.screen();
            parser.process(bytes);
            std::mem::take(&mut parser.callbacks_mut().out)
        };
        if !replies.is_empty() {
            let _ = shared.input.send(Input::Data(replies));
        }
        shared.content_changed();
        shared.request_redraw();
        true
    }

    /// Shows bytes on a fresh row below everything already on the screen, wherever the
    /// cursor happens to be: a notice appended to the end of the output, not written over it.
    pub fn feed_below_content(&self, bytes: &[u8]) -> bool {
        let Some(shared) = self.shared.upgrade() else {
            return false;
        };
        {
            let mut parser = shared.screen();
            let (row, scroll) = row_below_content(parser.screen());
            let mut position = format!("\x1b[{};1H", row + 1).into_bytes();
            if scroll {
                position.push(b'\n');
            }
            parser.process(&position);
        }
        self.feed(bytes)
    }

    /// The next thing the user did, or `None` when the terminal has been closed.
    pub async fn next_input(&mut self) -> Option<Input> {
        self.input.recv().await
    }

    /// The screen size at this moment.
    #[must_use]
    pub fn size(&self) -> Option<(u16, u16)> {
        self.shared.upgrade().map(|shared| shared.screen().screen().size())
    }
}

/// The row a new line goes on: the first one after the last that shows anything, and
/// whether the screen must scroll to make room (the last row is in use).
fn row_below_content(screen: &vt100::Screen) -> (u16, bool) {
    let (rows, cols) = screen.size();
    let last_used = (0..rows).rev().find(|row| (0..cols).any(|col| screen.cell(*row, col).is_some_and(vt100::Cell::has_contents)));
    match last_used {
        None => (0, false),
        Some(row) if row + 1 < rows => (row + 1, false),
        Some(_) => (rows - 1, true),
    }
}

fn row_cells(screen: &vt100::Screen, row: u16, cols: u16) -> Line {
    let mut cells: Line = Vec::new();
    for col in 0..cols {
        let Some(cell) = screen.cell(row, col) else {
            continue;
        };
        if cell.is_wide_continuation() {
            continue;
        }
        let text = if cell.has_contents() { cell.contents().to_string() } else { " ".to_string() };
        cells.push(CellText { text, col, width: if cell.is_wide() { 2 } else { 1 } });
    }
    while cells.last().is_some_and(|cell| cell.text == " ") {
        cells.pop();
    }
    cells
}

/// Every line, oldest first, and how many of them lie above the live screen.
/// Moves the view through the history to read it and puts it back where it was.
fn collect_lines(screen: &mut vt100::Screen) -> (usize, Vec<Line>) {
    let original = screen.scrollback();
    screen.set_scrollback(usize::MAX);
    let history = screen.scrollback();
    let (rows, cols) = screen.size();
    let mut lines = Vec::with_capacity(history + usize::from(rows));
    // With the view `offset` lines up, its top row is line `history - offset`.
    for offset in (1..=history).rev() {
        screen.set_scrollback(offset);
        lines.push(row_cells(screen, 0, cols));
    }
    screen.set_scrollback(0);
    for row in 0..rows {
        lines.push(row_cells(screen, row, cols));
    }
    screen.set_scrollback(original);
    (history, lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(link: &TerminalLink) -> String {
        link.snapshot()
            .rows
            .iter()
            .map(|row| row.iter().map(|run| run.text.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[tokio::test]
    async fn fed_bytes_appear_on_the_screen() {
        let (link, backend) = TerminalLink::pair(3, 20);
        assert!(backend.feed(b"hello\r\nworld"));
        let text = text_of(&link);
        assert!(text.starts_with("hello\nworld"), "{text:?}");
    }

    #[tokio::test]
    async fn typed_bytes_reach_the_backend_in_order() {
        let (link, mut backend) = TerminalLink::pair(3, 20);
        link.send(b"ls\r".to_vec());
        link.resize(10, 40);
        assert_eq!(backend.next_input().await, Some(Input::Data(b"ls\r".to_vec())));
        assert_eq!(backend.next_input().await, Some(Input::Resize { rows: 10, cols: 40 }));
        assert_eq!(backend.size(), Some((10, 40)));
    }

    #[tokio::test]
    async fn an_unchanged_size_is_not_reported() {
        let (link, mut backend) = TerminalLink::pair(3, 20);
        link.resize(3, 20);
        link.send(b"x".to_vec());
        assert_eq!(backend.next_input().await, Some(Input::Data(b"x".to_vec())));
    }

    #[tokio::test]
    async fn dropping_every_link_closes_the_backend() {
        let (link, mut backend) = TerminalLink::pair(3, 20);
        let clone = link.clone();
        drop(link);
        assert!(backend.feed(b"still open"));
        drop(clone);
        assert!(!backend.feed(b"gone"));
        assert_eq!(backend.next_input().await, None);
    }

    #[tokio::test]
    async fn a_redraw_is_announced_for_every_change() {
        let (link, backend) = TerminalLink::pair(3, 20);
        let mut changes = link.subscribe();
        backend.feed(b"x");
        assert!(changes.changed().await.is_ok());
    }

    #[tokio::test]
    async fn pasted_text_is_bracketed_only_when_asked() {
        let (link, mut backend) = TerminalLink::pair(3, 20);
        link.paste("a\nb");
        assert_eq!(backend.next_input().await, Some(Input::Data(b"a\rb".to_vec())));
        backend.feed(b"\x1b[?2004h");
        link.paste("c");
        assert_eq!(backend.next_input().await, Some(Input::Data(b"\x1b[200~c\x1b[201~".to_vec())));
    }

    #[tokio::test]
    async fn history_can_be_scrolled_and_typing_returns_to_the_end() {
        let (link, backend) = TerminalLink::pair(2, 10);
        for line in 0..20 {
            backend.feed(format!("line{line}\r\n").as_bytes());
        }
        let live = text_of(&link);
        assert!(link.scroll(5));
        let scrolled = text_of(&link);
        assert_ne!(scrolled, live);
        link.send(b"x".to_vec());
        assert_eq!(text_of(&link), live);
        assert!(!link.scroll(-1), "already at the live screen");
    }

    #[test]
    fn absolute_scrolling_clamps_and_does_not_send_input_or_redraw_unchanged_views() {
        let (link, mut backend) = TerminalLink::pair(4, 20);
        assert_eq!(link.scroll_state(), ScrollState { history: 0, offset: 0 });
        let output: String = (0..30).map(|line| format!("line{line}\r\n")).collect();
        backend.feed(output.as_bytes());
        let live = text_of(&link);
        let history = link.scroll_state().history;
        assert!(history > 5);
        assert!(link.scroll_to(usize::MAX));
        assert_eq!(link.scroll_state(), ScrollState { history, offset: history });
        let oldest = text_of(&link);
        assert_ne!(oldest, live);
        assert_eq!(link.scroll_state().offset, history);
        assert_eq!(text_of(&link), oldest, "reading scrollbar state must not move the view");
        assert!(link.scroll_to(5));
        let mut redraw = link.subscribe();
        assert!(!link.scroll_to(5));
        assert!(!redraw.has_changed().unwrap());
        assert!(link.scroll_to(0));
        assert!(redraw.has_changed().unwrap());
        redraw.borrow_and_update();
        assert_eq!(text_of(&link), live);
        assert!(backend.input.try_recv().is_err(), "scrolling is local, not shell input");
    }

    #[test]
    fn scrollbar_position_tracks_output_resize_and_alternate_screens() {
        let (link, backend) = TerminalLink::pair(4, 20);
        let output: String = (0..30).map(|line| format!("line{line}\r\n")).collect();
        backend.feed(output.as_bytes());
        link.scroll_to(5);
        let before = link.scroll_state();
        let viewed = text_of(&link);
        backend.feed(b"new output\r\n");
        let after = link.scroll_state();
        assert_eq!(after.history - after.offset, before.history - before.offset);
        assert_eq!(text_of(&link), viewed, "new output must not displace a history view");
        link.resize(6, 20);
        let resized = link.scroll_state();
        assert!(resized.offset <= resized.history);
        backend.feed(b"\x1b[?1049h");
        assert_eq!(link.scroll_state(), ScrollState { history: 0, offset: 0 });
        assert!(!link.scroll_to(usize::MAX));
        backend.feed(b"\x1b[?1049l");
        assert!(link.scroll_state().history > 0, "the main screen keeps its history");
        link.send(b"x".to_vec());
        assert_eq!(link.scroll_state().offset, 0);
        backend.feed(b"latest output\r\n");
        assert_eq!(link.scroll_state().offset, 0, "the live screen follows output");
        assert!(text_of(&link).contains("latest output"));
        backend.feed(b"\x1bc");
        assert_eq!(link.scroll_state(), ScrollState { history: 0, offset: 0 });
    }

    #[test]
    fn scrollbar_range_stops_at_the_history_limit() {
        let (link, backend) = TerminalLink::pair(4, 20);
        let output: String = (0..SCROLLBACK_LINES + 50).map(|line| format!("line{line}\r\n")).collect();
        backend.feed(output.as_bytes());
        assert_eq!(link.scroll_state().history, SCROLLBACK_LINES);
        link.scroll_to(usize::MAX);
        backend.feed(b"another line\r\n");
        assert_eq!(link.scroll_state(), ScrollState { history: SCROLLBACK_LINES, offset: SCROLLBACK_LINES });
    }

    #[test]
    fn status_queries_are_answered() {
        assert_eq!(reply_for(None, 6, 'n', (4, 9)), Some(b"\x1b[5;10R".to_vec()));
        assert_eq!(reply_for(None, 5, 'n', (0, 0)), Some(b"\x1b[0n".to_vec()));
        assert_eq!(reply_for(None, 0, 'c', (0, 0)), Some(b"\x1b[?62;c".to_vec()));
        assert_eq!(reply_for(Some(b'?'), 1, 'h', (0, 0)), None);
    }

    #[tokio::test]
    async fn a_notice_goes_below_the_last_line_not_where_the_cursor_is() {
        let (link, backend) = TerminalLink::pair(6, 20);
        backend.feed(b"one\r\ntwo\r\nthree");
        // The cursor is moved back to the top, as a redrawn prompt might leave it.
        backend.feed(b"\x1b[1;1H");
        backend.feed_below_content(b"[closed]\r\n");
        assert!(text_of(&link).starts_with("one\ntwo\nthree\n[closed]"), "{:?}", text_of(&link));
    }

    #[tokio::test]
    async fn a_notice_on_a_full_screen_scrolls_it() {
        let (link, backend) = TerminalLink::pair(3, 20);
        backend.feed(b"a\r\nb\r\nc");
        backend.feed_below_content(b"[x]");
        let text = text_of(&link);
        assert!(text.starts_with("b\nc\n[x]"), "{text:?}");
    }

    #[tokio::test]
    async fn all_text_includes_history() {
        let (link, backend) = TerminalLink::pair(2, 10);
        for line in 0..6 {
            backend.feed(format!("line{line}\r\n").as_bytes());
        }
        assert_eq!(link.all_text(), "line0\nline1\nline2\nline3\nline4\nline5");
        assert!(!link.scroll(-1), "reading history leaves the view where it was");
    }

    #[test]
    fn selection_reads_unseen_rows_without_changing_the_view_or_sending_input() {
        let (link, mut backend) = TerminalLink::pair(3, 80);
        backend.feed("zero\r\n选中🙂 alpha\r\n\x1b[31msecond\x1b[0m\r\n\r\nduplicate\r\nduplicate\r\nsix 终点\r\nseven\r\neight".as_bytes());
        link.scroll_to(3);
        let before = link.scroll_state();
        let visible = text_of(&link);
        let redraw = link.subscribe();
        let expected = "中🙂 alpha\nsecond\n\nduplicate\nduplicate\nsix";
        assert_eq!(link.selection_text((1, 1), (6, 3)), expected);
        assert_eq!(link.selection_text((6, 3), (1, 1)), expected, "either drag direction uses the same buffer range");
        assert_eq!(link.scroll_state(), before);
        assert_eq!(text_of(&link), visible);
        assert!(!redraw.has_changed().unwrap());
        assert!(backend.input.try_recv().is_err());
    }

    #[test]
    fn selection_offsets_match_dom_utf16_instead_of_terminal_columns() {
        let (link, backend) = TerminalLink::pair(2, 40);
        backend.feed("A🙂中e\u{301}Z".as_bytes());
        assert_eq!(link.selection_text((0, 1), (0, 3)), "🙂");
        assert_eq!(link.selection_text((0, 3), (0, 6)), "中e\u{301}");
        assert_eq!(link.selection_text((0, 3), (0, usize::MAX)), "中e\u{301}Z");
        assert_eq!(link.selection_text((0, 6), (0, 6)), "");
        assert_eq!(link.selection_text((10, 0), (usize::MAX, usize::MAX)), "");
    }

    #[tokio::test]
    async fn searching_scrolls_to_a_hit_in_history_and_steps_through_hits() {
        let (link, backend) = TerminalLink::pair(2, 20);
        backend.feed(b"alpha\r\nneedle one\r\nbeta\r\ngamma\r\nneedle two\r\ndelta");
        link.set_find("needle");
        assert_eq!(link.find_summary(), FindSummary { current: 2, total: 2 });
        link.find_step(false);
        assert_eq!(link.find_summary(), FindSummary { current: 1, total: 2 });
        // The first hit is off the live screen, so the view moved up to show it.
        assert!(text_of(&link).contains("needle one"));
        link.find_step(true);
        assert_eq!(link.find_summary().current, 2);
        link.find_step(true);
        assert_eq!(link.find_summary().current, 1, "wraps around");
        link.clear_find();
        assert_eq!(link.find_summary(), FindSummary { current: 0, total: 0 });
    }

    #[tokio::test]
    async fn hits_follow_new_output() {
        let (link, backend) = TerminalLink::pair(2, 20);
        backend.feed(b"x");
        link.set_find("x");
        assert_eq!(link.find_summary().total, 1);
        backend.feed(b"\r\nxx");
        assert_eq!(link.find_summary().total, 3);
    }
}
