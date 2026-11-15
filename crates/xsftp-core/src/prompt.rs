//! The questions tasks ask the user.
//!
//! Several tasks can wait for an answer at the same time. Their questions are
//! shown one by one, oldest first, and an answer can be applied to the whole
//! batch so a folder with hundreds of clashing files needs one click.

use std::collections::{HashMap, VecDeque};

use tokio::sync::oneshot;

use crate::model::{Prompt, Reply};

struct Pending {
    prompt: Prompt,
    reply: oneshot::Sender<Reply>,
}

#[derive(Default)]
pub struct PromptBook {
    queue: VecDeque<Pending>,
    standing: HashMap<String, Reply>,
}

impl PromptBook {
    /// Registers a question. A standing answer of the batch that this question
    /// offers settles it at once (`Err(reply)`); otherwise the receiver yields
    /// the user's answer.
    pub fn ask(&mut self, prompt: Prompt) -> Result<oneshot::Receiver<Reply>, Reply> {
        if prompt.batchable {
            if let Some(reply) = self.standing.get(&prompt.batch_id) {
                if prompt.options.contains(reply) {
                    return Err(*reply);
                }
            }
        }
        let (reply, receiver) = oneshot::channel();
        self.queue.push_back(Pending { prompt, reply });
        Ok(receiver)
    }

    /// The question the user should see now.
    pub fn current(&self) -> Option<Prompt> {
        self.queue.front().map(|pending| pending.prompt.clone())
    }

    /// Answers one task's question. A reply the question did not offer is
    /// ignored. With `apply_to_batch` (only for batchable questions) the reply
    /// also settles every waiting question of the batch that offers it, and
    /// every later one.
    pub fn answer(&mut self, task_id: &str, reply: Reply, apply_to_batch: bool) {
        let Some(position) = self.queue.iter().position(|pending| pending.prompt.task_id == task_id) else {
            return;
        };
        if !self.queue[position].prompt.options.contains(&reply) {
            return;
        }
        let Some(answered) = self.queue.remove(position) else {
            return;
        };
        let batch = answered.prompt.batch_id.clone();
        let batchable = answered.prompt.batchable;
        let _ = answered.reply.send(reply);
        if !(apply_to_batch && batchable) {
            return;
        }
        self.standing.insert(batch.clone(), reply);
        let mut kept = VecDeque::with_capacity(self.queue.len());
        for pending in self.queue.drain(..) {
            let covered = pending.prompt.batchable
                && pending.prompt.batch_id == batch
                && pending.prompt.options.contains(&reply);
            if covered {
                let _ = pending.reply.send(reply);
            } else {
                kept.push_back(pending);
            }
        }
        self.queue = kept;
    }

    /// Drops the question of a task that stopped waiting (cancelled or paused).
    pub fn withdraw(&mut self, task_id: &str) {
        self.queue.retain(|pending| pending.prompt.task_id != task_id);
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PromptSpec;

    fn exists(task: &str, batch: &str) -> Prompt {
        with(PromptSpec::exists("目标已存在", &format!("/dst/{task}"), Some("/src")), task, batch)
    }

    fn confirm(task: &str, batch: &str) -> Prompt {
        with(PromptSpec::confirm("继续吗", &format!("/dst/{task}")), task, batch)
    }

    fn with(spec: PromptSpec, task: &str, batch: &str) -> Prompt {
        Prompt {
            task_id: task.into(),
            batch_id: batch.into(),
            title: spec.title,
            subject: spec.subject,
            context: spec.context,
            options: spec.options,
            batchable: spec.batchable,
        }
    }

    fn current_task(book: &PromptBook) -> Option<String> {
        book.current().map(|prompt| prompt.task_id)
    }

    #[test]
    fn asks_in_arrival_order() {
        let mut book = PromptBook::default();
        let _a = book.ask(exists("a", "b1")).expect("queued");
        let _b = book.ask(exists("b", "b1")).expect("queued");
        assert_eq!(current_task(&book), Some("a".into()));
        book.answer("a", Reply::Skip, false);
        assert_eq!(current_task(&book), Some("b".into()));
        book.answer("b", Reply::Skip, false);
        assert!(book.is_empty());
    }

    #[tokio::test]
    async fn an_answer_reaches_only_its_task() {
        let mut book = PromptBook::default();
        let a = book.ask(exists("a", "b1")).expect("queued");
        let mut b = book.ask(exists("b", "b1")).expect("queued");
        book.answer("a", Reply::Overwrite, false);
        assert_eq!(a.await.expect("answer"), Reply::Overwrite);
        assert!(b.try_recv().is_err());
        assert_eq!(book.len(), 1);
    }

    #[tokio::test]
    async fn apply_to_all_settles_the_batch_and_later_questions() {
        let mut book = PromptBook::default();
        let a = book.ask(exists("a", "b1")).expect("queued");
        let b = book.ask(exists("b", "b1")).expect("queued");
        let _other = book.ask(exists("c", "b2")).expect("queued");
        book.answer("a", Reply::Rename, true);
        assert_eq!(a.await.expect("a"), Reply::Rename);
        assert_eq!(b.await.expect("b"), Reply::Rename);
        assert_eq!(current_task(&book), Some("c".into()));
        assert!(matches!(book.ask(exists("d", "b1")), Err(Reply::Rename)));
        assert!(book.ask(exists("e", "b3")).is_ok());
    }

    #[tokio::test]
    async fn a_standing_answer_only_covers_questions_that_offer_it() {
        let mut book = PromptBook::default();
        let a = book.ask(exists("a", "b1")).expect("queued");
        let mut risky = book.ask(confirm("r", "b1")).expect("queued");
        book.answer("a", Reply::Overwrite, true);
        assert_eq!(a.await.expect("a"), Reply::Overwrite);
        assert!(risky.try_recv().is_err(), "Overwrite is not an answer to a yes/no question");
        assert_eq!(current_task(&book), Some("r".into()));
        assert!(book.ask(confirm("s", "b1")).is_ok(), "later yes/no questions still ask");
    }

    #[tokio::test]
    async fn replies_the_question_did_not_offer_are_ignored() {
        let mut book = PromptBook::default();
        let mut waiting = book.ask(confirm("a", "b1")).expect("queued");
        book.answer("a", Reply::Overwrite, false);
        assert!(waiting.try_recv().is_err());
        assert_eq!(book.len(), 1);
        book.answer("a", Reply::Proceed, true);
        assert_eq!(waiting.await.expect("answer"), Reply::Proceed);
    }

    #[test]
    fn questions_that_are_not_batchable_never_leave_a_standing_answer() {
        let mut book = PromptBook::default();
        let mut single = confirm("a", "b1");
        single.batchable = false;
        let _a = book.ask(single).expect("queued");
        book.answer("a", Reply::Proceed, true);
        assert!(book.ask(confirm("b", "b1")).is_ok());
    }

    #[test]
    fn withdrawn_questions_disappear() {
        let mut book = PromptBook::default();
        let _a = book.ask(exists("a", "b1")).expect("queued");
        let _b = book.ask(exists("b", "b1")).expect("queued");
        book.withdraw("a");
        assert_eq!(current_task(&book), Some("b".into()));
        book.answer("missing", Reply::Skip, true);
        assert_eq!(book.len(), 1);
    }
}
