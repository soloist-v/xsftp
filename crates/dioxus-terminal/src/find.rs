//! Text extraction and search over the whole terminal, history included.

/// One cell's text and where it sits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellText {
    pub text: String,
    pub col: u16,
    /// Columns the cell covers: 2 for a wide character.
    pub width: u16,
}

/// A line as cells, without trailing blanks.
pub type Line = Vec<CellText>;

/// A hit: `end` is exclusive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match {
    /// Index among all lines, history first.
    pub line: usize,
    pub start: u16,
    pub end: u16,
}

/// A hit as it lies on the visible screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Highlight {
    pub row: u16,
    pub start: u16,
    pub end: u16,
    /// The hit the user is looking at, as opposed to the others.
    pub current: bool,
}

fn line_string(line: &Line) -> String {
    line.iter().map(|cell| cell.text.as_str()).collect()
}

/// All lines as plain text, without the empty lines at the end of the screen.
pub fn all_text(lines: &[Line]) -> String {
    let mut texts: Vec<String> = lines.iter().map(line_string).collect();
    while texts.last().is_some_and(String::is_empty) {
        texts.pop();
    }
    texts.join("\n")
}

/// Every occurrence of `query` (ignoring case) on a line, in reading order.
pub fn find_matches(lines: &[Line], query: &str) -> Vec<Match> {
    let needle: Vec<char> = query.to_lowercase().chars().collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        // The line as lowercase characters, each remembering the cell it came from.
        let mut hay: Vec<char> = Vec::new();
        let mut owner: Vec<usize> = Vec::new();
        for (cell_index, cell) in line.iter().enumerate() {
            for ch in cell.text.to_lowercase().chars() {
                hay.push(ch);
                owner.push(cell_index);
            }
        }
        let mut at = 0;
        while at + needle.len() <= hay.len() {
            if hay[at..at + needle.len()] == needle[..] {
                let first = &line[owner[at]];
                let last = &line[owner[at + needle.len() - 1]];
                found.push(Match { line: index, start: first.col, end: last.col + last.width });
                at += needle.len();
            } else {
                at += 1;
            }
        }
    }
    found
}

/// The scrollback offset that puts `line` in view: none when it is already on the live
/// screen, otherwise centered. `history` is the number of lines above the live screen.
pub fn scroll_offset_for(line: usize, history: usize, rows: u16) -> usize {
    if line >= history {
        return 0;
    }
    let top = line.saturating_sub(usize::from(rows) / 2);
    history.saturating_sub(top).min(history)
}

/// Whether `line` is on screen when the view is `offset` lines up in the history.
pub fn is_in_view(line: usize, history: usize, offset: usize, rows: u16) -> bool {
    let top = history.saturating_sub(offset);
    line >= top && line < top + usize::from(rows)
}

/// The hits that fall on the visible rows, `current` being the index of the one in focus.
pub fn visible_highlights(
    matches: &[Match],
    current: Option<usize>,
    history: usize,
    offset: usize,
    rows: u16,
) -> Vec<Highlight> {
    let top = history.saturating_sub(offset);
    matches
        .iter()
        .enumerate()
        .filter(|(_, hit)| hit.line >= top && hit.line < top + usize::from(rows))
        .map(|(index, hit)| Highlight {
            row: u16::try_from(hit.line - top).unwrap_or(u16::MAX),
            start: hit.start,
            end: hit.end,
            current: current == Some(index),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A line of ASCII text, one column per character; `中` counts for two.
    fn line(text: &str) -> Line {
        let mut col = 0;
        text.chars()
            .map(|ch| {
                let width = if ch == '中' { 2 } else { 1 };
                let cell = CellText { text: ch.to_string(), col, width };
                col += width;
                cell
            })
            .collect()
    }

    #[test]
    fn plain_text_drops_trailing_empty_lines() {
        let lines = [line("a"), line(""), line("b"), line(""), line("")];
        assert_eq!(all_text(&lines), "a\n\nb");
        assert_eq!(all_text(&[]), "");
    }

    #[test]
    fn matches_ignore_case_and_do_not_overlap() {
        let lines = [line("Foo foo FOO"), line("none"), line("aaaa")];
        let hits = find_matches(&lines, "foo");
        assert_eq!(hits, [
            Match { line: 0, start: 0, end: 3 },
            Match { line: 0, start: 4, end: 7 },
            Match { line: 0, start: 8, end: 11 },
        ]);
        assert_eq!(find_matches(&lines, "aa").len(), 2);
        assert!(find_matches(&lines, "").is_empty());
        assert!(find_matches(&lines, "zzz").is_empty());
    }

    #[test]
    fn columns_account_for_wide_characters() {
        let hits = find_matches(&[line("中中ab")], "ab");
        assert_eq!(hits, [Match { line: 0, start: 4, end: 6 }]);
        let wide = find_matches(&[line("a中b")], "中");
        assert_eq!(wide, [Match { line: 0, start: 1, end: 3 }]);
    }

    #[test]
    fn the_live_screen_needs_no_scrolling_and_history_is_centered() {
        // 100 lines of history above a 20-row screen.
        assert_eq!(scroll_offset_for(100, 100, 20), 0);
        assert_eq!(scroll_offset_for(119, 100, 20), 0);
        // Line 50 should sit mid-screen: the view's top is line 40, so 60 lines up.
        assert_eq!(scroll_offset_for(50, 100, 20), 60);
        // The oldest lines cannot be centered; the view is as high as it goes.
        assert_eq!(scroll_offset_for(0, 100, 20), 100);
        assert_eq!(scroll_offset_for(3, 100, 20), 100);
    }

    #[test]
    fn view_membership_follows_the_offset() {
        assert!(is_in_view(100, 100, 0, 20));
        assert!(!is_in_view(99, 100, 0, 20));
        assert!(is_in_view(99, 100, 1, 20));
        assert!(!is_in_view(119, 100, 1, 20));
    }

    #[test]
    fn only_hits_on_screen_become_highlights() {
        let hits = [
            Match { line: 5, start: 0, end: 1 },
            Match { line: 101, start: 2, end: 4 },
            Match { line: 130, start: 0, end: 1 },
        ];
        let shown = visible_highlights(&hits, Some(1), 100, 0, 20);
        assert_eq!(shown, [Highlight { row: 1, start: 2, end: 4, current: true }]);
        let scrolled = visible_highlights(&hits, Some(0), 100, 100, 20);
        assert_eq!(scrolled, [Highlight { row: 5, start: 0, end: 1, current: true }]);
    }
}
