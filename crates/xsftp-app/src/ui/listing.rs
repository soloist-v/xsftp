use std::cmp::Ordering;

use xsftp_core::DirEntry;

use super::columns::{clamp_width, grid_template, min_row_width, ColumnSpec};

pub const COLUMN_COUNT: usize = 3;

const LISTING_COLUMNS: [ColumnSpec; COLUMN_COUNT] = [
    ColumnSpec::flexible(180.0),
    ColumnSpec::fixed(110.0),
    ColumnSpec::fixed(160.0),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Size,
    Modified,
}

impl SortKey {
    /// Column position of this key in the listing header.
    pub fn column(self) -> usize {
        match self {
            Self::Name => 0,
            Self::Size => 1,
            Self::Modified => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortOrder {
    pub key: SortKey,
    pub ascending: bool,
}

impl Default for SortOrder {
    fn default() -> Self {
        Self {
            key: SortKey::Name,
            ascending: true,
        }
    }
}

impl SortOrder {
    /// Header click: same column flips the direction, another column starts ascending.
    pub fn clicked(self, key: SortKey) -> Self {
        if self.key == key {
            Self {
                key,
                ascending: !self.ascending,
            }
        } else {
            Self { key, ascending: true }
        }
    }
}

/// Per-tab presentation of a file listing. Dropped together with its tab.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct ListingView {
    pub sort: SortOrder,
    /// Pixel width per column; `None` keeps the stylesheet default.
    pub widths: [Option<f64>; COLUMN_COUNT],
}

impl ListingView {
    pub fn with_width(mut self, column: usize, width: f64) -> Self {
        if column < COLUMN_COUNT {
            self.widths[column] = Some(clamp_width(width));
        }
        self
    }

    /// Value for the `--cols` custom property shared by header and rows.
    pub fn grid_template(&self) -> String {
        grid_template(&LISTING_COLUMNS, &self.widths)
    }

    /// Smallest row width so fixed columns never overlap when the pane is narrow.
    pub fn row_min_width(&self) -> f64 {
        min_row_width(&LISTING_COLUMNS, &self.widths, 8.0, 24.0)
    }
}

fn name_order(left: &DirEntry, right: &DirEntry) -> Ordering {
    left.name
        .to_lowercase()
        .cmp(&right.name.to_lowercase())
        .then_with(|| left.name.cmp(&right.name))
}

/// Directories stay above files; `order` applies inside each group and equal
/// entries fall back to name order.
pub fn sort_entries(entries: &mut [DirEntry], order: SortOrder) {
    entries.sort_by(|left, right| {
        right.is_dir.cmp(&left.is_dir).then_with(|| {
            let primary = match order.key {
                SortKey::Name => name_order(left, right),
                SortKey::Size if left.is_dir => Ordering::Equal,
                SortKey::Size => left.size.unwrap_or(0).cmp(&right.size.unwrap_or(0)),
                SortKey::Modified => left.modified.cmp(&right.modified),
            };
            let primary = if order.ascending { primary } else { primary.reverse() };
            primary.then_with(|| name_order(left, right))
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool, size: Option<u64>, modified: Option<&str>) -> DirEntry {
        DirEntry {
            name: name.into(),
            path: format!("/{name}"),
            is_dir,
            size,
            modified: modified.map(str::to_string),
        }
    }

    fn names(entries: &[DirEntry]) -> Vec<&str> {
        entries.iter().map(|entry| entry.name.as_str()).collect()
    }

    fn sample() -> Vec<DirEntry> {
        vec![
            entry("b.txt", false, Some(30), Some("2026-01-02 10:00")),
            entry("A.txt", false, Some(10), Some("2026-03-01 08:00")),
            entry("zdir", true, None, Some("2026-02-01 00:00")),
            entry("adir", true, None, Some("2026-05-01 00:00")),
            entry("c.txt", false, Some(20), None),
        ]
    }

    #[test]
    fn default_is_name_ascending_with_directories_first() {
        let mut rows = sample();
        sort_entries(&mut rows, SortOrder::default());
        assert_eq!(names(&rows), ["adir", "zdir", "A.txt", "b.txt", "c.txt"]);
    }

    #[test]
    fn descending_name_keeps_directories_on_top() {
        let mut rows = sample();
        sort_entries(&mut rows, SortOrder { key: SortKey::Name, ascending: false });
        assert_eq!(names(&rows), ["zdir", "adir", "c.txt", "b.txt", "A.txt"]);
    }

    #[test]
    fn size_sorts_files_and_orders_directories_by_name() {
        let mut rows = sample();
        sort_entries(&mut rows, SortOrder { key: SortKey::Size, ascending: true });
        assert_eq!(names(&rows), ["adir", "zdir", "A.txt", "c.txt", "b.txt"]);
        sort_entries(&mut rows, SortOrder { key: SortKey::Size, ascending: false });
        assert_eq!(names(&rows), ["adir", "zdir", "b.txt", "c.txt", "A.txt"]);
    }

    #[test]
    fn modified_puts_unknown_times_first_when_ascending() {
        let mut rows = sample();
        sort_entries(&mut rows, SortOrder { key: SortKey::Modified, ascending: true });
        assert_eq!(names(&rows), ["zdir", "adir", "c.txt", "b.txt", "A.txt"]);
        sort_entries(&mut rows, SortOrder { key: SortKey::Modified, ascending: false });
        assert_eq!(names(&rows), ["adir", "zdir", "A.txt", "b.txt", "c.txt"]);
    }

    #[test]
    fn clicking_a_header_toggles_or_switches() {
        let start = SortOrder::default();
        let flipped = start.clicked(SortKey::Name);
        assert_eq!(flipped, SortOrder { key: SortKey::Name, ascending: false });
        assert_eq!(flipped.clicked(SortKey::Name), start);
        let other = flipped.clicked(SortKey::Size);
        assert_eq!(other, SortOrder { key: SortKey::Size, ascending: true });
        assert_eq!(other.clicked(SortKey::Size).ascending, false);
    }

    #[test]
    fn widths_have_a_floor_and_feed_the_grid() {
        let view = ListingView::default();
        assert_eq!(view.grid_template(), "minmax(180px, 1fr) 110px 160px");
        let view = view.with_width(0, 10.0).with_width(2, 200.4);
        assert_eq!(view.widths, [Some(48.0), None, Some(200.0)]);
        assert_eq!(view.grid_template(), "48px 110px 200px");
        assert_eq!(view.row_min_width(), 48.0 + 110.0 + 200.0 + 16.0 + 24.0);
        let ignored = view.with_width(9, 100.0);
        assert_eq!(ignored, view);
    }
}
