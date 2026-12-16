//! Keep one dirty bit per open listing, independent of task history and progress.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use super::{lock, paths, TaskRecord, OP_DELETE, OP_EXTRACT, OP_MOVE};

struct Directory {
    session: String,
    protocol: String,
    path: String,
    changed: AtomicBool,
}

/// A one-shot watch. Dropping the cached listing also releases its subscription.
pub struct DirectoryWatch(Arc<Directory>);

impl DirectoryWatch {
    pub fn has_changed(&self) -> bool {
        self.0.changed.load(Ordering::Acquire)
    }
}

#[derive(Default)]
pub(super) struct Directories(Mutex<Vec<Weak<Directory>>>);

impl Directories {
    pub(super) fn watch(&self, session: &str, protocol: &str, path: &str) -> DirectoryWatch {
        let directory = Arc::new(Directory {
            session: session.into(),
            protocol: protocol.into(),
            path: path.into(),
            changed: AtomicBool::new(false),
        });
        let mut watchers = lock(&self.0);
        watchers.retain(|watch| watch.strong_count() > 0);
        watchers.push(Arc::downgrade(&directory));
        DirectoryWatch(directory)
    }

    pub(super) fn completed(&self, task: &TaskRecord) {
        if task.op != OP_DELETE {
            self.changed(
                &task.dest_session_id,
                &task.dest_path,
                task.is_dir || task.op == OP_EXTRACT,
            );
        }
        if matches!(task.op.as_str(), OP_MOVE | OP_DELETE) {
            self.changed(&task.source_session_id, &task.source_path, task.is_dir);
        }
    }

    // A single-step tree operation (e.g. a server-side move) may also affect
    // open directories inside the tree. Expanded copies report each child instead.
    pub(super) fn changed(&self, session: &str, path: &str, tree: bool) {
        let mut watchers = lock(&self.0);
        watchers.retain(|watch| {
            let Some(dir) = watch.upgrade() else {
                return false;
            };
            if dir.session == session
                && (paths::parent(&dir.protocol, path)
                    .is_some_and(|parent| paths::same_path(&dir.protocol, &parent, &dir.path))
                    || tree && paths::is_within(&dir.protocol, path, &dir.path))
            {
                dir.changed.store(true, Ordering::Release);
                return false;
            }
            true
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PROTOCOL_SFTP;

    #[test]
    fn bursts_coalesce_per_listing_and_do_not_replay_to_new_windows() {
        let changes = Directories::default();
        let watch = |session, dir| changes.watch(session, PROTOCOL_SFTP, dir);
        let first = watch("a", "/dest");
        let second = watch("a", "/dest/./");
        let other = watch("b", "/dest");
        let nested = watch("a", "/dest/folder");
        for i in 0..2_000 {
            changes.changed("a", &format!("/dest/file-{i}"), false);
        }
        assert!(first.has_changed() && second.has_changed());
        assert_eq!(lock(&changes.0).len(), 2);
        let fresh = watch("a", "/dest");
        assert!(!fresh.has_changed());
        changes.changed("a", "/dest/folder/file", false);
        assert!(nested.has_changed());
        assert!(!other.has_changed() && !fresh.has_changed());
    }

    #[test]
    fn tree_operations_include_open_descendants_but_not_similar_names() {
        let changes = Directories::default();
        let watch = |path| changes.watch("remote", PROTOCOL_SFTP, path);
        let parent = watch("/");
        let target = watch("/data");
        let child = watch("/data/nested");
        let sibling = watch("/database");
        changes.changed("remote", "/data", true);
        assert!(parent.has_changed() && target.has_changed() && child.has_changed());
        assert!(!sibling.has_changed());
    }
}
