//! The Dioxus component that draws a [`TerminalLink`] and turns input into bytes for it.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use dioxus::prelude::*;
use serde::Deserialize;

use crate::clipboard::Clipboard;
use crate::keys::{KeyPress, encode_key};
use crate::render::{Found, Run, TermColor};
use crate::session::TerminalLink;
use crate::term::{Color, indexed_color};
use crate::theme::Theme;

/// Default monospace font stack. Real monospace families come first and by name: on some
/// systems the generic `monospace` resolves to a proportional CJK font, which makes
/// every column drift and the screen narrower than its box.
pub const DEFAULT_FONT_FAMILY: &str = "JetBrains Mono, Cascadia Mono, Fira Code, Source Code Pro, \
    DejaVu Sans Mono, Liberation Mono, Adwaita Mono, Noto Sans Mono, Menlo, Monaco, Consolas, \
    Courier New, ui-monospace, monospace";

/// Redraws are at most this far apart, so a burst of output costs one render.
const REDRAW_INTERVAL: Duration = Duration::from_millis(16);

/// Mouse wheel notches move the view this many lines.
const WHEEL_LINES: i32 = 3;

/// The words the widget shows, so the application can translate them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Labels {
    pub copy: String,
    pub copy_all: String,
    pub paste: String,
    pub find: String,
    pub find_placeholder: String,
    pub find_none: String,
    pub find_previous: String,
    pub find_next: String,
    pub find_close: String,
    pub scrollback: String,
    pub export: String,
}

impl Default for Labels {
    fn default() -> Self {
        Self {
            copy: "Copy".into(),
            copy_all: "Copy all".into(),
            paste: "Paste".into(),
            find: "Find".into(),
            find_placeholder: "Find in terminal".into(),
            find_none: "No results".into(),
            find_previous: "Previous".into(),
            find_next: "Next".into(),
            find_close: "Close".into(),
            scrollback: "Terminal history".into(),
            export: "Export to file".into(),
        }
    }
}

/// Props of [`Terminal`].
#[derive(Props, Clone, PartialEq)]
pub struct TerminalProps {
    /// The terminal to show.
    pub link: TerminalLink,
    /// Colors.
    #[props(default)]
    pub theme: Theme,
    /// Font size in pixels.
    #[props(default = 13)]
    pub font_size: u16,
    /// Font family.
    #[props(default = DEFAULT_FONT_FAMILY.to_string())]
    pub font_family: String,
    /// Words for the menu and the find bar.
    #[props(default)]
    pub labels: Labels,
    /// Receives a plain-text snapshot, including history, when export is chosen.
    /// The host application chooses where and how to save it.
    #[props(default)]
    pub on_export: Option<EventHandler<String>>,
    /// Extra CSS class for the outer element.
    #[props(default)]
    pub class: String,
}

/// What the page script reports.
#[derive(Debug, Deserialize)]
#[serde(tag = "t", rename_all = "lowercase")]
enum Message {
    Size { rows: u16, cols: u16 },
    Key(KeyPress),
    Text { text: String, paste: bool },
    Copy { text: String },
    CopyRange { start: TextPoint, end: TextPoint },
    Paste,
    Export,
    Wheel { lines: i32 },
    /// Absolute distance above the live screen, selected with the scrollbar.
    Scroll { offset: usize, seq: u64 },
    /// The context menu was asked for; positions are relative to the terminal's box.
    Menu { x: f64, y: f64, width: f64, height: f64, selection: String, #[serde(default)] range: Option<TextRange> },
    /// The find shortcut was pressed.
    Find,
}

/// Buffer row and UTF-16 offset, matching the browser's text positions.
#[derive(Debug, Deserialize)]
struct TextPoint {
    row: usize,
    offset: usize,
}

#[derive(Debug, Deserialize)]
struct TextRange {
    start: TextPoint,
    end: TextPoint,
}

impl TextRange {
    fn text(&self, link: &TerminalLink) -> String {
        link.selection_text((self.start.row, self.start.offset), (self.end.row, self.end.offset))
    }
}

/// Where the context menu is, and what was selected when it opened.
#[derive(Debug, Clone, PartialEq)]
struct MenuAt {
    x: f64,
    y: f64,
    selection: String,
}

/// The widget's own interface state, which the page script's messages may change.
#[derive(Clone, Copy)]
struct Ui {
    menu: Signal<Option<MenuAt>>,
    find_open: Signal<bool>,
    scroll_seq: Signal<u64>,
    on_export: Option<EventHandler<String>>,
}

/// Menu size the pop-up is kept inside the terminal with.
const MENU_WIDTH: f64 = 170.0;
const MENU_HEIGHT: f64 = 150.0;

/// Runs in the page: measures the cell size, keeps the terminal fitted to its box,
/// and forwards keys, composed text, pastes and wheel turns. Keys are reported
/// raw (`KeyboardEvent.key` and modifiers); the Rust side turns them into bytes.
const PAGE_SCRIPT: &str = r#"
const id = await dioxus.recv();
const root = document.getElementById('term-' + id);
const probe = document.getElementById('term-probe-' + id);
const input = document.getElementById('term-input-' + id);
const screen = document.getElementById('term-screen-' + id);
const scrollbar = document.getElementById('term-scroll-' + id);
const scrollspace = scrollbar?.firstElementChild;
if (!root || !probe || !input || !screen || !scrollbar || !scrollspace) { return; }

// Browser ranges belong to DOM nodes, but visible terminal rows are virtualized.
// Remember buffer rows and UTF-16 text positions, then project just the visible
// part after a redraw. A drag keeps its original anchor even when that row leaves
// the DOM. Ranges spanning unseen rows are read from the terminal buffer in Rust.
let savedSelection = null;
let drag = null;
let selectedAtRightDown = null;
let selectionHistory = Number(scrollbar.dataset.history) || 0;
const ownSelection = () => {
    const selection = window.getSelection();
    return selection && selection.rangeCount
        && screen.contains(selection.anchorNode) && screen.contains(selection.focusNode)
        ? selection : null;
};
const clearSelection = () => {
    savedSelection = null;
    drag?.events.abort();
    drag = null;
    selectedAtRightDown = null;
    ownSelection()?.removeAllRanges();
};
const selectionText = () => savedSelection?.text || ownSelection()?.toString() || '';
const selectionRange = () => savedSelection && savedSelection.text === null
    ? { start: savedSelection.start, end: savedSelection.end } : null;
const hasSelection = () => savedSelection !== null || selectionText() !== '';
const selectionPayload = () => ({ selection: selectionText(), range: selectionRange() });
const visibleRows = () => [...screen.querySelectorAll('.term-row')];
const comparePoints = (a, b) => a.row - b.row || a.offset - b.offset;
const textPoint = (node, offset, end) => {
    if (node === screen) {
        const children = [...screen.childNodes];
        const row = (end ? children.slice(0, offset).reverse() : children.slice(offset))
            .find(child => child.nodeType === Node.ELEMENT_NODE && child.classList.contains('term-row'));
        return row ? { row: Number(row.dataset.termRow), offset: end ? row.textContent.length : 0 } : null;
    }
    const row = (node?.nodeType === Node.TEXT_NODE ? node.parentElement : node)?.closest?.('.term-row');
    if (!row || !screen.contains(row)) { return null; }
    const prefix = document.createRange();
    prefix.selectNodeContents(row);
    prefix.setEnd(node, offset);
    return { row: Number(row.dataset.termRow), offset: prefix.toString().length };
};
const pointAt = (x, y) => {
    const rows = visibleRows();
    const row = rows.find(row => y < row.getBoundingClientRect().bottom) || rows.at(-1);
    if (!row) { return null; }
    const box = row.getBoundingClientRect();
    x = Math.max(box.left, Math.min(x, box.right - 1));
    y = Math.max(box.top, Math.min(y, box.bottom - 1));
    const caret = document.caretPositionFromPoint?.(x, y);
    const range = !caret && document.caretRangeFromPoint?.(x, y);
    const point = caret ? textPoint(caret.offsetNode, caret.offset, false)
        : range ? textPoint(range.startContainer, range.startOffset, false) : null;
    return point?.row === Number(row.dataset.termRow) ? point
        : { row: Number(row.dataset.termRow), offset: x <= box.left ? 0 : row.textContent.length };
};
const rememberSelection = () => {
    const selection = ownSelection();
    if (!selection || selection.isCollapsed) { savedSelection = null; return; }
    const range = selection.getRangeAt(0);
    const start = textPoint(range.startContainer, range.startOffset, false);
    const end = textPoint(range.endContainer, range.endOffset, true);
    if (!start || !end) { savedSelection = null; return; }
    const rows = new Map(visibleRows()
        .filter(row => Number(row.dataset.termRow) >= start.row && Number(row.dataset.termRow) <= end.row)
        .map(row => [Number(row.dataset.termRow), row.textContent]));
    savedSelection = { start, end, rows, text: selection.toString() };
};
const beginDragScroll = () => {
    if (!drag || drag.scrolled) { return; }
    const selection = ownSelection();
    drag.anchor = selection && !selection.isCollapsed
        ? textPoint(selection.anchorNode, selection.anchorOffset, false) || drag.anchor : drag.anchor;
    drag.scrolled = true;
};
const updateDragSelection = () => {
    if (!drag?.scrolled) { return; }
    const focus = pointAt(drag.x, drag.y);
    if (!focus || !drag.anchor) { return; }
    const [start, end] = comparePoints(drag.anchor, focus) <= 0 ? [drag.anchor, focus] : [focus, drag.anchor];
    savedSelection = comparePoints(start, end) === 0 ? null : { start, end, rows: drag.rows, text: null };
};
const projectSelection = () => {
    const history = Number(scrollbar.dataset.history) || 0;
    if (history < selectionHistory) { clearSelection(); }
    selectionHistory = history;
    if (drag) {
        if (Number(screen.firstElementChild?.dataset.termRow) !== drag.firstRow) { drag.scrolled = true; }
        if (!drag.scrolled) { return; }
        updateDragSelection();
    }
    if (!savedSelection) {
        if (drag?.scrolled) { ownSelection()?.removeAllRanges(); }
        return;
    }
    const selection = window.getSelection();
    const active = document.activeElement;
    // A background terminal must not take selection away from another pane or input.
    if (active !== input && active?.matches('input, textarea, [contenteditable=true]')) { return; }
    if (!drag && selection && !selection.isCollapsed && !ownSelection()) { savedSelection = null; return; }
    const rows = visibleRows().filter(row => {
        const index = Number(row.dataset.termRow);
        return index >= savedSelection.start.row && index <= savedSelection.end.row;
    });
    const selectedPart = (text, index) => text.slice(index === savedSelection.start.row ? savedSelection.start.offset : 0,
        index === savedSelection.end.row ? savedSelection.end.offset : undefined);
    if (rows.some(row => {
        const index = Number(row.dataset.termRow), previous = savedSelection.rows.get(index);
        return previous !== undefined && selectedPart(row.textContent, index) !== selectedPart(previous, index);
    })) {
        clearSelection(); // The selected buffer contents were overwritten or discarded.
        return;
    }
    for (const row of rows) { savedSelection.rows.set(Number(row.dataset.termRow), row.textContent); }
    if (savedSelection.text === null) {
        const parts = [];
        for (let index = savedSelection.start.row; index <= savedSelection.end.row; index++) {
            const text = savedSelection.rows.get(index);
            if (text === undefined) { break; }
            parts.push(selectedPart(text, index));
        }
        if (parts.length === savedSelection.end.row - savedSelection.start.row + 1) { savedSelection.text = parts.join('\n'); }
    }
    if (!rows.length || !selection) { ownSelection()?.removeAllRanges(); return; }
    const boundary = (row, offset) => {
        const text = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
        let node;
        while ((node = text.nextNode())) {
            if (offset <= node.length) { return [node, offset]; }
            offset -= node.length;
        }
        return [row, row.childNodes.length];
    };
    const first = rows[0], last = rows[rows.length - 1];
    const from = Number(first.dataset.termRow) === savedSelection.start.row ? savedSelection.start.offset : 0;
    const to = Number(last.dataset.termRow) === savedSelection.end.row ? savedSelection.end.offset : last.textContent.length;
    const [startNode, startOffset] = boundary(first, from), [endNode, endOffset] = boundary(last, to);
    const current = ownSelection()?.getRangeAt(0);
    if (current?.startContainer === startNode && current.startOffset === startOffset
        && current.endContainer === endNode && current.endOffset === endOffset) { return; }
    const range = document.createRange();
    range.setStart(startNode, startOffset);
    range.setEnd(endNode, endOffset);
    selection.removeAllRanges();
    selection.addRange(range);
};
const selectionObserver = new MutationObserver(projectSelection);
selectionObserver.observe(screen, { childList: true, characterData: true, subtree: true, attributes: true, attributeFilter: ['data-term-row'] });
selectionObserver.observe(scrollbar, { attributes: true, attributeFilter: ['data-history', 'data-offset'] });

let lastSize = '';
const fit = () => {
    const cell = probe.getBoundingClientRect();
    const style = getComputedStyle(root);
    const width = root.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
    const height = root.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom);
    if (cell.width <= 0 || cell.height <= 0 || width <= 0 || height <= 0) { return; }
    const cols = Math.max(2, Math.floor(width / (cell.width / probe.textContent.length)));
    const rows = Math.max(1, Math.floor(height / cell.height));
    const size = rows + 'x' + cols;
    if (size === lastSize) { return; }
    if (lastSize !== '') { clearSelection(); }
    lastSize = size;
    dioxus.send({ t: 'size', rows, cols });
};
// Report the size once the layout has stopped moving: a shell redraws its prompt on every
// size change, so a stream of intermediate sizes would leave a stream of prompts.
let fitTimer = null;
const fitSoon = () => {
    if (fitTimer) { clearTimeout(fitTimer); }
    fitTimer = setTimeout(fit, 120);
};
new ResizeObserver(fitSoon).observe(root);
fitSoon();

const focusInput = () => input.focus({ preventScroll: true });
focusInput();

const inOverlay = (event) => event.target && event.target.closest && event.target.closest('.term-find, .term-menu, .term-scrollbar');

// Only visible rows are drawn. This native scrollbar represents the same vt100
// history; its spacer adds no terminal text or second copy of that history.
let expectedScrollTop = 0;
let scrollFrame = null;
let scrollSequence = Number(scrollbar.dataset.scrollSeq) || 0;
const syncScrollbar = () => {
    if (scrollbar.clientHeight <= 0) { return; }
    const history = Number(scrollbar.dataset.history) || 0;
    const offset = Number(scrollbar.dataset.offset) || 0;
    const lineHeight = Number(scrollbar.dataset.lineHeight) || 1;
    scrollspace.style.height = (scrollbar.clientHeight + history * lineHeight) + 'px';
    // Output and older acknowledgements can arrive during a drag. Keep the
    // native thumb responsive until the latest local request has been applied.
    if (history > 0 && Number(scrollbar.dataset.scrollSeq || 0) < scrollSequence) { return; }
    if (history > 0 && scrollFrame !== null) { return; }
    expectedScrollTop = Math.max(0, (history - offset) * lineHeight);
    if (Math.abs(scrollbar.scrollTop - expectedScrollTop) > 0.5) {
        scrollbar.scrollTop = expectedScrollTop;
    }
    // A full-screen program has no local history; do not leave focus in an
    // inactive scrollbar when it takes over the terminal.
    if (history === 0 && document.activeElement === scrollbar) { focusInput(); }
};
new MutationObserver(syncScrollbar).observe(scrollbar, {
    attributes: true, attributeFilter: ['data-history', 'data-offset', 'data-line-height', 'data-scroll-seq'],
});
new ResizeObserver(syncScrollbar).observe(scrollbar);
scrollbar.addEventListener('scroll', () => {
    if (scrollFrame !== null) { return; }
    scrollFrame = requestAnimationFrame(() => {
        scrollFrame = null;
        // Programmatic updates (output, find, typing, resize) must not echo
        // back as user scroll requests.
        if (Math.abs(scrollbar.scrollTop - expectedScrollTop) <= 0.5) { syncScrollbar(); return; }
        expectedScrollTop = scrollbar.scrollTop;
        const history = Number(scrollbar.dataset.history) || 0;
        const lineHeight = Number(scrollbar.dataset.lineHeight) || 1;
        const offset = Math.max(0, Math.min(history, history - Math.round(scrollbar.scrollTop / lineHeight)));
        dioxus.send({ t: 'scroll', offset, seq: ++scrollSequence });
    });
});
syncScrollbar();

// Desktop clipboard operations run in Rust: WebView clipboard APIs may be denied even
// inside a click. Keep native paste events for Shift+Insert and the OS paste command.
const copyText = (text) => {
    if (text) { dioxus.send({ t: 'copy', text }); }
};
const copySelection = () => {
    const range = selectionRange();
    if (range) { dioxus.send({ t: 'copyrange', ...range }); }
    else { copyText(selectionText()); }
};
const pasteText = () => {
    clearSelection();
    focusInput();
    dioxus.send({ t: 'paste' });
};
root.addEventListener('click', (event) => {
    const action = event.target && event.target.closest && event.target.closest('[data-term-action]');
    if (action && !action.disabled) {
        const kind = action.dataset.termAction;
        if (kind === 'copy') { copyText(action.dataset.text || ''); }
        if (kind === 'paste') { pasteText(); }
        if (kind === 'export') { dioxus.send({ t: 'export' }); }
        return;
    }
    if (inOverlay(event)) { return; }
    if (!hasSelection()) { focusInput(); }
});
root.addEventListener('mousedown', (event) => {
    if (event.button !== 0 || inOverlay(event)) { return; }
    clearSelection();
    drag = {
        anchor: pointAt(event.clientX, event.clientY), x: event.clientX, y: event.clientY,
        firstRow: Number(screen.firstElementChild?.dataset.termRow), scrolled: false,
        rows: new Map(visibleRows().map(row => [Number(row.dataset.termRow), row.textContent])),
        events: new AbortController(),
    };
    const options = { signal: drag.events.signal };
    window.addEventListener('mousemove', moveSelection, options);
    window.addEventListener('mouseup', (event) => { if (event.button === 0 && drag) { finishSelection(); } }, options);
    window.addEventListener('blur', () => { drag?.events.abort(); drag = null; }, options);
    document.addEventListener('selectionchange', () => { if (drag?.scrolled) { projectSelection(); } }, options);
}, true);
const moveSelection = (event) => {
    if (!drag) { return; }
    drag.x = event.clientX;
    drag.y = event.clientY;
    if (drag.scrolled) {
        event.preventDefault();
        projectSelection();
    }
};
root.addEventListener('focusin', (event) => {
    if (event.target?.closest?.('.term-find')) { clearSelection(); }
});
// Selecting text copies it, like most terminals; typing then goes back to the input.
const finishSelection = () => {
    if (drag?.scrolled) { projectSelection(); }
    else { rememberSelection(); }
    drag?.events.abort();
    drag = null;
    copySelection();
};
root.addEventListener('mouseup', (event) => {
    if (event.button === 0 && drag) { finishSelection(); return; }
    if (event.button === 0 && event.target?.closest?.('.term-scrollbar')) { focusInput(); return; }
    if (event.button !== 0 || inOverlay(event)) { return; }
    finishSelection();
});

const modifiers = ['Shift', 'Control', 'Alt', 'Meta', 'CapsLock', 'AltGraph', 'NumLock', 'ScrollLock'];
root.addEventListener('keydown', (event) => {
    const scrollbarCopy = event.target?.closest?.('.term-scrollbar') && event.ctrlKey
        && ['c', 'C', 'Insert'].includes(event.key);
    if (inOverlay(event) && !scrollbarCopy) { return; }
    if (event.ctrlKey && event.shiftKey && (event.key === 'F' || event.key === 'f')) {
        event.preventDefault();
        clearSelection();
        dioxus.send({ t: 'find' });
        return;
    }
    if (event.isComposing || event.key === 'Process' || event.key === 'Dead') { return; }
    const key = event.key;
    if (event.ctrlKey && event.shiftKey && (key === 'V' || key === 'v')) {
        event.preventDefault();
        pasteText();
        return;
    }
    if (event.shiftKey && key === 'Insert') { focusInput(); return; }
    const copyKey = (event.ctrlKey && event.shiftKey && (key === 'C' || key === 'c'))
        || (event.ctrlKey && key === 'Insert')
        || (event.ctrlKey && !event.altKey && (key === 'C' || key === 'c')
            && hasSelection());
    if (copyKey) {
        event.preventDefault();
        copySelection();
        return;
    }
    if (event.metaKey || modifiers.includes(key)) { return; }
    event.preventDefault();
    clearSelection();
    focusInput();
    // AltGr is reported as Ctrl+Alt on Windows; the character it types is plain.
    const altGraph = event.getModifierState && event.getModifierState('AltGraph');
    dioxus.send({
        t: 'key',
        key,
        ctrl: event.ctrlKey && !altGraph,
        alt: event.altKey && !altGraph,
        shift: event.shiftKey,
    });
});

input.addEventListener('paste', (event) => {
    event.preventDefault();
    clearSelection();
    const data = event.clipboardData || window.clipboardData;
    const text = data ? data.getData('text') : '';
    if (text) { dioxus.send({ t: 'text', text, paste: true }); }
});
input.addEventListener('compositionend', (event) => {
    clearSelection();
    if (event.data) { dioxus.send({ t: 'text', text: event.data, paste: false }); }
    input.value = '';
});
input.addEventListener('input', (event) => {
    if (!event.isComposing) { input.value = ''; }
});

// The right button must not disturb the selection the menu is about to act on.
root.addEventListener('mousedown', (event) => {
    if (event.button !== 2 || inOverlay(event)) { return; }
    selectedAtRightDown = selectionPayload();
    if (hasSelection()) { event.preventDefault(); }
}, true);
root.addEventListener('contextmenu', (event) => {
    if (inOverlay(event)) { return; }
    event.preventDefault();
    const selected = hasSelection() ? selectionPayload() : selectedAtRightDown || { selection: '' };
    selectedAtRightDown = null;
    const box = root.getBoundingClientRect();
    dioxus.send({
        t: 'menu',
        x: event.clientX - box.left,
        y: event.clientY - box.top,
        width: box.width,
        height: box.height,
        ...selected,
    });
});

root.addEventListener('wheel', (event) => {
    if (inOverlay(event)) { return; }
    event.preventDefault();
    beginDragScroll();
    const lines = event.deltaY < 0 ? 1 : -1;
    dioxus.send({ t: 'wheel', lines });
}, { passive: false });
"#;

const STYLE: &str = r"
.term { position: relative; overflow: hidden; box-sizing: border-box; padding: 6px 22px 6px 8px; outline: none; cursor: text; user-select: text; }
.term-scrollbar { position: absolute; top: 6px; right: 0; bottom: 6px; width: 14px; z-index: 1; overflow-y: scroll; overflow-x: hidden; overscroll-behavior: contain; cursor: default; user-select: none; scroll-behavior: auto; overflow-anchor: none; }
.term-scrollbar[aria-disabled=true] { pointer-events: none; }
.term-scrollbar:focus-visible { outline: 1px solid currentColor; outline-offset: -1px; }
.term-scrollbar::-webkit-scrollbar { width: 14px; }
.term-scrollbar::-webkit-scrollbar-track { background: transparent; }
.term-scrollbar::-webkit-scrollbar-thumb { background: color-mix(in srgb, currentColor 35%, transparent); border: 3px solid transparent; background-clip: padding-box; border-radius: 8px; }
.term-scrollbar::-webkit-scrollbar-thumb:hover, .term-scrollbar::-webkit-scrollbar-thumb:active { background-color: color-mix(in srgb, currentColor 60%, transparent); }
.term-scroll-space { width: 1px; pointer-events: none; }
.term-screen { white-space: pre; }
.term-screen, .term-screen * { -webkit-user-select: text; user-select: text; }
.term-row { white-space: pre; }
.term-b { font-weight: 700; }
.term-i { font-style: italic; }
.term-u { text-decoration: underline; }
.term-d { opacity: 0.6; }
.term-w { display: inline-block; width: 2ch; text-align: center; vertical-align: top; }
.term-find { position: absolute; top: 6px; right: 14px; z-index: 12; display: flex; align-items: center; gap: 4px; padding: 4px 6px; border-radius: 6px; background: rgba(30, 33, 48, 0.96); border: 1px solid rgba(255, 255, 255, 0.18); box-shadow: 0 4px 14px rgba(0, 0, 0, 0.4); font-family: sans-serif; font-size: 12px; color: #e6e8f0; cursor: default; }
.term-find input { width: 160px; padding: 3px 6px; border-radius: 4px; border: 1px solid rgba(255, 255, 255, 0.2); background: rgba(0, 0, 0, 0.35); color: inherit; font: inherit; outline: none; user-select: text; }
.term-find-count { min-width: 52px; text-align: center; opacity: 0.8; }
.term-find button { padding: 2px 7px; border: 0; border-radius: 4px; background: transparent; color: inherit; font: inherit; cursor: pointer; }
.term-find button:hover { background: rgba(255, 255, 255, 0.14); }
.term-menu-backdrop { position: absolute; inset: 0; z-index: 10; }
.term-menu { position: absolute; z-index: 11; min-width: 150px; padding: 4px; border-radius: 8px; background: rgba(30, 33, 48, 0.97); border: 1px solid rgba(255, 255, 255, 0.18); box-shadow: 0 8px 24px rgba(0, 0, 0, 0.45); font-family: sans-serif; font-size: 13px; line-height: 1.2; color: #e6e8f0; cursor: default; user-select: none; }
.term-menu button { display: block; width: 100%; padding: 6px 12px; border: 0; border-radius: 5px; background: transparent; color: inherit; font: inherit; text-align: left; cursor: pointer; }
.term-menu button:hover:not(:disabled) { background: rgba(120, 160, 255, 0.28); }
.term-menu button:disabled { opacity: 0.4; cursor: default; }
.term-probe { position: absolute; left: 0; top: 0; visibility: hidden; display: inline-block; white-space: pre; pointer-events: none; }
.term-input { position: absolute; left: 0; top: 0; width: 1px; height: 1px; opacity: 0; border: 0; padding: 0; resize: none; pointer-events: none; }
";

/// A terminal emulator showing `link`.
#[component]
pub fn Terminal(props: TerminalProps) -> Element {
    let link = props.link.clone();
    let id = link.id();
    let mut version = use_signal(|| 0u64);
    let mut menu = use_signal(|| None::<MenuAt>);
    let mut find_open = use_signal(|| false);
    let mut query = use_signal(String::new);
    let scroll_seq = use_signal(|| 0u64);
    let ui = Ui { menu, find_open, scroll_seq, on_export: props.on_export };
    let clipboard = use_hook(|| Rc::new(RefCell::new(Clipboard::default())));

    // Redraw when the screen changes, at most once per interval.
    use_hook({
        let link = link.clone();
        move || {
            spawn(async move {
                let mut changes = link.subscribe();
                loop {
                    if changes.changed().await.is_err() {
                        break;
                    }
                    version.set(*changes.borrow_and_update());
                    futures_timer::Delay::new(REDRAW_INTERVAL).await;
                }
            })
        }
    });

    // Talk to the page once its elements exist.
    use_effect({
        let link = link.clone();
        move || {
            let link = link.clone();
            let clipboard = clipboard.clone();
            spawn(async move {
                let mut page = document::eval(PAGE_SCRIPT);
                if page.send(id).is_err() {
                    return;
                }
                while let Ok(message) = page.recv::<Message>().await {
                    handle(&link, message, ui, &mut clipboard.borrow_mut());
                }
            });
        }
    });

    let _ = version.read();
    let (snapshot, scroll) = link.snapshot_with_scroll();
    let first_row = scroll.history.saturating_sub(scroll.offset);
    let theme = props.theme;
    let line_height = line_height_px(props.font_size);
    let container_style = format!(
        "background-color: {}; color: {}; font-family: {}; font-size: {}px; line-height: {line_height}px;",
        theme.background.to_css(),
        theme.foreground.to_css(),
        props.font_family,
        props.font_size,
    );
    let selection = theme.selection.unwrap_or(Color::new(70, 90, 140)).to_css();
    let row_style = format!("height: {line_height}px;");
    let class = format!("term {}", props.class);
    let labels = props.labels.clone();
    // Taken when the menu is up, so "copy all" has its text ready inside the click.
    let all_text = if menu().is_some() { link.all_text() } else { String::new() };
    let summary = link.find_summary();
    let count_text = if query.read().is_empty() {
        String::new()
    } else if summary.total == 0 {
        labels.find_none.clone()
    } else {
        format!("{}/{}", summary.current, summary.total)
    };

    rsx! {
        style { "{STYLE}" }
        style { "#term-{id} ::selection {{ background: {selection}; color: inherit; }}" }
        div {
            id: "term-{id}",
            class: "{class}",
            style: "{container_style}",
            tabindex: "-1",
            span { id: "term-probe-{id}", class: "term-probe", "0000000000000000" }
            textarea {
                id: "term-input-{id}",
                class: "term-input",
                spellcheck: "false",
                autocomplete: "off",
                autocapitalize: "off",
            }
            div {
                id: "term-scroll-{id}",
                class: "term-scrollbar",
                role: "scrollbar",
                tabindex: if scroll.history > 0 { "0" } else { "-1" },
                "aria-label": "{labels.scrollback}",
                "aria-controls": "term-screen-{id}",
                "aria-orientation": "vertical",
                "aria-valuemin": "0",
                "aria-valuemax": "{scroll.history}",
                "aria-valuenow": "{scroll.history.saturating_sub(scroll.offset)}",
                "aria-disabled": scroll.history == 0,
                "data-history": "{scroll.history}",
                "data-offset": "{scroll.offset}",
                "data-line-height": "{line_height}",
                "data-scroll-seq": "{scroll_seq}",
                div { class: "term-scroll-space" }
            }
            if find_open() {
                div { class: "term-find",
                    input {
                        id: "term-find-{id}",
                        r#type: "text",
                        value: "{query}",
                        placeholder: "{labels.find_placeholder}",
                        spellcheck: "false",
                        onmounted: move |event| async move {
                            let _ = event.set_focus(true).await;
                        },
                        oninput: {
                            let link = link.clone();
                            move |event| {
                                query.set(event.value());
                                link.set_find(&event.value());
                            }
                        },
                        onkeydown: {
                            let link = link.clone();
                            move |event| match event.key() {
                                Key::Enter => link.find_step(!event.modifiers().shift()),
                                Key::Escape => close_find(&link, find_open, id),
                                _ => {}
                            }
                        },
                    }
                    span { class: "term-find-count", "{count_text}" }
                    button {
                        title: "{labels.find_previous}",
                        onclick: {
                            let link = link.clone();
                            move |_| link.find_step(false)
                        },
                        "↑"
                    }
                    button {
                        title: "{labels.find_next}",
                        onclick: {
                            let link = link.clone();
                            move |_| link.find_step(true)
                        },
                        "↓"
                    }
                    button {
                        title: "{labels.find_close}",
                        onclick: {
                            let link = link.clone();
                            move |_| close_find(&link, find_open, id)
                        },
                        "×"
                    }
                }
            }
            if let Some(at) = menu() {
                div {
                    class: "term-menu-backdrop",
                    onmousedown: move |_| {
                        menu.set(None);
                        refocus(id);
                    },
                    oncontextmenu: move |event| {
                        event.prevent_default();
                        menu.set(None);
                    },
                }
                div {
                    class: "term-menu",
                    style: "left: {at.x}px; top: {at.y}px;",
                    onmousedown: |event| event.stop_propagation(),
                    oncontextmenu: |event| event.prevent_default(),
                    button {
                        disabled: at.selection.is_empty(),
                        "data-term-action": "copy",
                        "data-text": "{at.selection}",
                        onclick: move |_| close_menu(menu, id),
                        "{labels.copy}"
                    }
                    button {
                        "data-term-action": "copy",
                        "data-text": "{all_text}",
                        onclick: move |_| close_menu(menu, id),
                        "{labels.copy_all}"
                    }
                    if props.on_export.is_some() {
                        button {
                            "data-term-action": "export",
                            onclick: move |_| close_menu(menu, id),
                            "{labels.export}"
                        }
                    }
                    button {
                        "data-term-action": "paste",
                        onclick: move |_| close_menu(menu, id),
                        "{labels.paste}"
                    }
                    button {
                        onclick: move |_| {
                            menu.set(None);
                            find_open.set(true);
                        },
                        "{labels.find}"
                    }
                }
            }
            div { id: "term-screen-{id}", class: "term-screen",
                for (row_index, row) in snapshot.rows.iter().enumerate() {
                    div { key: "{first_row + row_index}", class: "term-row", style: "{row_style}", "data-term-row": "{first_row + row_index}",
                        for (run_index, run) in row.iter().enumerate() {
                            {
                                let style = run_style(run, &theme);
                                let class = run_class(run);
                                rsx! {
                                    // The key names the look as well as the place: a span whose style
                                    // changes is built anew, so nothing of the old look can linger
                                    // (a row that held wide characters must not leave their boxes behind).
                                    span {
                                        key: "{run_index}|{class}|{style}",
                                        class: "{class}",
                                        style: "{style}",
                                        "{run.text}"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn handle(link: &TerminalLink, message: Message, mut ui: Ui, clipboard: &mut Clipboard) {
    match message {
        Message::Size { rows, cols } => link.resize(rows, cols),
        Message::Key(press) => {
            if let Some(bytes) = encode_key(&press, link.application_cursor()) {
                link.send(bytes);
            }
        }
        Message::Text { text, paste: true } => link.paste(&text),
        Message::Text { text, paste: false } => link.send(text.into_bytes()),
        Message::Copy { text } => {
            if let Err(error) = clipboard.write(&text) {
                eprintln!("terminal copy failed: {error}");
            }
        }
        Message::CopyRange { start, end } => {
            let text = TextRange { start, end }.text(link);
            if !text.is_empty() {
                if let Err(error) = clipboard.write(&text) {
                    eprintln!("terminal copy failed: {error}");
                }
            }
        }
        Message::Paste => match clipboard.read() {
            Ok(text) if !text.is_empty() => link.paste(&text),
            Ok(_) | Err(arboard::Error::ContentNotAvailable) => {}
            Err(error) => eprintln!("terminal paste failed: {error}"),
        },
        Message::Export => {
            if let Some(on_export) = ui.on_export {
                on_export.call(link.all_text());
            }
        }
        Message::Wheel { lines } => {
            if link.alternate_screen() {
                // A full-screen program owns the display: scroll by arrow keys, like less in a terminal.
                let key = KeyPress::new(if lines > 0 { "ArrowUp" } else { "ArrowDown" });
                for _ in 0..WHEEL_LINES {
                    if let Some(bytes) = encode_key(&key, link.application_cursor()) {
                        link.send(bytes);
                    }
                }
            } else {
                link.scroll(lines * WHEEL_LINES);
            }
        }
        Message::Scroll { offset, seq } => {
            link.scroll_to(offset);
            ui.scroll_seq.set(seq);
        }
        Message::Menu { x, y, width, height, selection, range } => {
            let (x, y) = menu_position(x, y, width, height);
            let selection = range.map_or(selection, |range| range.text(link));
            ui.menu.set(Some(MenuAt { x, y, selection }));
        }
        Message::Find => ui.find_open.set(true),
    }
}

/// Keeps the menu inside the terminal's box.
fn menu_position(x: f64, y: f64, width: f64, height: f64) -> (f64, f64) {
    let clamp = |value: f64, room: f64| value.min(room).max(0.0);
    (clamp(x, width - MENU_WIDTH), clamp(y, height - MENU_HEIGHT))
}

fn close_find(link: &TerminalLink, mut find_open: Signal<bool>, id: u64) {
    link.clear_find();
    find_open.set(false);
    refocus(id);
}

/// Puts the keyboard focus back on the terminal's input.
fn refocus(id: u64) {
    spawn(async move {
        let _ = document::eval(&format!(
            "const input = document.getElementById('term-input-{id}'); if (input) {{ input.focus({{ preventScroll: true }}); }}"
        ));
    });
}

fn close_menu(mut menu: Signal<Option<MenuAt>>, id: u64) {
    menu.set(None);
    refocus(id);
}

fn line_height_px(font_size: u16) -> u16 {
    // Whole pixels: the page script derives the row count from this height. Generous enough
    // that the taller glyphs of fallback fonts (CJK) are not cut off, and airy to read.
    ((u32::from(font_size) * 27).div_ceil(20) + 4).try_into().unwrap_or(font_size)
}

fn run_class(run: &Run) -> String {
    let attrs = &run.attrs;
    let mut classes = Vec::new();
    if run.wide {
        classes.push("term-w");
    }
    if attrs.bold {
        classes.push("term-b");
    }
    if attrs.italic {
        classes.push("term-i");
    }
    if attrs.underline {
        classes.push("term-u");
    }
    if attrs.dim {
        classes.push("term-d");
    }
    classes.join(" ")
}

fn resolve(color: TermColor, default: Color) -> Color {
    match color {
        TermColor::Default => default,
        TermColor::Indexed(index) => indexed_color(index),
        TermColor::Rgb(r, g, b) => Color::new(r, g, b),
    }
}

/// Foreground, and background when it differs from the terminal's own.
fn run_colors(run: &Run, theme: &Theme) -> (Color, Option<Color>) {
    let attrs = &run.attrs;
    match attrs.found {
        Found::Current => return (Color::new(0, 0, 0), Some(Color::new(255, 170, 40))),
        Found::Match => return (Color::new(240, 240, 240), Some(Color::new(110, 90, 20))),
        Found::No => {}
    }
    let mut foreground = match attrs.fg {
        // Bold text in one of the eight base colors is drawn in its bright variant.
        TermColor::Indexed(index) if attrs.bold && index < 8 => indexed_color(index + 8),
        other => resolve(other, theme.foreground),
    };
    let mut background = resolve(attrs.bg, theme.background);
    let mut has_background = attrs.bg != TermColor::Default;
    if attrs.inverse != run.cursor {
        std::mem::swap(&mut foreground, &mut background);
        has_background = true;
    }
    (foreground, has_background.then_some(background))
}

fn run_style(run: &Run, theme: &Theme) -> String {
    let (foreground, background) = run_colors(run, theme);
    let mut style = format!("color: {};", foreground.to_css());
    if let Some(background) = background {
        style.push_str(&format!(" background-color: {};", background.to_css()));
    }
    style
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::Attrs;

    fn run(attrs: Attrs, cursor: bool) -> Run {
        Run { text: "x".into(), attrs, cursor, wide: false }
    }

    #[test]
    fn default_colors_come_from_the_theme() {
        let theme = Theme::dark();
        let (fg, bg) = run_colors(&run(Attrs::default(), false), &theme);
        assert_eq!(fg, theme.foreground);
        assert_eq!(bg, None);
    }

    #[test]
    fn the_cursor_and_inverse_swap_colors_but_not_together() {
        let theme = Theme::dark();
        let (fg, bg) = run_colors(&run(Attrs::default(), true), &theme);
        assert_eq!((fg, bg), (theme.background, Some(theme.foreground)));
        let inverse = Attrs { inverse: true, ..Attrs::default() };
        assert_eq!(run_colors(&run(inverse, false), &theme).1, Some(theme.foreground));
        assert_eq!(run_colors(&run(inverse, true), &theme).1, None, "inverse under the cursor shows normally");
    }

    #[test]
    fn bold_base_colors_are_bright() {
        let theme = Theme::dark();
        let attrs = Attrs { fg: TermColor::Indexed(1), bold: true, ..Attrs::default() };
        assert_eq!(run_colors(&run(attrs, false), &theme).0, indexed_color(9));
        let plain = Attrs { fg: TermColor::Indexed(1), ..Attrs::default() };
        assert_eq!(run_colors(&run(plain, false), &theme).0, indexed_color(1));
    }

    #[test]
    fn explicit_backgrounds_are_drawn() {
        let theme = Theme::dark();
        let attrs = Attrs { bg: TermColor::Rgb(1, 2, 3), ..Attrs::default() };
        assert_eq!(run_colors(&run(attrs, false), &theme).1, Some(Color::new(1, 2, 3)));
    }

    #[test]
    fn search_hits_override_the_colors() {
        let theme = Theme::dark();
        let current = Attrs { found: Found::Current, fg: TermColor::Indexed(1), ..Attrs::default() };
        assert_eq!(run_colors(&run(current, false), &theme).1, Some(Color::new(255, 170, 40)));
        let other = Attrs { found: Found::Match, ..Attrs::default() };
        assert_eq!(run_colors(&run(other, true), &theme).1, Some(Color::new(110, 90, 20)));
    }

    #[test]
    fn the_menu_stays_inside_the_box() {
        assert_eq!(menu_position(10.0, 20.0, 800.0, 600.0), (10.0, 20.0));
        assert_eq!(menu_position(790.0, 590.0, 800.0, 600.0), (800.0 - MENU_WIDTH, 600.0 - MENU_HEIGHT));
        assert_eq!(menu_position(5.0, 5.0, 100.0, 100.0), (0.0, 0.0), "a box smaller than the menu pins it to the corner");
    }

    #[test]
    fn menu_and_find_messages_decode() {
        let menu: Message = serde_json::from_str(r#"{"t":"menu","x":1.5,"y":2,"width":300,"height":200,"selection":"abc"}"#).expect("menu");
        assert!(matches!(menu, Message::Menu { ref selection, .. } if selection == "abc"));
        let find: Message = serde_json::from_str(r#"{"t":"find"}"#).expect("find");
        assert!(matches!(find, Message::Find));
    }

    #[test]
    fn native_clipboard_requests_decode() {
        let copy: Message = serde_json::from_str(r#"{"t":"copy","text":"终端\nsecond line"}"#).expect("copy");
        assert!(matches!(copy, Message::Copy { ref text } if text == "终端\nsecond line"));
        let paste: Message = serde_json::from_str(r#"{"t":"paste"}"#).expect("paste");
        assert!(matches!(paste, Message::Paste));
        let export: Message = serde_json::from_str(r#"{"t":"export"}"#).expect("export");
        assert!(matches!(export, Message::Export));
    }

    #[test]
    fn copying_and_opening_a_menu_resolve_unseen_selection_rows() {
        let (link, backend) = TerminalLink::pair(2, 40);
        backend.feed("first\r\nA🙂 second\r\nthird\r\nlast".as_bytes());
        let copy: Message = serde_json::from_str(
            r#"{"t":"copyrange","start":{"row":1,"offset":1},"end":{"row":3,"offset":2}}"#,
        ).unwrap();
        let Message::CopyRange { start, end } = copy else { panic!("expected a buffer range") };
        assert_eq!(TextRange { start, end }.text(&link), "🙂 second\nthird\nla");
        let menu: Message = serde_json::from_str(
            r#"{"t":"menu","x":0,"y":0,"width":300,"height":200,"selection":"clipped","range":{"start":{"row":1,"offset":1},"end":{"row":3,"offset":2}}}"#,
        ).unwrap();
        let Message::Menu { range: Some(range), .. } = menu else { panic!("expected a menu with a buffer range") };
        assert_eq!(range.text(&link), "🙂 second\nthird\nla");
    }

    #[test]
    fn only_wide_runs_get_the_box_class() {
        let mut wide = run(Attrs::default(), false);
        assert_eq!(run_class(&wide), "");
        wide.wide = true;
        assert_eq!(run_class(&wide), "term-w");
        assert!(!run_style(&wide, &Theme::dark()).contains("inline-block"));
    }

    #[test]
    fn rows_are_a_whole_number_of_pixels_tall() {
        assert_eq!(line_height_px(13), 22);
        assert_eq!(line_height_px(16), 26);
    }

    #[test]
    fn messages_from_the_page_decode() {
        let key: Message = serde_json::from_str(r#"{"t":"key","key":"a","ctrl":true}"#).expect("key message");
        assert!(matches!(key, Message::Key(KeyPress { ref key, ctrl: true, alt: false, shift: false }) if key == "a"));
        let size: Message = serde_json::from_str(r#"{"t":"size","rows":24,"cols":80}"#).expect("size message");
        assert!(matches!(size, Message::Size { rows: 24, cols: 80 }));
        let paste: Message = serde_json::from_str(r#"{"t":"text","text":"x","paste":true}"#).expect("text message");
        assert!(matches!(paste, Message::Text { paste: true, .. }));
        let scroll: Message = serde_json::from_str(r#"{"t":"scroll","offset":123,"seq":7}"#).expect("scroll message");
        assert!(matches!(scroll, Message::Scroll { offset: 123, seq: 7 }));
    }
}
