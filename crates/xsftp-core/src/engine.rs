use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

use crate::cache::ByteCache;
use crate::db::{Db, TaskRecord};
use crate::error::{Error, Result};
use crate::failure::FailureLog;
use crate::fs::remove_tree;
use crate::fs::{RemoteFs, SessionRegistry};
use crate::model::{
    Prompt, PromptSpec, Reply, Session, TaskFailure, TaskView, OP_COMPRESS, OP_COPY, OP_DELETE,
    OP_EXTRACT, OP_MOVE, OP_OVERWRITE, PROTOCOL_LOCAL, PROTOCOL_SFTP, TASK_CANCELLED,
    TASK_AWAITING, TASK_AWAITING_LEGACY, TASK_COMPLETED, TASK_FAILED, TASK_PAUSED, TASK_QUEUED, TASK_RUNNING,
    TASK_SKIPPED,
};
use crate::ops::{self, TaskPayload};
use crate::paths;
use crate::prompt::PromptBook;
use crate::relay::{plan_resume, relay, ResumePlan};

mod replacement;
use replacement::Replacement;
mod same_endpoint;
mod directories;
pub use directories::DirectoryWatch;

enum Control {
    Pause,
    Cancel,
}

enum Stop {
    Done,
    /// Directory creation and deferred source removal notify their own watchers.
    Expanded,
    Skipped,
}

/// How a task's destination stands once the user has been asked.
enum Target {
    /// Nothing in the way (or renamed to a free name): write to `task.dest_path`.
    Free,
    /// The user chose to replace what is there; the caller does the replacing.
    Replace,
    /// A directory meets a directory: contents are merged entry by entry.
    Merge,
    Skip,
}

const EXISTS_TITLE: &str = "目标已存在";
const ARCHIVE_EXISTS_TITLE: &str = "压缩包已存在";

const SPEED_SAMPLE_INTERVAL: Duration = Duration::from_millis(250);
const SPEED_WARMUP: Duration = Duration::from_secs(1);
const SPEED_STALE_AFTER: Duration = Duration::from_secs(5);
const SPEED_TIME_CONSTANT_SECS: f64 = 4.0;

#[derive(Default)]
struct SpeedMeter {
    sample: Option<(Instant, u64)>,
    active_since: Option<Instant>,
    last_progress: Option<Instant>,
    ema_bps: f64,
}

impl SpeedMeter {
    fn new() -> Self {
        Self::default()
    }

    fn observe_at(&mut self, bytes: u64, now: Instant) -> u64 {
        let Some((stamp, base)) = self.sample else {
            self.sample = Some((now, bytes));
            return 0;
        };
        let elapsed = now.saturating_duration_since(stamp);
        // Expire before accepting new progress so a resumed transfer cannot revive
        // an estimate that went stale between two observations.
        let stalled = self
            .last_progress
            .is_some_and(|stamp| now.saturating_duration_since(stamp) >= SPEED_STALE_AFTER);
        if bytes < base || elapsed >= SPEED_STALE_AFTER || stalled {
            *self = Self {
                sample: Some((now, bytes)),
                ..Self::default()
            };
            return 0;
        }
        // Reloads from task actions can arrive much faster than progress writes.
        // Keep those bytes until the next sample instead of creating a speed spike.
        if elapsed >= SPEED_SAMPLE_INTERVAL {
            self.sample = Some((now, bytes));
            let current = (bytes - base) as f64 / elapsed.as_secs_f64();
            if bytes > base {
                self.last_progress = Some(now);
                if self.active_since.is_none() {
                    self.active_since = Some(stamp);
                    self.ema_bps = current;
                } else {
                    let alpha = -(-elapsed.as_secs_f64() / SPEED_TIME_CONSTANT_SECS).exp_m1();
                    self.ema_bps += alpha * (current - self.ema_bps);
                }
            } else {
                // Zero-byte intervals are real samples too, including brief stalls.
                self.ema_bps *= (-elapsed.as_secs_f64() / SPEED_TIME_CONSTANT_SECS).exp();
            }
        }
        if self
            .active_since
            .is_some_and(|stamp| now.saturating_duration_since(stamp) >= SPEED_WARMUP)
        {
            self.ema_bps as u64
        } else {
            0
        }
    }
}

struct Inner {
    db: Db,
    registry: Arc<SessionRegistry>,
    /// Staging area for transfers that cannot stream (FTP between two remotes).
    cache_root: PathBuf,
    wake: Notify,
    /// Publish snapshots in query order, so an old reload cannot restore cleared rows.
    refresh: tokio::sync::Mutex<()>,
    views: watch::Sender<Arc<[TaskView]>>,
    directories: Arc<directories::Directories>,
    speeds: Mutex<HashMap<String, SpeedMeter>>,
    controls: Mutex<HashMap<String, Control>>,
    cancels: Mutex<HashMap<String, CancellationToken>>,
    prompts: Mutex<PromptBook>,
    /// Top-level task id -> the user action (batch) it belongs to.
    batches: Mutex<HashMap<String, String>>,
    failures: Mutex<FailureLog>,
}

#[derive(Clone)]
pub struct TransferEngine {
    inner: Arc<Inner>,
}

impl TransferEngine {
    pub fn start(db: Db, registry: SessionRegistry, data_dir: PathBuf) -> Self {
        let engine = Self {
            inner: Arc::new(Inner {
                db,
                registry: Arc::new(registry),
                cache_root: data_dir.join("cache"),
                wake: Notify::new(),
                refresh: tokio::sync::Mutex::new(()),
                views: watch::channel(Arc::from([])).0,
                directories: Arc::default(),
                speeds: Mutex::new(HashMap::new()),
                controls: Mutex::new(HashMap::new()),
                cancels: Mutex::new(HashMap::new()),
                prompts: Mutex::new(PromptBook::default()),
                batches: Mutex::new(HashMap::new()),
                failures: Mutex::new(FailureLog::default()),
            }),
        };
        let inner = Arc::clone(&engine.inner);
        tokio::spawn(async move {
            if let Err(err) = inner.reload().await {
                tracing::error!("load transfer tasks: {err}");
            }
            inner.schedule().await;
        });
        engine
    }

    pub fn wake(&self) {
        self.inner.wake.notify_one();
    }

    pub fn snapshot(&self) -> Vec<TaskView> {
        self.inner.views.borrow().to_vec()
    }

    /// The current immutable queue, and a wake only when the displayed state changes.
    pub fn subscribe(&self) -> watch::Receiver<Arc<[TaskView]>> {
        self.inner.views.subscribe()
    }

    /// Register before listing so a transfer that finishes during the read is not lost.
    pub fn watch_directory(&self, session: &Session, path: &str) -> DirectoryWatch {
        self.inner.directories.watch(&session.id, &session.protocol, path)
    }

    /// The oldest question a task is waiting to have answered.
    pub fn prompt(&self) -> Option<Prompt> {
        lock(&self.inner.prompts).current()
    }

    /// Answers a task's question; `apply_to_all` also settles the rest of its batch.
    pub fn answer(&self, task_id: &str, reply: Reply, apply_to_all: bool) {
        lock(&self.inner.prompts).answer(task_id, reply, apply_to_all);
    }

    /// Groups tasks created by one user action so one answer can cover all of them.
    pub fn register_batch(&self, task_ids: &[String]) {
        if task_ids.is_empty() {
            return;
        }
        let batch = uuid::Uuid::new_v4().to_string();
        let mut batches = lock(&self.inner.batches);
        for id in task_ids {
            batches.insert(id.clone(), batch.clone());
        }
    }

    /// Where a window starts reading failures, so it only reports new ones.
    pub fn failure_cursor(&self) -> u64 {
        lock(&self.inner.failures).cursor()
    }

    pub fn failures_since(&self, cursor: u64) -> (u64, Vec<TaskFailure>) {
        lock(&self.inner.failures).since(cursor)
    }

    pub fn pause(&self, task_id: &str) {
        let mut controls = lock(&self.inner.controls);
        controls.entry(task_id.to_string()).or_insert(Control::Pause);
        if let Some(token) = lock(&self.inner.cancels).get(task_id) {
            token.cancel();
        }
    }

    pub async fn cancel(&self, task_id: &str) -> Result<()> {
        {
            let mut controls = lock(&self.inner.controls);
            controls.insert(task_id.to_string(), Control::Cancel);
            if let Some(token) = lock(&self.inner.cancels).get(task_id) {
                token.cancel();
            }
        }
        self.inner.db.cancel_pending_task(task_id).await?;
        if !lock(&self.inner.cancels).contains_key(task_id) {
            if let Ok(task) = self.inner.db.task(task_id).await {
                self.inner.cleanup_replacement(&task).await;
            }
        }
        self.inner.reload().await?;
        self.wake();
        Ok(())
    }

    pub async fn retry(&self, task_id: &str) -> Result<()> {
        let task = self.inner.db.task(task_id).await?;
        if !is_settled(&task.status) || lock(&self.inner.cancels).contains_key(task_id) {
            return Err(Error::message("请先暂停或取消任务"));
        }
        lock(&self.inner.controls).remove(task_id);
        self.inner
            .db
            .set_task_status(task_id, TASK_QUEUED, None)
            .await?;
        lock(&self.inner.speeds).remove(task_id);
        self.inner.reload().await?;
        self.wake();
        Ok(())
    }

    pub async fn delete(&self, task_id: &str) -> Result<()> {
        self.cancel(task_id).await?;
        if let Ok(task) = self.inner.db.task(task_id).await {
            if let Some(path) = task.cache_path.as_deref() {
                let cache_root = self.inner.cache_root.clone();
                if Path::new(path).starts_with(&cache_root) {
                    let _ = tokio::fs::remove_file(path).await;
                }
            }
        }
        self.inner.db.delete_task(task_id).await?;
        self.inner.reload().await?;
        Ok(())
    }

    /// Removes finished task trees and publishes the list before cleaning their
    /// files in the background. Clearing history must not depend on the network.
    pub async fn clear_finished(&self) -> Result<usize> {
        let removed = self.inner.db.take_finished_tasks().await?;
        let count = removed.len();
        {
            let doomed: HashSet<_> = removed.iter().map(|task| task.id.as_str()).collect();
            lock(&self.inner.controls).retain(|id, _| !doomed.contains(id.as_str()));
        }
        if !removed.is_empty() {
            let inner = Arc::clone(&self.inner);
            tokio::spawn(async move {
                for task in removed {
                    if let Some(path) = task.cache_path.as_deref() {
                        if Path::new(path).starts_with(&inner.cache_root) {
                            let _ = tokio::fs::remove_file(path).await;
                        }
                    }
                    inner.cleanup_replacement(&task).await;
                }
            });
        }
        self.inner.reload().await?;
        Ok(count)
    }

}

impl Inner {
    async fn schedule(self: Arc<Self>) {
        let mut workers: Vec<tokio::task::JoinHandle<()>> = Vec::new();
        loop {
            workers.retain(|worker| !worker.is_finished());
            let limit = self.transfer_limit().await;
            while workers.len() < limit {
                match self.db.claim_next().await {
                    Ok(Some(task)) => {
                        let inner = Arc::clone(&self);
                        workers.push(tokio::spawn(async move {
                            inner.run(task).await;
                        }));
                    }
                    Ok(None) => break,
                    Err(err) => {
                        tracing::error!("claim transfer: {err}");
                        break;
                    }
                }
            }
            let _ = self.reload().await;
            tokio::select! {
                _ = self.wake.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(300)) => {}
            }
        }
    }

    async fn transfer_limit(&self) -> usize {
        self.db
            .load_settings()
            .await
            .map(|settings| settings.concurrent_transfers.max(1) as usize)
            .unwrap_or(3)
    }

    async fn run(&self, mut task: TaskRecord) {
        let token = CancellationToken::new();
        {
            // Registration and cancellation use the same lock order. A cancel
            // received after claiming but before starting must latch as well.
            let controls = lock(&self.controls);
            lock(&self.cancels).insert(task.id.clone(), token.clone());
            if controls.contains_key(&task.id) {
                token.cancel();
            }
        }
        let result = self.execute(&mut task, &token).await;
        let (status, error) = match result {
            Ok(Stop::Done) => {
                self.directories.completed(&task);
                (TASK_COMPLETED, None)
            }
            Ok(Stop::Expanded) => (TASK_COMPLETED, None),
            Ok(Stop::Skipped) => (TASK_SKIPPED, None),
            Err(Error::Cancelled) => match lock(&self.controls).get(&task.id) {
                Some(Control::Pause) => (TASK_PAUSED, None),
                _ => (TASK_CANCELLED, None),
            },
            Err(err) => {
                let message = err.to_string();
                lock(&self.failures).record(&task.op, &task_label(&task), &message);
                (TASK_FAILED, Some(message))
            }
        };
        if let Err(err) = self.db.set_task_status(&task.id, status, error.as_deref()).await {
            tracing::error!("update task status: {err}");
        }
        // A cancel may follow pause while the final status is being written.
        // Keep registration until that write completes, so retry cannot start
        // a second worker during finalization and a late cancel still wins.
        let cancelled_after_pause = status == TASK_PAUSED
            && matches!(lock(&self.controls).get(&task.id), Some(Control::Cancel));
        if cancelled_after_pause {
            if let Err(err) = self.db.cancel_pending_task(&task.id).await {
                tracing::error!("cancel paused task: {err}");
            }
        }
        if status == TASK_CANCELLED || cancelled_after_pause {
            self.cleanup_replacement(&task).await;
        }
        {
            let mut controls = lock(&self.controls);
            lock(&self.cancels).remove(&task.id);
            controls.remove(&task.id);
        }
        let _ = self.reload().await;
    }

    async fn execute(&self, task: &mut TaskRecord, cancel: &CancellationToken) -> Result<Stop> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        match task.op.as_str() {
            OP_DELETE => return self.delete(task, cancel).await,
            OP_COMPRESS => return self.compress(task, cancel).await,
            OP_EXTRACT => return self.extract(task, cancel).await,
            _ => {}
        }
        let source = self.db.session(&task.source_session_id).await?;
        let dest = self.db.session(&task.dest_session_id).await?;
        if matches!(task.op.as_str(), OP_COPY | OP_MOVE) && source.same_endpoint(&dest) {
            let fs = self.registry.transfer(&source).await?;
            self.check_transfer_alias(task, &fs, &source.protocol).await?;
            drop(fs);
            if task.is_dir {
                return self.same_endpoint_tree(task, &source, cancel).await;
            }
            if let Some(stop) = self.in_place(task, &source, &dest, cancel).await? {
                return Ok(stop);
            }
        }
        if task.is_dir {
            return self.expand_dir(task, cancel).await;
        }
        // Opening a connection takes several round trips; do both at once.
        let (src, mut dst) = tokio::try_join!(self.registry.transfer(&source), self.registry.transfer(&dest))?;
        let stat = src.stat(&task.source_path).await?;
        let total = stat.size;
        let mut replacement = Replacement::load(task)?;
        let mut replace_existing = replacement.is_some() || task.written_bytes > 0 || task.cached_bytes > 0;
        if replacement.is_none() && task.written_bytes == 0 && task.cached_bytes == 0 {
            match self.settle_target(task, &dst, &dest.protocol, false, EXISTS_TITLE, cancel).await? {
                Target::Skip => return Ok(Stop::Skipped),
                Target::Replace => {
                    replace_existing = true;
                    replacement = match Replacement::begin(&self.db, task, dst.as_ref()).await {
                        // A writable file may live in a directory where we cannot
                        // create entries. Preserve support for direct overwrites.
                        Err(Error::Io(err)) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                            dst = self.registry.transfer(&dest).await?;
                            None
                        }
                        outcome => outcome?,
                    };
                    if replacement.is_none() {
                        dst.reset_file(&task.dest_path).await.map_err(|err|
                            Error::message(format!("覆盖 {} 失败: {err}", task.dest_path)))?;
                    }
                }
                Target::Free | Target::Merge => {}
            }
        }
        if let Some(replacement) = &replacement {
            replacement.prepare(&self.db, task, dst.as_ref()).await?;
        }
        let write_path = replacement.as_ref().map_or_else(|| task.dest_path.clone(), |r| r.staging_path.clone());
        if total == Some(0) {
            dst.reset_file(&write_path).await?;
            if let Some(replacement) = &replacement {
                replacement.commit(dst.as_ref(), 0, cancel).await?;
            }
            if task.op == OP_MOVE || task.op == OP_OVERWRITE {
                src.remove_file(&task.source_path).await?;
            }
            return Ok(Stop::Done);
        }
        if task.op == OP_COPY && source.protocol == PROTOCOL_SFTP && source.same_endpoint(&dest)
            && same_endpoint::server_tools(&self.registry, &source, cancel).await?
        {
            self.db.set_task_progress(&task.id, 0, 0, None).await?;
            same_endpoint::server_copy(&self.registry, &source, dst.as_ref(), &task.source_path,
                &write_path, false, replace_existing, cancel).await?;
            if let Some(replacement) = &replacement {
                replacement.commit(dst.as_ref(), total.unwrap_or(0), cancel).await?;
            }
            if let Some(size) = total {
                self.db.set_task_progress(&task.id, size, size, Some(size)).await?;
            }
            return Ok(Stop::Done);
        }
        let total = total.unwrap_or(0);
        let cached_now = Arc::new(AtomicU64::new(task.cached_bytes));
        let written_now = Arc::new(AtomicU64::new(task.written_bytes));
        let same_local = source.is_local() && dest.is_local();
        let progress_stop = CancelOnDrop(CancellationToken::new());
        if same_local {
            spawn_counter_watch(
                self.db.clone(),
                task.id.clone(),
                Arc::clone(&written_now),
                Arc::clone(&written_now),
                total,
                progress_stop.0.clone(),
            );
            copy_local(
                &task.source_path,
                &write_path,
                task.written_bytes,
                &written_now,
                cancel,
            )
            .await?;
            cached_now.store(written_now.load(Ordering::Relaxed), Ordering::Relaxed);
        } else if src.supports_streaming() && dst.supports_streaming() {
            let dest_size = if task.written_bytes > 0 {
                dst.stat(&write_path).await.ok().and_then(|stat| stat.size)
            } else {
                None
            };
            let start = match plan_resume(task.written_bytes, task.total_bytes, total, dest_size) {
                ResumePlan::Continue(offset) => offset,
                ResumePlan::Restart => {
                    dst.reset_file(&write_path).await?;
                    0
                }
            };
            cached_now.store(start, Ordering::Relaxed);
            written_now.store(start, Ordering::Relaxed);
            spawn_counter_watch(
                self.db.clone(),
                task.id.clone(),
                Arc::clone(&cached_now),
                Arc::clone(&written_now),
                total,
                progress_stop.0.clone(),
            );
            let mut reader = ops::cancellable(cancel, src.open_source(&task.source_path, start)).await?;
            let sink = ops::cancellable(cancel, dst.open_sink(&write_path, start)).await?;
            relay(
                reader.as_mut(),
                sink,
                start,
                &cached_now,
                &written_now,
                cancel,
            )
            .await?;
        } else if source.is_local() {
            let cache = ByteCache::open(Path::new(&task.source_path), total, Some(total)).await?;
            cache.commit_cached(total);
            cache.mark_pull_done();
            cache.commit_delivered(task.written_bytes);
            cached_now.store(total, Ordering::Relaxed);
            spawn_cache_watch(
                self.db.clone(),
                task.id.clone(),
                Arc::clone(&cache),
                total,
                false,
                progress_stop.0.clone(),
            );
            let written = dst
                .push_from(&write_path, task.written_bytes, Arc::clone(&cache), cancel.clone())
                .await?;
            written_now.store(written, Ordering::Relaxed);
        } else if dest.is_local() {
            let cache = ByteCache::open(
                Path::new(&write_path),
                task.written_bytes,
                if total == 0 { None } else { Some(total) },
            )
            .await?;
            spawn_cache_watch(
                self.db.clone(),
                task.id.clone(),
                Arc::clone(&cache),
                total,
                true,
                progress_stop.0.clone(),
            );
            let pulled = src
                .pull_into(
                    &task.source_path,
                    task.written_bytes,
                    total,
                    Arc::clone(&cache),
                    cancel.clone(),
                )
                .await?;
            cached_now.store(pulled, Ordering::Relaxed);
            written_now.store(pulled, Ordering::Relaxed);
        } else {
            let cache_path = match task.cache_path.clone() {
                Some(path) => PathBuf::from(path),
                None => {
                    let root = self.cache_root.clone();
                    let path = root.join(&task.id);
                    self.db.set_task_cache(&task.id, &path.to_string_lossy()).await?;
                    path
                }
            };
            let cache = ByteCache::open(
                &cache_path,
                task.cached_bytes,
                if total == 0 { None } else { Some(total) },
            )
            .await?;
            cache.commit_delivered(task.written_bytes.min(cache.cached()));
            spawn_cache_watch(
                self.db.clone(),
                task.id.clone(),
                Arc::clone(&cache),
                total,
                false,
                progress_stop.0.clone(),
            );
            let pull_cache = Arc::clone(&cache);
            let push_cache = Arc::clone(&cache);
            let source_path = task.source_path.clone();
            let dest_path = write_path.clone();
            let start_cached = cache.cached();
            let start_written = task.written_bytes.min(start_cached);
            let cancel_push = cancel.clone();
            let src_pull = Arc::clone(&src);
            let dst_push = Arc::clone(&dst);
            let pull = async move {
                src_pull
                    .pull_into(&source_path, start_cached, total, pull_cache, cancel.clone())
                    .await
            };
            let push = async move {
                dst_push
                    .push_from(&dest_path, start_written, push_cache, cancel_push)
                    .await
            };
            let (pulled, pushed) = tokio::try_join!(pull, push)?;
            cached_now.store(pulled, Ordering::Relaxed);
            written_now.store(pushed, Ordering::Relaxed);
        }
        if let Some(replacement) = &replacement {
            replacement.commit(dst.as_ref(), written_now.load(Ordering::Relaxed), cancel).await?;
        }
        self.db
            .set_task_progress(
                &task.id,
                cached_now.load(Ordering::Relaxed),
                written_now.load(Ordering::Relaxed),
                if total == 0 { None } else { Some(total) },
            )
            .await?;
        if task.op == OP_MOVE || task.op == OP_OVERWRITE {
            let source_stat = src.stat(&task.source_path).await?;
            let dest_stat = dst.stat(&task.dest_path).await?;
            if source_stat.size != dest_stat.size {
                return Err(Error::message("size mismatch after transfer"));
            }
            src.remove_file(&task.source_path).await?;
        }
        let _ = same_local;
        Ok(Stop::Done)
    }

    async fn check_transfer_alias(&self, task: &TaskRecord, fs: &Arc<dyn RemoteFs>, protocol: &str) -> Result<()> {
        if fs.same_file(&task.source_path, &task.dest_path).await? {
            return Err(Error::message("源和目标是同一文件或目录，已停止操作"));
        }
        if task.is_dir {
            let source = fs.canonicalize(&task.source_path).await?;
            if let Some(parent) = paths::parent(protocol, &task.dest_path) {
                match fs.canonicalize(&parent).await {
                    Ok(parent) if paths::is_within(protocol, &source, &parent) => {
                        return Err(Error::message("不能把目录放进它自己里面"));
                    }
                    Err(err) if !err.is_not_found() => return Err(err),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Asks the user (or applies a standing "apply to all" answer). While
    /// waiting, the task shows as awaiting, and the question is withdrawn if
    /// the task is cancelled or paused meanwhile.
    async fn ask(&self, task: &TaskRecord, cancel: &CancellationToken, spec: PromptSpec) -> Result<Reply> {
        let prompt = Prompt {
            task_id: task.id.clone(),
            batch_id: self.batch_of(task).await?,
            title: spec.title,
            subject: spec.subject,
            context: spec.context,
            options: spec.options,
            batchable: spec.batchable,
        };
        let answer = lock(&self.prompts).ask(prompt);
        let receiver = match answer {
            Err(reply) => return Ok(reply),
            Ok(receiver) => receiver,
        };
        self.db.set_task_status(&task.id, TASK_AWAITING, None).await?;
        let _ = self.reload().await;
        let reply = tokio::select! {
            answered = receiver => answered.map_err(|_| Error::Cancelled),
            _ = cancel.cancelled() => {
                lock(&self.prompts).withdraw(&task.id);
                Err(Error::Cancelled)
            }
        }?;
        self.db.set_task_status(&task.id, TASK_RUNNING, None).await?;
        let _ = self.reload().await;
        Ok(reply)
    }

    /// The batch a task belongs to: that of its top-level ancestor, or the
    /// ancestor's own id when it was queued outside any registered batch.
    async fn batch_of(&self, task: &TaskRecord) -> Result<String> {
        let mut current = task.clone();
        loop {
            if let Some(batch) = lock(&self.batches).get(&current.id) {
                return Ok(batch.clone());
            }
            match current.parent_id.clone() {
                Some(parent) => current = self.db.task(&parent).await?,
                None => return Ok(current.id),
            }
        }
    }

    async fn delete(&self, task: &TaskRecord, cancel: &CancellationToken) -> Result<Stop> {
        let session = self.db.session(&task.source_session_id).await?;
        ops::delete_path(&self.registry, &session, &task.source_path, task.is_dir, cancel).await?;
        Ok(Stop::Done)
    }

    async fn compress(&self, task: &TaskRecord, cancel: &CancellationToken) -> Result<Stop> {
        let TaskPayload::Compress { names, format } = TaskPayload::decode(task.payload.as_deref())? else {
            return Err(Error::message("任务参数不匹配"));
        };
        let mut task = task.clone();
        let session = self.db.session(&task.source_session_id).await?;
        let fs = self.registry.transfer(&session).await?;
        match self.settle_target(&mut task, &fs, &session.protocol, false, ARCHIVE_EXISTS_TITLE, cancel).await? {
            Target::Skip => return Ok(Stop::Skipped),
            Target::Replace => fs.remove_file(&task.dest_path).await?,
            Target::Free | Target::Merge => {}
        }
        let archive = task.dest_path.clone();
        ops::compress(&self.registry, &session, &task.source_path, &names, &archive, format, cancel).await?;
        Ok(Stop::Done)
    }

    async fn extract(&self, task: &TaskRecord, cancel: &CancellationToken) -> Result<Stop> {
        let TaskPayload::Extract { overwrite } = TaskPayload::decode(task.payload.as_deref())? else {
            return Err(Error::message("任务参数不匹配"));
        };
        let session = self.db.session(&task.source_session_id).await?;
        ops::extract(&self.registry, &session, &task.source_path, &task.dest_path, overwrite, cancel).await?;
        Ok(Stop::Done)
    }

    /// Copy or move inside one endpoint without moving bytes through this
    /// machine. `None` means "not handled here": the generic transfer runs.
    async fn in_place(
        &self,
        task: &mut TaskRecord,
        source: &Session,
        dest: &Session,
        cancel: &CancellationToken,
    ) -> Result<Option<Stop>> {
        let moving = task.op == OP_MOVE;
        if source.protocol == PROTOCOL_SFTP && moving {
            self.sftp_move(task, source, dest, cancel).await
        } else if source.is_local() && moving {
            self.local_move(task, source, dest, cancel).await
        } else {
            Ok(None)
        }
    }

    async fn sftp_move(
        &self,
        task: &mut TaskRecord,
        source: &Session,
        dest: &Session,
        cancel: &CancellationToken,
    ) -> Result<Option<Stop>> {
        let fs = self.registry.transfer(source).await?;
        let stat = fs.stat(&task.source_path).await?;
        let replacing = match self.settle_target(task, &fs, &dest.protocol, stat.is_dir, EXISTS_TITLE, cancel).await? {
            Target::Skip => return Ok(Some(Stop::Skipped)),
            Target::Merge => return Ok(None),
            Target::Replace => true,
            Target::Free => false,
        };
        let dest_path = task.dest_path.clone();
        // Unknown total: the bar shows activity instead of a stuck 0%.
        self.db.set_task_progress(&task.id, 0, 0, None).await?;
        // Metadata-only moves use the adaptive client's SFTP RENAME. If the
        // server cannot rename across filesystems, the normal adaptive relay
        // copies the bytes and checks file sizes before removing the source.
        let renamed = if replacing && fs.supports_atomic_replace() {
            fs.replace_file(&task.source_path, &dest_path).await
        } else if replacing {
            fs.remove_file(&dest_path).await?;
            fs.rename(&task.source_path, &dest_path).await
        } else { fs.rename(&task.source_path, &dest_path).await };
        if let Err(err) = renamed {
            if err.is_connection_error() { return Err(err); }
            if same_endpoint::server_tools(&self.registry, source, cancel).await? {
                let flags = if replacing { "-fT" } else { "-nT" };
                let command = format!("mv {flags} -- {} {}", crate::terminal::shell_quote(&task.source_path), crate::terminal::shell_quote(&dest_path));
                ops::cancellable(cancel, self.registry.exec_sftp(source, &command)).await?;
                same_endpoint::confirm_move(fs.as_ref(), &task.source_path).await?;
            } else {
                if replacing && fs.supports_atomic_replace() {
                    Replacement::begin(&self.db, task, fs.as_ref()).await?;
                }
                return Ok(None);
            }
        }
        if let Some(size) = stat.size {
            self.db.set_task_progress(&task.id, size, size, Some(size)).await?;
        }
        Ok(Some(Stop::Done))
    }

    async fn local_move(
        &self,
        task: &mut TaskRecord,
        source: &Session,
        dest: &Session,
        cancel: &CancellationToken,
    ) -> Result<Option<Stop>> {
        let fs = self.registry.transfer(source).await?;
        let stat = fs.stat(&task.source_path).await?;
        let replacing = match self.settle_target(task, &fs, &dest.protocol, stat.is_dir, EXISTS_TITLE, cancel).await? {
            Target::Skip => return Ok(Some(Stop::Skipped)),
            Target::Merge => return Ok(None),
            // A rename replaces an existing file in one step.
            Target::Replace => true,
            Target::Free => false,
        };
        let dest_path = task.dest_path.clone();
        match fs.rename(&task.source_path, &dest_path).await {
            Ok(()) => Ok(Some(Stop::Done)),
            Err(Error::Io(err)) if err.kind() == std::io::ErrorKind::CrossesDevices => {
                // Another drive: the generic transfer copies and then deletes.
                // It must find a free destination, so a file the user agreed
                // to replace is cleared here.
                if replacing {
                    fs.remove_file(&dest_path).await?;
                }
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    /// Looks at the destination of a task and, when something is already
    /// there, asks the user what to do. Shared by every operation that writes
    /// a new item (transfers, in-place copy and move, compress).
    ///
    /// On `Rename` the task's destination is changed to the free name, in the
    /// database and in `task`. On `Replace` the existing item is left for the
    /// caller to overwrite in whatever way suits it.
    async fn settle_target(
        &self,
        task: &mut TaskRecord,
        fs: &Arc<dyn RemoteFs>,
        protocol: &str,
        incoming_is_dir: bool,
        title: &str,
        cancel: &CancellationToken,
    ) -> Result<Target> {
        self.settle_entry(task, fs, protocol, incoming_is_dir, title, cancel, true).await
    }

    async fn settle_entry(
        &self,
        task: &mut TaskRecord,
        fs: &Arc<dyn RemoteFs>,
        protocol: &str,
        incoming_is_dir: bool,
        title: &str,
        cancel: &CancellationToken,
        persist: bool,
    ) -> Result<Target> {
        let existing = match fs.stat(&task.dest_path).await {
            Err(Error::NotFound(_)) => return Ok(Target::Free),
            Err(err) => return Err(err),
            Ok(mut existing) => {
                if existing.is_dir && !incoming_is_dir && fs.is_symlink(&task.source_path).await?
                    && fs.is_symlink(&task.dest_path).await? {
                    existing.is_dir = false;
                }
                existing
            },
        };
        if incoming_is_dir && existing.is_dir {
            return Ok(Target::Merge);
        }
        if incoming_is_dir != existing.is_dir {
            return Err(Error::message(format!("目标已存在且类型不同: {}", task.dest_path)));
        }
        let reply = if task.op == OP_OVERWRITE {
            Reply::Overwrite
        } else {
            let spec = PromptSpec::exists(title, &task.dest_path, Some(&task.source_path));
            self.ask(task, cancel, spec).await?
        };
        match reply {
            Reply::Skip => Ok(Target::Skip),
            Reply::Overwrite => {
                // The destination can change while a conflict dialog is open.
                if matches!(task.op.as_str(), OP_COPY | OP_MOVE) {
                    let source = self.db.session(&task.source_session_id).await?;
                    let dest = self.db.session(&task.dest_session_id).await?;
                    if source.same_endpoint(&dest) && !fs.is_symlink(&task.source_path).await? {
                        self.check_transfer_alias(task, fs, protocol).await?;
                    }
                }
                Ok(Target::Replace)
            }
            Reply::Rename => {
                let renamed = self.free_name(fs, protocol, &task.dest_path).await?;
                if persist { self.db.set_task_dest(&task.id, &renamed, task.cache_path.as_deref()).await?; }
                task.dest_path = renamed;
                Ok(Target::Free)
            }
            Reply::Proceed | Reply::Decline => Err(Error::message("unexpected answer to an exists question")),
        }
    }

    async fn free_name(
        &self,
        dst: &Arc<dyn crate::fs::RemoteFs>,
        protocol: &str,
        dest_path: &str,
    ) -> Result<String> {
        let parent = paths::parent(protocol, dest_path).unwrap_or_else(|| {
            if protocol == PROTOCOL_LOCAL {
                String::new()
            } else {
                "/".into()
            }
        });
        let name = paths::file_name(protocol, dest_path);
        for index in 1..10_000 {
            let candidate = paths::numbered_name(&name, index);
            let path = if parent.is_empty() {
                candidate.clone()
            } else {
                paths::join(protocol, &parent, &candidate)
            };
            match dst.stat(&path).await {
                Err(Error::NotFound(_)) => return Ok(path),
                Ok(_) => continue,
                Err(err) => return Err(err),
            }
        }
        Err(Error::message("could not find a free destination name"))
    }

    async fn expand_dir(&self, task: &TaskRecord, cancel: &CancellationToken) -> Result<Stop> {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let source = self.db.session(&task.source_session_id).await?;
        let dest = self.db.session(&task.dest_session_id).await?;
        let src = self.registry.transfer(&source).await?;
        let dst = self.registry.transfer(&dest).await?;
        match dst.mkdir(&task.dest_path).await {
            Ok(()) => self.directories.changed(&dest.id, &task.dest_path, false),
            Err(err) => match dst.stat(&task.dest_path).await {
                Ok(stat) if stat.is_dir => {}
                _ => return Err(err),
            },
        }
        let entries = src.list(&task.source_path).await?;
        for entry in entries {
            if entry.name == "." || entry.name == ".." {
                continue;
            }
            self.db
                .insert_task(&crate::model::NewTask {
                    parent_id: Some(task.id.clone()),
                    op: task.op.clone(),
                    source_session_id: task.source_session_id.clone(),
                    source_name: task.source_name.clone(),
                    source_path: entry.path.clone(),
                    dest_session_id: task.dest_session_id.clone(),
                    dest_name: task.dest_name.clone(),
                    dest_path: paths::join(&dest.protocol, &task.dest_path, &entry.name),
                    is_dir: entry.is_dir,
                    total_bytes: entry.size,
                    cache_path: None,
                    payload: None,
                })
                .await?;
        }
        if task.op == OP_MOVE {
            let db = self.db.clone();
            let registry = Arc::clone(&self.registry);
            let directories = Arc::clone(&self.directories);
            let root_id = task.id.clone();
            let source_session = task.source_session_id.clone();
            let source_path = task.source_path.clone();
            tokio::spawn(async move {
                // The source folder goes only after everything below it has
                // really arrived. Skipped entries stay behind with it.
                loop {
                    let tasks = match descendants(&db, &root_id).await {
                        Ok(tasks) => tasks,
                        Err(_) => return,
                    };
                    // A cleared history is not evidence that every child moved.
                    // In particular, never remove skipped source files after clear.
                    if tasks.is_empty() && db.task(&root_id).await.is_err() { return; }
                    if tasks.iter().all(|child| is_settled(&child.status)) {
                        if tasks.iter().all(|child| child.status == TASK_COMPLETED) {
                            if let Ok(session) = db.session(&source_session).await {
                                if let Ok(fs) = registry.transfer(&session).await {
                                    if remove_tree(fs.as_ref(), &source_path, true).await.is_ok() {
                                        directories.changed(&source_session, &source_path, true);
                                    }
                                }
                            }
                        }
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
            });
        }
        self.wake.notify_one();
        Ok(Stop::Expanded)
    }

    async fn reload(&self) -> Result<()> {
        let _refresh = self.refresh.lock().await;
        let tasks = display_order(self.db.list_tasks().await?);
        let mut speeds = lock(&self.speeds);
        let views = task_views(tasks, &mut speeds, Instant::now());
        self.views.send_if_modified(|current| {
            if current.as_ref() == views.as_slice() {
                false
            } else {
                *current = views.into();
                true
            }
        });
        Ok(())
    }
}

fn task_views(
    tasks: Vec<TaskRecord>,
    speeds: &mut HashMap<String, SpeedMeter>,
    now: Instant,
) -> Vec<TaskView> {
    {
        let running: HashSet<_> = tasks
            .iter()
            .filter(|task| task.status == TASK_RUNNING)
            .map(|task| task.id.as_str())
            .collect();
        // Paused, waiting, finished and deleted tasks must not retain old estimates.
        speeds.retain(|id, _| running.contains(id.as_str()));
    }
    tasks
        .into_iter()
        .map(|task| {
            let speed = if task.status == TASK_RUNNING {
                speeds
                    .entry(task.id.clone())
                    .or_insert_with(SpeedMeter::new)
                    .observe_at(task.written_bytes, now)
            } else {
                0
            };
            TaskView {
                id: task.id,
                parent_id: task.parent_id,
                op: task.op,
                source_session_id: task.source_session_id,
                source_name: task.source_name,
                source_path: task.source_path,
                dest_session_id: task.dest_session_id,
                dest_name: task.dest_name,
                dest_path: task.dest_path,
                is_dir: task.is_dir,
                total_bytes: task.total_bytes,
                cached_bytes: task.cached_bytes,
                written_bytes: task.written_bytes,
                speed_bps: speed,
                status: task.status,
                error: task.error,
            }
        })
        .collect()
}

async fn copy_local(
    source: &str,
    dest: &str,
    start: u64,
    written: &AtomicU64,
    cancel: &CancellationToken,
) -> Result<()> {
    let mut input = tokio::fs::File::open(source).await?;
    if let Some(parent) = Path::new(dest).parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut output = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .open(dest)
        .await?;
    if start == 0 {
        output.set_len(0).await?;
    }
    use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
    input.seek(std::io::SeekFrom::Start(start)).await?;
    output.seek(std::io::SeekFrom::Start(start)).await?;
    let mut offset = start;
    let mut buf = vec![0u8; crate::cache::CHUNK];
    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let n = input.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        output.write_all(&buf[..n]).await?;
        offset += n as u64;
        written.store(offset, Ordering::Relaxed);
    }
    output.flush().await?;
    Ok(())
}

struct CancelOnDrop(CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

fn spawn_cache_watch(
    db: Db,
    id: String,
    cache: Arc<ByteCache>,
    total: u64,
    mirror_cached: bool,
    stop: CancellationToken,
) {
    tokio::spawn(async move {
        loop {
            let cached = cache.cached();
            let written = if mirror_cached {
                cached
            } else {
                cache.delivered()
            };
            let _ = db
                .set_task_progress(&id, cached, written, if total == 0 { None } else { Some(total) })
                .await;
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
    });
}

fn spawn_counter_watch(
    db: Db,
    id: String,
    cached: Arc<AtomicU64>,
    written: Arc<AtomicU64>,
    total: u64,
    stop: CancellationToken,
) {
    tokio::spawn(async move {
        loop {
            let _ = db
                .set_task_progress(
                    &id,
                    cached.load(Ordering::Relaxed),
                    written.load(Ordering::Relaxed),
                    if total == 0 { None } else { Some(total) },
                )
                .await;
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
    });
}

/// Where a task's status puts it in the list: what is happening now first,
/// then what waits to run, then paused work, then everything that is over.
fn display_rank(status: &str) -> u8 {
    match status {
        TASK_RUNNING | TASK_AWAITING | TASK_AWAITING_LEGACY => 0,
        TASK_QUEUED => 1,
        TASK_PAUSED => 2,
        _ => 3,
    }
}

/// List order for the UI. `tasks` arrive oldest first; within each group the
/// newest comes first. Finished tasks, successful or not, share one group.
fn display_order(mut tasks: Vec<TaskRecord>) -> Vec<TaskRecord> {
    tasks.reverse();
    tasks.sort_by_key(|task| display_rank(&task.status));
    tasks
}

/// Every task below `root`, children and deeper, in discovery order.
async fn descendants(db: &Db, root: &str) -> Result<Vec<TaskRecord>> {
    let mut found = Vec::new();
    let mut frontier = vec![root.to_string()];
    while let Some(id) = frontier.pop() {
        for child in db.child_tasks(&id).await? {
            frontier.push(child.id.clone());
            found.push(child);
        }
    }
    Ok(found)
}

/// A task that will not change by itself any more.
fn is_settled(status: &str) -> bool {
    matches!(
        status,
        TASK_COMPLETED | TASK_FAILED | TASK_CANCELLED | TASK_SKIPPED | TASK_PAUSED
    )
}

/// Short name of what a task works on, for failure messages.
fn task_label(task: &TaskRecord) -> String {
    let path = if task.op == OP_COMPRESS {
        &task.dest_path
    } else {
        &task.source_path
    };
    path.split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .last()
        .unwrap_or(path)
        .to_string()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use super::{display_order, task_views, SpeedMeter};
    use crate::db::{clearable_ids, TaskRecord};

    fn record(id: &str, parent: Option<&str>, status: &str) -> TaskRecord {
        TaskRecord {
            id: id.into(),
            parent_id: parent.map(str::to_string),
            op: "copy".into(),
            source_session_id: String::new(),
            source_name: String::new(),
            source_path: String::new(),
            dest_session_id: String::new(),
            dest_name: String::new(),
            dest_path: String::new(),
            is_dir: false,
            total_bytes: None,
            cached_bytes: 0,
            written_bytes: 0,
            cache_path: None,
            status: status.into(),
            error: None,
            payload: None,
        }
    }

    #[test]
    fn the_list_shows_live_work_first_then_queued_then_paused_then_finished() {
        // Oldest first, as the database returns them.
        let tasks = vec![
            record("old-done", None, "completed"),
            record("old-run", None, "running"),
            record("paused", None, "paused"),
            record("failed", None, "failed"),
            record("queued", None, "queued"),
            record("asking", None, "awaiting"),
            record("skipped", None, "skipped"),
            record("cancelled", None, "cancelled"),
            record("new-run", None, "running"),
            record("new-done", None, "completed"),
        ];
        let order: Vec<_> = display_order(tasks).into_iter().map(|task| task.id).collect();
        assert_eq!(
            order,
            vec![
                "new-run", "asking", "old-run", // live work, newest first
                "queued", // waiting to run
                "paused",
                "new-done", "cancelled", "skipped", "failed", "old-done", // finished, newest first
            ]
        );
    }

    #[test]
    fn clearing_keeps_active_tasks_and_children_of_active_parents() {
        let tasks = vec![
            record("done", None, "completed"),
            record("failed", None, "failed"),
            record("running", None, "running"),
            record("paused", None, "paused"),
            record("queued", None, "queued"),
            record("awaiting", None, "awaiting"),
            record("legacy-awaiting", None, "conflict"),
            record("dir", None, "running"),
            record("kid-done", Some("dir"), "completed"),
            record("kid-run", Some("dir"), "running"),
            record("old-dir", None, "completed"),
            record("old-kid", Some("old-dir"), "skipped"),
        ];
        let mut ids = clearable_ids(&tasks);
        ids.sort();
        assert_eq!(ids, vec!["done", "failed", "old-dir", "old-kid"]);
    }

    #[test]
    fn speed_warms_up_from_new_bytes_without_counting_the_existing_offset_or_startup_wait() {
        let mut meter = SpeedMeter::new();
        let start = Instant::now();
        let offset = 50_000_000;
        assert_eq!(meter.observe_at(offset, start), 0);
        assert_eq!(meter.observe_at(offset, start + Duration::from_secs(4)), 0);
        assert_eq!(
            meter.observe_at(offset + 2500, start + Duration::from_millis(4250)),
            0
        );
        assert_eq!(
            meter.observe_at(offset + 10_000, start + Duration::from_secs(5)),
            10_000
        );
    }

    #[test]
    fn speed_smoothing_follows_bandwidth_changes_independently_of_sample_spacing() {
        let start = Instant::now();
        let mut coarse = SpeedMeter::new();
        let mut irregular = SpeedMeter::new();
        for meter in [&mut coarse, &mut irregular] {
            assert_eq!(meter.observe_at(0, start), 0);
            assert_eq!(meter.observe_at(1000, start + Duration::from_secs(1)), 1000);
        }
        let coarse_speed = coarse.observe_at(19_000, start + Duration::from_secs(3));
        for (millis, bytes) in [(1250, 3250), (1600, 6400), (2100, 10_900)] {
            irregular.observe_at(bytes, start + Duration::from_millis(millis));
        }
        let irregular_speed = irregular.observe_at(19_000, start + Duration::from_secs(3));
        assert!(coarse_speed.abs_diff(irregular_speed) <= 1);
        assert!(
            (4100..4200).contains(&coarse_speed),
            "speed should approach the new 9000 B/s gradually"
        );
        let slower = coarse.observe_at(20_000, start + Duration::from_secs(4));
        assert!(slower > 1000 && slower < coarse_speed);
    }

    #[test]
    fn speed_decays_during_stalls_and_warms_up_again_after_progress_resumes() {
        let mut meter = SpeedMeter::new();
        let start = Instant::now();
        assert_eq!(meter.observe_at(0, start), 0);
        assert_eq!(
            meter.observe_at(1_000_000, start + Duration::from_secs(1)),
            1_000_000
        );
        let briefly_stalled = meter.observe_at(1_000_000, start + Duration::from_secs(2));
        assert!((770_000..790_000).contains(&briefly_stalled));
        let still_stalled = meter.observe_at(1_000_000, start + Duration::from_secs(5));
        assert!(still_stalled > 0 && still_stalled < briefly_stalled);
        assert_eq!(
            meter.observe_at(1_000_000, start + Duration::from_secs(6)),
            0
        );
        assert_eq!(
            meter.observe_at(1_001_000, start + Duration::from_millis(6250)),
            0
        );
        assert_eq!(
            meter.observe_at(1_004_000, start + Duration::from_secs(7)),
            4000
        );
    }

    #[test]
    fn progress_after_the_stall_timeout_cannot_revive_an_expired_estimate() {
        let mut meter = SpeedMeter::new();
        let start = Instant::now();
        meter.observe_at(0, start);
        assert_eq!(
            meter.observe_at(1_000_000, start + Duration::from_secs(1)),
            1_000_000
        );
        assert!(meter.observe_at(1_000_000, start + Duration::from_millis(5900)) > 0);
        assert_eq!(
            meter.observe_at(1_001_000, start + Duration::from_millis(6200)),
            0
        );
        assert_eq!(
            meter.observe_at(1_001_250, start + Duration::from_millis(6450)),
            0
        );
        assert_eq!(
            meter.observe_at(1_002_000, start + Duration::from_millis(7200)),
            1000
        );
    }

    #[test]
    fn frequent_or_duplicate_observations_do_not_lose_bytes_or_create_speed_spikes() {
        let mut meter = SpeedMeter::new();
        let start = Instant::now();
        assert_eq!(meter.observe_at(0, start), 0);
        for millis in (10..1000).step_by(10) {
            assert_eq!(
                meter.observe_at(millis, start + Duration::from_millis(millis)),
                0
            );
        }
        assert_eq!(meter.observe_at(1000, start + Duration::from_secs(1)), 1000);
        for _ in 0..10 {
            assert_eq!(meter.observe_at(1000, start + Duration::from_secs(1)), 1000);
        }
        assert_eq!(
            meter.observe_at(1100, start + Duration::from_millis(1010)),
            1000
        );
        assert_eq!(
            meter.observe_at(1250, start + Duration::from_millis(1250)),
            1000
        );
    }

    #[test]
    fn restarting_the_byte_counter_discards_the_old_speed() {
        let mut meter = SpeedMeter::new();
        let start = Instant::now();
        assert_eq!(meter.observe_at(0, start), 0);
        assert_eq!(
            meter.observe_at(1_000_000, start + Duration::from_secs(1)),
            1_000_000
        );
        assert_eq!(meter.observe_at(0, start + Duration::from_millis(1100)), 0);
        assert_eq!(
            meter.observe_at(50_000, start + Duration::from_millis(1350)),
            0
        );
        assert_eq!(
            meter.observe_at(200_000, start + Duration::from_millis(2100)),
            200_000
        );
    }

    #[test]
    fn long_sampling_gaps_discard_the_old_speed() {
        let mut meter = SpeedMeter::new();
        let start = Instant::now();
        assert_eq!(meter.observe_at(0, start), 0);
        assert_eq!(meter.observe_at(1000, start + Duration::from_secs(1)), 1000);
        assert_eq!(
            meter.observe_at(500_000, start + Duration::from_secs(10)),
            0
        );
        assert_eq!(
            meter.observe_at(500_250, start + Duration::from_millis(10_250)),
            0
        );
        assert_eq!(
            meter.observe_at(501_000, start + Duration::from_secs(11)),
            1000
        );
    }

    #[test]
    fn task_snapshots_reset_estimates_when_tasks_stop_running_and_prune_deleted_tasks() {
        for status in [
            "paused",
            "queued",
            "awaiting",
            "conflict",
            "failed",
            "completed",
            "cancelled",
            "skipped",
        ] {
            let mut speeds = HashMap::new();
            let start = Instant::now();
            let mut task = record("transfer", None, "running");
            task.total_bytes = Some(10_000_000);
            assert_eq!(
                task_views(vec![task.clone()], &mut speeds, start)[0].speed_bps,
                0
            );
            task.written_bytes = 1000;
            assert_eq!(
                task_views(
                    vec![task.clone()],
                    &mut speeds,
                    start + Duration::from_secs(1)
                )[0]
                .speed_bps,
                1000
            );

            task.status = status.into();
            let stopped = task_views(
                vec![task.clone()],
                &mut speeds,
                start + Duration::from_millis(1100),
            );
            assert_eq!(stopped[0].speed_bps, 0, "{status}");
            assert!(
                speeds.is_empty(),
                "{status} must release the previous estimate"
            );

            task.status = "running".into();
            task.written_bytes = 1_000_000;
            assert_eq!(
                task_views(
                    vec![task.clone()],
                    &mut speeds,
                    start + Duration::from_secs(2)
                )[0]
                .speed_bps,
                0
            );
            task.written_bytes += 1000;
            assert_eq!(
                task_views(vec![task], &mut speeds, start + Duration::from_secs(3))[0].speed_bps,
                1000
            );
            assert!(task_views(Vec::new(), &mut speeds, start + Duration::from_secs(4)).is_empty());
            assert!(speeds.is_empty());
        }
    }

}
