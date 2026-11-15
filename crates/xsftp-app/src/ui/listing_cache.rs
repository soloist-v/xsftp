//! Remembers what each browser tab last listed, so a layout change (a new pane,
//! a tab moved to another pane) that re-mounts file lists does not make every
//! one of them list its folder over the network again.
//!
//! Only the layout code opens the cache, by calling [`ListingCache::keep`]: a
//! list mounting within [`KEEP_WINDOW`] of that call may reuse its entry. At any
//! other time a mount lists afresh, so what the user sees is never older than
//! the last time the list was loaded.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use xsftp_core::DirEntry;

/// How long after a layout change a re-mounting list may reuse its entries.
pub const KEEP_WINDOW: Duration = Duration::from_secs(2);

struct Remembered {
    session_id: String,
    path: String,
    entries: Vec<DirEntry>,
}

#[derive(Default)]
pub struct ListingCache {
    tabs: HashMap<String, Remembered>,
    kept_at: Option<Instant>,
}

impl ListingCache {
    /// Records what `tab_id` shows for `path` on `session_id`.
    pub fn remember(&mut self, tab_id: &str, session_id: &str, path: &str, entries: &[DirEntry]) {
        self.tabs.insert(
            tab_id.to_string(),
            Remembered { session_id: session_id.to_string(), path: path.to_string(), entries: entries.to_vec() },
        );
    }

    /// Opens the reuse window starting at `now`.
    pub fn keep(&mut self, now: Instant) {
        self.kept_at = Some(now);
    }

    /// What `tab_id` listed for exactly this session and folder, if the reuse
    /// window is open at `now`.
    pub fn reuse(&self, tab_id: &str, session_id: &str, path: &str, now: Instant) -> Option<Vec<DirEntry>> {
        let kept_at = self.kept_at?;
        if now.saturating_duration_since(kept_at) > KEEP_WINDOW {
            return None;
        }
        let found = self.tabs.get(tab_id)?;
        (found.session_id == session_id && found.path == path).then(|| found.entries.clone())
    }

    /// Gives `to` (a new tab showing the same place) what `from` listed.
    pub fn copy(&mut self, from: &str, to: &str) {
        let Some(found) = self.tabs.get(from) else {
            return;
        };
        let copy = Remembered { session_id: found.session_id.clone(), path: found.path.clone(), entries: found.entries.clone() };
        self.tabs.insert(to.to_string(), copy);
    }

    /// Forgets a closed tab.
    pub fn forget(&mut self, tab_id: &str) {
        self.tabs.remove(tab_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> DirEntry {
        DirEntry { name: name.into(), path: format!("/{name}"), is_dir: false, size: Some(1), modified: None }
    }

    #[test]
    fn nothing_is_reused_until_the_layout_code_opens_the_window() {
        let mut cache = ListingCache::default();
        cache.remember("t", "s", "/", &[entry("a")]);
        assert!(cache.reuse("t", "s", "/", Instant::now()).is_none());
    }

    #[test]
    fn a_remount_inside_the_window_gets_the_same_entries() {
        let mut cache = ListingCache::default();
        let start = Instant::now();
        cache.remember("t", "s", "/", &[entry("a"), entry("b")]);
        cache.keep(start);
        let names: Vec<String> =
            cache.reuse("t", "s", "/", start + Duration::from_millis(500)).expect("reused").into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["a", "b"]);
        // Several lists re-mount per layout change; the window serves all of them.
        assert!(cache.reuse("t", "s", "/", start + Duration::from_millis(900)).is_some());
    }

    #[test]
    fn the_window_closes() {
        let mut cache = ListingCache::default();
        let start = Instant::now();
        cache.remember("t", "s", "/", &[entry("a")]);
        cache.keep(start);
        assert!(cache.reuse("t", "s", "/", start + KEEP_WINDOW + Duration::from_millis(1)).is_none());
    }

    #[test]
    fn a_different_folder_session_or_tab_is_never_reused() {
        let mut cache = ListingCache::default();
        let start = Instant::now();
        cache.remember("t", "s", "/", &[entry("a")]);
        cache.keep(start);
        assert!(cache.reuse("t", "s", "/other", start).is_none());
        assert!(cache.reuse("t", "other", "/", start).is_none());
        assert!(cache.reuse("other", "s", "/", start).is_none());
    }

    #[test]
    fn a_copied_tab_starts_with_the_listing_of_the_original() {
        let mut cache = ListingCache::default();
        let start = Instant::now();
        cache.remember("t", "s", "/", &[entry("a")]);
        cache.copy("t", "u");
        cache.copy("missing", "v");
        cache.keep(start);
        assert_eq!(cache.reuse("u", "s", "/", start).expect("copied")[0].name, "a");
        assert!(cache.reuse("v", "s", "/", start).is_none());
    }

    #[test]
    fn a_newer_listing_replaces_the_older_one_and_forgetting_drops_it() {
        let mut cache = ListingCache::default();
        let start = Instant::now();
        cache.keep(start);
        cache.remember("t", "s", "/", &[entry("old")]);
        cache.remember("t", "s", "/", &[entry("new")]);
        assert_eq!(cache.reuse("t", "s", "/", start).expect("reused")[0].name, "new");
        cache.forget("t");
        assert!(cache.reuse("t", "s", "/", start).is_none());
    }
}
