//! Turns a `vt100` screen into runs of equally styled text, ready to draw.

use crate::find::Highlight;

/// A color as the program asked for it; the widget resolves it against its theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TermColor {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl From<vt100::Color> for TermColor {
    fn from(color: vt100::Color) -> Self {
        match color {
            vt100::Color::Default => Self::Default,
            vt100::Color::Idx(index) => Self::Indexed(index),
            vt100::Color::Rgb(r, g, b) => Self::Rgb(r, g, b),
        }
    }
}

/// How a cell relates to the search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Found {
    #[default]
    No,
    /// Part of a hit.
    Match,
    /// Part of the hit the user is looking at.
    Current,
}

/// Everything that makes one cell look different from its neighbour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Attrs {
    pub fg: TermColor,
    pub bg: TermColor,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub inverse: bool,
    pub found: Found,
}

/// A stretch of text that is drawn with one style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub text: String,
    pub attrs: Attrs,
    /// The cursor sits on this run (always a single cell).
    pub cursor: bool,
    /// A double-width character, drawn in a box two cells wide.
    pub wide: bool,
}

impl Run {
    /// One entry per terminal cell, including its combining marks.
    pub fn graphemes(&self) -> impl Iterator<Item = &str> {
        use unicode_segmentation::UnicodeSegmentation;
        self.text.graphemes(true)
    }

    pub fn columns(&self) -> usize {
        if self.wide { 2 } else { self.graphemes().count() }
    }
}

/// Plain blanks at the end of a row carry nothing to draw; styled ones (a colored
/// background, the cursor) do.
fn trim_trailing_blanks(runs: &mut Vec<Run>) {
    while let Some(last) = runs.last_mut() {
        if last.cursor || last.attrs != Attrs::default() {
            return;
        }
        let kept = last.text.trim_end_matches(' ').len();
        last.text.truncate(kept);
        if !last.text.is_empty() {
            return;
        }
        runs.pop();
    }
}

/// What the widget draws: the visible rows as runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub rows: Vec<Vec<Run>>,
}

pub(crate) fn snapshot_of(screen: &vt100::Screen, highlights: &[Highlight]) -> Snapshot {
    let (rows, cols) = screen.size();
    // Looking at history, the live cursor is not on the page.
    let cursor = (!screen.hide_cursor() && screen.scrollback() == 0).then(|| screen.cursor_position());
    let rows = (0..rows)
        .map(|row| {
            let cursor_col = cursor.filter(|(cursor_row, _)| *cursor_row == row).map(|(_, col)| col);
            let marks: Vec<&Highlight> = highlights.iter().filter(|mark| mark.row == row).collect();
            row_runs(screen, row, cols, cursor_col, &marks)
        })
        .collect();
    Snapshot { rows }
}

fn row_runs(screen: &vt100::Screen, row: u16, cols: u16, cursor_col: Option<u16>, marks: &[&Highlight]) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for col in 0..cols {
        let Some(cell) = screen.cell(row, col) else {
            continue;
        };
        if cell.is_wide_continuation() {
            continue;
        }
        let attrs = Attrs {
            fg: cell.fgcolor().into(),
            bg: cell.bgcolor().into(),
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
            found: found_at(marks, col),
        };
        let text = if cell.has_contents() { cell.contents() } else { " " };
        let run = Run { text: text.to_string(), attrs, cursor: cursor_col == Some(col), wide: cell.is_wide() };
        match runs.last_mut() {
            Some(last) if can_merge(last, &run) => last.text.push_str(&run.text),
            _ => runs.push(run),
        }
    }
    trim_trailing_blanks(&mut runs);
    runs
}

fn found_at(marks: &[&Highlight], col: u16) -> Found {
    let covering = marks.iter().filter(|mark| mark.start <= col && col < mark.end);
    let mut found = Found::No;
    for mark in covering {
        if mark.current {
            return Found::Current;
        }
        found = Found::Match;
    }
    found
}

fn can_merge(last: &Run, next: &Run) -> bool {
    last.attrs == next.attrs && !last.cursor && !next.cursor && !last.wide && !next.wide
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(input: &[u8], rows: u16, cols: u16) -> Snapshot {
        let mut parser = vt100::Parser::new(rows, cols, 0);
        parser.process(input);
        snapshot_of(parser.screen(), &[])
    }

    #[test]
    fn equally_styled_text_is_one_run() {
        let snap = snapshot(b"hello world", 1, 20);
        let texts: Vec<&str> = snap.rows[0].iter().map(|run| run.text.as_str()).collect();
        assert_eq!(texts[0], "hello world");
    }

    #[test]
    fn a_color_change_starts_a_new_run() {
        let snap = snapshot(b"a\x1b[31mb\x1b[0mc", 1, 10);
        let row = &snap.rows[0];
        assert_eq!(row[0].text, "a");
        assert_eq!(row[1].text, "b");
        assert_eq!(row[1].attrs.fg, TermColor::Indexed(1));
        assert_eq!(row[2].attrs, Attrs::default());
    }

    #[test]
    fn the_cursor_is_its_own_cell() {
        let snap = snapshot(b"ab", 1, 10);
        let row = &snap.rows[0];
        assert_eq!(row[0].text, "ab");
        assert!(row[1].cursor);
        assert_eq!(row[1].text, " ");
    }

    #[test]
    fn a_hidden_cursor_is_not_drawn() {
        let snap = snapshot(b"ab\x1b[?25l", 1, 10);
        assert!(snap.rows[0].iter().all(|run| !run.cursor));
    }

    #[test]
    fn wide_characters_take_one_run_for_two_cells() {
        let snap = snapshot("中a".as_bytes(), 1, 10);
        let row = &snap.rows[0];
        assert!(row[0].wide);
        assert_eq!(row[0].text, "中");
        assert_eq!(row[1].text, "a");
    }

    #[test]
    fn trailing_blanks_are_dropped() {
        let snap = snapshot(b"x", 2, 10);
        assert!(snap.rows[1].is_empty());
    }

    #[test]
    fn truecolor_and_attributes_are_kept() {
        let snap = snapshot(b"\x1b[1;4;38;2;1;2;3mz", 1, 10);
        let run = &snap.rows[0][0];
        assert!(run.attrs.bold && run.attrs.underline);
        assert_eq!(run.attrs.fg, TermColor::Rgb(1, 2, 3));
    }

    #[test]
    fn highlighted_cells_form_their_own_runs() {
        let mut parser = vt100::Parser::new(1, 20, 0);
        parser.process(b"find me here");
        let marks = [Highlight { row: 0, start: 5, end: 7, current: false }, Highlight { row: 0, start: 8, end: 12, current: true }];
        let snap = snapshot_of(parser.screen(), &marks);
        let row = &snap.rows[0];
        assert_eq!(row[0].text, "find ");
        assert_eq!((row[1].text.as_str(), row[1].attrs.found), ("me", Found::Match));
        assert_eq!(row[2].text, " ");
        assert_eq!((row[3].text.as_str(), row[3].attrs.found), ("here", Found::Current));
    }
}
