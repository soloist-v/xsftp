//! Recent task failures, so each window can toast the ones it has not shown yet.

use std::collections::VecDeque;

use crate::model::TaskFailure;

const KEEP: usize = 64;

#[derive(Default)]
pub struct FailureLog {
    next: u64,
    items: VecDeque<TaskFailure>,
}

impl FailureLog {
    pub fn record(&mut self, op: &str, name: &str, message: &str) {
        self.next += 1;
        self.items.push_back(TaskFailure {
            seq: self.next,
            op: op.to_string(),
            name: name.to_string(),
            message: message.to_string(),
        });
        while self.items.len() > KEEP {
            self.items.pop_front();
        }
    }

    /// Position after the newest failure; a window starts reading from here.
    pub fn cursor(&self) -> u64 {
        self.next
    }

    /// Failures newer than `cursor`, with the cursor to continue from.
    pub fn since(&self, cursor: u64) -> (u64, Vec<TaskFailure>) {
        let fresh = self.items.iter().filter(|item| item.seq > cursor).cloned().collect();
        (self.next, fresh)
    }
}

#[cfg(test)]
mod tests {
    use super::FailureLog;

    #[test]
    fn each_reader_sees_every_failure_once() {
        let mut log = FailureLog::default();
        let start = log.cursor();
        log.record("delete", "a", "denied");
        log.record("copy", "b", "full");
        let (cursor, first) = log.since(start);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].name, "a");
        let (cursor, again) = log.since(cursor);
        assert!(again.is_empty());
        log.record("move", "c", "gone");
        let (_, next) = log.since(cursor);
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].message, "gone");
        // A window opened later does not replay old failures.
        let (_, late) = log.since(log.cursor());
        assert!(late.is_empty());
    }

    #[test]
    fn keeps_only_recent_failures() {
        let mut log = FailureLog::default();
        for index in 0..200 {
            log.record("copy", &index.to_string(), "x");
        }
        let (_, all) = log.since(0);
        assert_eq!(all.len(), super::KEEP);
        assert_eq!(all.last().map(|item| item.seq), Some(200));
    }
}
