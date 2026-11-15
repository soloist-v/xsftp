//! Where a browser tab has been, and which entry to point at after going back up.
//!
//! Pure data and rules; `browser.rs` wires them to the navigation buttons.

use xsftp_core::paths;

/// Most places remembered per tab.
const LIMIT: usize = 100;

/// The folders a tab left, most recent last. "Back" returns to the last one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NavHistory {
    back: Vec<String>,
}

impl NavHistory {
    /// Remembers `from` as a place to go back to. The same place twice in a row,
    /// and an empty or not yet resolved (`~`) place, are not worth a step.
    pub fn leave(&mut self, from: &str) {
        if !paths::is_concrete_path(from) && !from.is_empty() {
            return;
        }
        if self.back.last().is_some_and(|last| last == from) {
            return;
        }
        self.back.push(from.to_string());
        if self.back.len() > LIMIT {
            self.back.remove(0);
        }
    }

    /// The place "back" goes to; it is forgotten once taken.
    pub fn back(&mut self) -> Option<String> {
        self.back.pop()
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }
}

/// The entry to point at after arriving in `to` from `from`: when `from` lies
/// inside `to`, the child of `to` on the way down to `from` (the folder just left).
pub fn entry_left_behind(protocol: &str, from: &str, to: &str) -> Option<String> {
    if from == to || !paths::is_within(protocol, to, from) {
        return None;
    }
    // Listed rows carry paths without a trailing separator, so the answer must too.
    let mut current = match from.trim_end_matches('/') {
        "" => from.to_string(),
        trimmed => trimmed.to_string(),
    };
    // Each step moves one level up, so the walk is as long as the path is deep.
    for _ in 0..4096 {
        let parent = paths::parent(protocol, &current)?;
        if same_place(protocol, &parent, to) {
            return Some(current);
        }
        current = parent;
    }
    None
}

fn same_place(protocol: &str, a: &str, b: &str) -> bool {
    if protocol == xsftp_core::PROTOCOL_LOCAL {
        return std::path::Path::new(a) == std::path::Path::new(b);
    }
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;
    use xsftp_core::PROTOCOL_SFTP;

    #[test]
    fn back_returns_the_places_left_most_recent_first() {
        let mut history = NavHistory::default();
        assert!(!history.can_go_back());
        history.leave("/a");
        history.leave("/a/b");
        assert!(history.can_go_back());
        assert_eq!(history.back().as_deref(), Some("/a/b"));
        assert_eq!(history.back().as_deref(), Some("/a"));
        assert_eq!(history.back(), None);
        assert!(!history.can_go_back());
    }

    #[test]
    fn leaving_the_same_place_twice_is_one_step() {
        let mut history = NavHistory::default();
        history.leave("/a");
        history.leave("/a");
        assert_eq!(history.back().as_deref(), Some("/a"));
        assert_eq!(history.back(), None);
    }

    #[test]
    fn an_unresolved_home_is_not_remembered() {
        let mut history = NavHistory::default();
        history.leave("~");
        history.leave("~/docs");
        assert!(!history.can_go_back());
    }

    #[test]
    fn the_history_is_bounded() {
        let mut history = NavHistory::default();
        for index in 0..(LIMIT + 20) {
            history.leave(&format!("/d{index}"));
        }
        let mut taken = 0;
        let mut last = None;
        while let Some(place) = history.back() {
            taken += 1;
            last = Some(place);
        }
        assert_eq!(taken, LIMIT);
        assert_eq!(
            last.as_deref(),
            Some("/d20"),
            "the oldest steps are dropped"
        );
    }

    #[test]
    fn going_up_points_at_the_folder_just_left() {
        assert_eq!(
            entry_left_behind(PROTOCOL_SFTP, "/srv/www", "/srv").as_deref(),
            Some("/srv/www")
        );
        assert_eq!(
            entry_left_behind(PROTOCOL_SFTP, "/srv/www/html", "/srv").as_deref(),
            Some("/srv/www")
        );
        assert_eq!(
            entry_left_behind(PROTOCOL_SFTP, "/srv", "/").as_deref(),
            Some("/srv")
        );
    }

    #[test]
    fn nothing_is_pointed_at_unless_the_new_folder_is_an_ancestor() {
        assert_eq!(entry_left_behind(PROTOCOL_SFTP, "/srv", "/srv"), None);
        assert_eq!(entry_left_behind(PROTOCOL_SFTP, "/srv", "/srv/www"), None);
        assert_eq!(entry_left_behind(PROTOCOL_SFTP, "/srv/www", "/other"), None);
        assert_eq!(
            entry_left_behind(PROTOCOL_SFTP, "/srv/www", "/sr"),
            None,
            "whole components only"
        );
    }

    #[test]
    fn trailing_slashes_do_not_matter() {
        assert_eq!(
            entry_left_behind(PROTOCOL_SFTP, "/srv/www/", "/srv/").as_deref(),
            Some("/srv/www")
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn local_paths_work_the_same_way() {
        assert_eq!(
            entry_left_behind(xsftp_core::PROTOCOL_LOCAL, "/home/me/docs", "/home/me").as_deref(),
            Some("/home/me/docs")
        );
    }
}
