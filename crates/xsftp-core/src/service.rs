use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio_util::sync::CancellationToken;

use crate::cache::ByteCache;
use crate::clipboard::ClipboardStore;
use crate::db::Db;
use crate::engine::TransferEngine;
use crate::error::{Error, Result};
use crate::fs::local::LocalFs;
use crate::fs::{RemoteFs, SessionRegistry};
use crate::ops::TaskPayload;
use crate::relay::relay;
use crate::model::{
    moved_order, MoveDirection, DEFAULT_THEME_ID,
    ClipItem, ClipOp, Clipboard, DirEntry, FileStat, NewSession,
    NewTask, Prompt, Reply, Session, Settings, TabModel, TaskFailure, TaskView, Theme, ThemeTokens, WindowModel, AUTH_NONE,
    AUTH_PASSWORD, AUTH_PRIVATE_KEY, LOCAL_SESSION_ID, OP_COMPRESS, OP_DELETE, OP_EXTRACT, OP_OVERWRITE,
    PROTOCOL_FTP, PROTOCOL_LOCAL, PROTOCOL_SFTP, TAB_BROWSER,
};
use crate::paths;
use crate::secrets::{Secrets, StoredSecret};

pub struct Core {
    pub db: Db,
    pub secrets: Secrets,
    pub registry: SessionRegistry,
    pub engine: TransferEngine,
    pub clipboard: ClipboardStore,
    pub data_dir: PathBuf,
    browse_generation: AtomicU64,
    session_generation: AtomicU64,
    theme_generation: AtomicU64,
    layout_generation: AtomicU64,
}

impl Core {
    pub async fn start(data_dir: PathBuf) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&data_dir)?;
        std::fs::create_dir_all(data_dir.join("cache"))?;
        std::fs::create_dir_all(data_dir.join("open"))?;
        let db = Db::open(&data_dir.join("xsftp.db")).await?;
        let secrets = Secrets::open(&data_dir)?;
        let settings = db.load_settings().await?;
        db.requeue_interrupted(settings.auto_resume).await?;
        cleanup_temp(&data_dir.join("open"), settings.temp_cleanup_days);
        if db.list_windows().await?.is_empty() {
            let window = new_window_model(0, &db.session(LOCAL_SESSION_ID).await?.home_dir);
            db.insert_window(&window).await?;
        }
        let registry = SessionRegistry::new(db.clone(), secrets.clone());
        let engine = TransferEngine::start(
            db.clone(),
            registry.clone(),
            data_dir.clone(),
        );
        Ok(Arc::new(Self {
            db,
            secrets,
            registry,
            engine,
            clipboard: ClipboardStore::new(),
            data_dir,
            browse_generation: AtomicU64::new(1),
            session_generation: AtomicU64::new(1),
            theme_generation: AtomicU64::new(1),
            layout_generation: AtomicU64::new(1),
        }))
    }

    pub fn browse_generation(&self) -> u64 {
        self.browse_generation.load(Ordering::Relaxed)
    }

    pub fn session_generation(&self) -> u64 {
        self.session_generation.load(Ordering::Relaxed)
    }

    pub fn theme_generation(&self) -> u64 {
        self.theme_generation.load(Ordering::Relaxed)
    }

    pub fn layout_generation(&self) -> u64 {
        self.layout_generation.load(Ordering::Relaxed)
    }

    /// Opens a local PTY or an independent SSH shell for the session.
    pub async fn open_terminal(&self, session_id: &str, mut request: crate::terminal::TermRequest) -> Result<crate::terminal::TermChannel> {
        let session = self.db.session(session_id).await?;
        if session.is_local() {
            let path = request.work_dir.as_deref().unwrap_or(&session.home_dir);
            request.work_dir = Some(self.resolve_home(session_id, path).await?);
            return crate::terminal::open_local(request).await;
        }
        if session.protocol != PROTOCOL_SFTP {
            return Err(Error::message("终端仅支持本地和 SFTP（SSH）会话"));
        }
        // Resolve ~ in the new shell. A terminal must be able to reconnect even
        // when the separate, cached SFTP connection has stopped answering.
        self.registry.open_terminal(&session, request).await
    }

    pub async fn open_monitor(&self, session_id: &str) -> Result<crate::monitor::MonitorConnection> {
        let session = self.db.session(session_id).await?;
        if session.protocol != PROTOCOL_SFTP { return Err(Error::MonitorUnsupported); }
        tokio::time::timeout(std::time::Duration::from_secs(12), self.registry.open_monitor(&session))
            .await.map_err(|_| Error::message("服务器监控连接超时"))?
    }

    pub async fn resolve_home(&self, session_id: &str, home: &str) -> Result<String> {
        let session = self.db.session(session_id).await?;
        if session.is_local() {
            let login = paths::local_home();
            return Ok(match paths::home_spec(home) {
                paths::HomeSpec::Path(path) => path,
                paths::HomeSpec::Login => login.clone(),
                paths::HomeSpec::UnderLogin(rest) => paths::join(&session.protocol, &login, &rest),
            });
        }
        let resolved = match paths::home_spec(home) {
            paths::HomeSpec::Path(path) => path,
            paths::HomeSpec::Login => self.registry.canonical_home(&session).await?,
            paths::HomeSpec::UnderLogin(rest) => {
                let home = self.registry.canonical_home(&session).await?;
                paths::join(&session.protocol, &home, &rest)
            }
        };
        if paths::is_concrete_path(&resolved) {
            Ok(resolved)
        } else {
            Err(Error::message("无法解析 home 目录"))
        }
    }

    pub async fn list_dir(&self, session_id: &str, path: &str) -> Result<Vec<DirEntry>> {
        let session = self.db.session(session_id).await?;
        self.registry.read_browse(&session, |fs| async move { fs.list(path).await }).await
    }

    pub async fn set_permissions(
        &self,
        session_id: &str,
        path: &str,
        owner: u8,
        group: u8,
        other: u8,
        sticky_on: bool,
        executable_on: bool,
        recursive: bool,
    ) -> Result<()> {
        let session = self.db.session(session_id).await?;
        if session.protocol == crate::model::PROTOCOL_FTP {
            return Err(Error::message("FTP 不能修改 Unix 权限"));
        }
        let fs = self.registry.browse(&session).await?;
        apply_permissions(fs.as_ref(), path, owner, group, other, sticky_on, executable_on, recursive).await
    }

    /// Applies an exact octal mode, without the legacy checkbox UI's execute-bit rules.
    pub async fn chmod(&self, session_id: &str, path: &str, mode: u32) -> Result<()> {
        if mode > 0o7777 {
            return Err(Error::message("无效的 Unix 权限"));
        }
        let session = self.db.session(session_id).await?;
        if session.protocol == crate::model::PROTOCOL_FTP {
            return Err(Error::message("FTP 不能修改 Unix 权限"));
        }
        self.registry.browse(&session).await?.set_mode(path, mode).await?;
        self.touch_browse();
        Ok(())
    }

    pub async fn stat(&self, session_id: &str, path: &str) -> Result<FileStat> {
        let session = self.db.session(session_id).await?;
        self.registry.read_browse(&session, |fs| async move { fs.stat(path).await }).await
    }

    pub async fn mkdir(&self, session_id: &str, parent: &str, name: &str) -> Result<()> {
        let session = self.db.session(session_id).await?;
        let path = paths::join(&session.protocol, parent, name);
        self.registry.browse(&session).await?.mkdir(&path).await?;
        self.touch_browse();
        Ok(())
    }

    /// Creates an empty file; refuses names that are paths and never overwrites.
    pub async fn create_file(&self, session_id: &str, parent: &str, name: &str) -> Result<()> {
        let name = paths::checked_file_name(name)?;
        let session = self.db.session(session_id).await?;
        let path = paths::join(&session.protocol, parent, name);
        let fs = self.registry.browse(&session).await?;
        match fs.stat(&path).await {
            Ok(_) => return Err(Error::message(format!("{name} already exists"))),
            Err(Error::NotFound(_)) => {}
            Err(err) => return Err(err),
        }
        fs.reset_file(&path).await?;
        self.touch_browse();
        Ok(())
    }

    pub async fn rename(&self, session_id: &str, path: &str, name: &str) -> Result<()> {
        let name = paths::checked_file_name(name)?;
        let session = self.db.session(session_id).await?;
        let parent = paths::parent(&session.protocol, path).unwrap_or_else(|| parent_fallback(&session.protocol));
        let dest = paths::join(&session.protocol, &parent, name);
        if paths::same_path(&session.protocol, path, &dest) {
            return Ok(());
        }
        self.registry.browse(&session).await?.rename_noreplace(path, &dest).await?;
        self.touch_browse();
        Ok(())
    }

    /// Queues a compression as a task. The inputs are checked now so mistakes
    /// show immediately; the archiving itself runs in the background.
    /// Returns the path of the archive that will be written.
    pub async fn compress(
        &self,
        session_id: &str,
        directory: &str,
        dest_dir: &str,
        names: &[String],
        archive_name: &str,
        format: crate::archive::ArchiveFormat,
    ) -> Result<String> {
        let session = self.db.session(session_id).await?;
        if dest_dir.trim().is_empty() {
            return Err(Error::message("请填写保存目录"));
        }
        let archive_name = crate::archive::ensure_archive_name(archive_name, format)?;
        let archive_path = paths::join(&session.protocol, dest_dir, &archive_name);
        if dest_dir == directory && names.iter().any(|name| name == &archive_name) {
            return Err(Error::message("压缩包不能和被压缩的文件同名"));
        }
        match session.protocol.as_str() {
            PROTOCOL_LOCAL => {
                crate::archive::local_compress(directory, names, &archive_path, format)?;
            }
            PROTOCOL_SFTP => {
                crate::archive::compress_command(directory, names, &archive_path, format)?;
            }
            _ => return Err(Error::message("只有本地目录和 SFTP 可以在当前位置压缩")),
        }
        let payload = TaskPayload::Compress {
            names: names.to_vec(),
            format,
        }
        .encode()?;
        self.db
            .insert_task(&NewTask {
                parent_id: None,
                op: OP_COMPRESS.into(),
                source_session_id: session.id.clone(),
                source_name: session.name.clone(),
                source_path: directory.to_string(),
                dest_session_id: session.id.clone(),
                dest_name: session.name.clone(),
                dest_path: archive_path.clone(),
                is_dir: false,
                total_bytes: None,
                cache_path: None,
                payload: Some(payload),
            })
            .await?;
        self.engine.wake();
        Ok(archive_path)
    }

    /// Queues a server-side extraction as a task. Returns the target directory.
    pub async fn extract_sftp(&self, session_id: &str, archive_path: &str, dest_dir: &str, overwrite: bool) -> Result<String> {
        let session = self.db.session(session_id).await?;
        if session.protocol != PROTOCOL_SFTP {
            return Err(Error::message("只有 SFTP 会话可以在远程解压"));
        }
        let dest_dir = dest_dir.trim();
        if dest_dir.is_empty() {
            return Err(Error::message("请填写解压目录"));
        }
        let name = paths::file_name(&session.protocol, archive_path);
        if crate::archive::stem(&name).is_none() {
            return Err(Error::message("不支持的压缩格式"));
        }
        crate::archive::extract_command(archive_path, dest_dir, overwrite)?;
        self.db
            .insert_task(&NewTask {
                parent_id: None,
                op: OP_EXTRACT.into(),
                source_session_id: session.id.clone(),
                source_name: session.name.clone(),
                source_path: archive_path.to_string(),
                dest_session_id: session.id.clone(),
                dest_name: session.name.clone(),
                dest_path: dest_dir.to_string(),
                is_dir: false,
                total_bytes: None,
                cache_path: None,
                payload: Some(TaskPayload::Extract { overwrite }.encode()?),
            })
            .await?;
        self.engine.wake();
        Ok(dest_dir.to_string())
    }

    /// Queues one delete task per `(path, is_dir)`; nothing is removed on the
    /// caller's thread. Returns how many tasks were queued.
    pub async fn delete_paths(&self, session_id: &str, items: &[(String, bool)]) -> Result<usize> {
        let session = self.db.session(session_id).await?;
        for (path, _) in items {
            paths::check_delete_path(&session.protocol, path).await?;
        }
        for (path, is_dir) in items {
            self.db
                .insert_task(&NewTask {
                    parent_id: None,
                    op: OP_DELETE.into(),
                    source_session_id: session.id.clone(),
                    source_name: session.name.clone(),
                    source_path: path.clone(),
                    dest_session_id: session.id.clone(),
                    dest_name: session.name.clone(),
                    dest_path: path.clone(),
                    is_dir: *is_dir,
                    total_bytes: None,
                    cache_path: None,
                    payload: None,
                })
                .await?;
        }
        self.engine.wake();
        Ok(items.len())
    }

    pub fn set_clipboard(&self, op: ClipOp, items: Vec<ClipItem>) {
        self.clipboard.set(op, items);
    }

    pub fn clipboard(&self) -> Clipboard {
        self.clipboard.get()
    }

    pub async fn paste(&self, dest_session_id: &str, dest_dir: &str) -> Result<()> {
        let clip = self.clipboard.get();
        self.transfer(clip.op, &clip.items, dest_session_id, dest_dir).await?;
        if clip.op == ClipOp::Cut {
            self.clipboard.clear();
        }
        Ok(())
    }

    /// Queues a copy or move of `items` into `dest_dir` as tasks. Same-endpoint
    /// moves try a rename; SFTP copies use the adaptive streaming path.
    /// Existing destinations are asked about when the task runs (see `answer`).
    pub async fn transfer(&self, op: ClipOp, items: &[ClipItem], dest_session_id: &str, dest_dir: &str) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let dest_session = self.db.session(dest_session_id).await?;
        let mut planned = Vec::with_capacity(items.len());
        for item in items {
            let source_session = self.db.session(&item.session_id).await?;
            let same = source_session.same_endpoint(&dest_session);
            if same && item.is_dir && paths::is_within(&source_session.protocol, &item.path, dest_dir) {
                return Err(Error::message(format!("不能把目录 {} 放进它自己里面", item.name)));
            }
            let mut name = item.name.clone();
            let already_there = same && paths::parent(&source_session.protocol, &item.path)
                .is_some_and(|parent| paths::same_path(&source_session.protocol, &parent, dest_dir));
            if already_there {
                match op {
                    // Moving a file into the folder it is already in changes nothing.
                    ClipOp::Cut => continue,
                    ClipOp::Copy => name = paths::duplicate_name(&name),
                }
            }
            planned.push(NewTask {
                parent_id: None,
                op: op.as_str().into(),
                source_session_id: source_session.id.clone(),
                source_name: source_session.name.clone(),
                source_path: item.path.clone(),
                dest_session_id: dest_session.id.clone(),
                dest_name: dest_session.name.clone(),
                dest_path: paths::join(&dest_session.protocol, dest_dir, &name),
                is_dir: item.is_dir,
                total_bytes: item.size,
                cache_path: None,
                payload: None,
            });
        }
        // The scheduler also polls the database, so establish the batch before
        // any of its tasks become visible to workers.
        let ids: Vec<_> = planned.iter().map(|_| uuid::Uuid::new_v4().to_string()).collect();
        self.engine.register_batch(&ids);
        for (id, task) in ids.iter().zip(&planned) {
            self.db.insert_task_with_id(id, task).await?;
        }
        self.engine.wake();
        self.touch_browse();
        Ok(())
    }

    /// Copies files supplied by the desktop clipboard or native file drop.
    /// External cut flags never remove the user's local originals.
    pub async fn import_local_paths(&self, paths: &[PathBuf], dest_session_id: &str, dest_dir: &str) -> Result<usize> {
        if dest_dir.is_empty() {
            return Err(Error::message("请先选择目标文件夹"));
        }
        let items = crate::local_transfer::items(paths).await?;
        self.transfer(ClipOp::Copy, &items, dest_session_id, dest_dir).await?;
        Ok(items.len())
    }

    pub async fn sessions(&self) -> Result<Vec<Session>> {
        self.db.list_sessions().await
    }

    pub async fn save_session(&self, id: Option<String>, new: NewSession) -> Result<String> {
        validate_session(&new)?;
        let id = id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let existing = self.db.session(&id).await.ok();
        let secret = match new.secret.as_deref() {
            Some(secret) => Some(self.secrets.store(&id, secret)?),
            None => None,
        };
        let secret_pair = secret.map(|stored| (stored.keyring_id, stored.secret_blob));
        if existing.is_some() {
            if let Some(previous) = existing.as_ref() {
                let replaced = secret_pair
                    .as_ref()
                    .is_some_and(|(keyring_id, _)| previous.keyring_id.as_deref() != keyring_id.as_deref());
                if replaced {
                    let _ = self.secrets.delete(&StoredSecret {
                        keyring_id: previous.keyring_id.clone(),
                        secret_blob: previous.secret_blob.clone(),
                    });
                }
            }
            self.db.update_session(&id, &new, secret_pair).await?;
            self.registry.invalidate(&id);
        } else {
            self.db.insert_session(&id, &new, secret_pair).await?;
        }
        self.touch_sessions();
        Ok(id)
    }

    /// Moves a session one step up or down the list. The local session stays
    /// first, so it cannot move and nothing moves above it; those requests,
    /// like a move past either end, change nothing.
    pub async fn move_session(&self, id: &str, direction: MoveDirection) -> Result<()> {
        let ids: Vec<String> = self.db.list_sessions().await?.into_iter().map(|session| session.id).collect();
        if let Some(order) = moved_order(&ids, id, direction) {
            self.db.reorder_sessions(&order).await?;
            self.touch_sessions();
        }
        Ok(())
    }

    /// Sets where the local session opens: `~` (the user's home), `~/sub`
    /// or an absolute path that exists. Returns the stored value.
    pub async fn set_local_home(&self, home: &str) -> Result<String> {
        let home = paths::normalize_home(home);
        let resolved = self.resolve_home(LOCAL_SESSION_ID, &home).await?;
        if !std::path::Path::new(&resolved).is_absolute() {
            return Err(Error::message("Home 目录要写成 ~、~/子目录 或绝对路径"));
        }
        if !tokio::fs::metadata(&resolved).await.map(|meta| meta.is_dir()).unwrap_or(false) {
            return Err(Error::message(format!("目录不存在：{resolved}")));
        }
        self.db.update_session_home(LOCAL_SESSION_ID, &home).await?;
        self.touch_sessions();
        Ok(home)
    }

    pub async fn delete_session(&self, id: &str) -> Result<()> {
        if id == LOCAL_SESSION_ID {
            return Err(Error::message("the local session cannot be deleted"));
        }
        if let Ok(session) = self.db.session(id).await {
            let _ = self.secrets.delete(&StoredSecret {
                keyring_id: session.keyring_id,
                secret_blob: session.secret_blob,
            });
        }
        self.registry.invalidate(id);
        self.db.delete_session(id).await?;
        self.touch_sessions();
        Ok(())
    }

    pub async fn trust_host(&self, info: &crate::model::HostKeyInfo) -> Result<()> {
        self.db.save_known_host(info).await
    }

    pub async fn themes(&self) -> Result<Vec<Theme>> {
        self.db.list_themes().await
    }

    pub async fn active_theme(&self) -> Result<Theme> {
        let settings = self.settings().await?;
        match self.db.theme(&settings.theme_id).await {
            Ok(theme) => Ok(theme),
            Err(_) => self.db.theme(DEFAULT_THEME_ID).await,
        }
    }

    pub async fn set_theme_id(&self, id: &str) -> Result<()> {
        self.db.set_setting("theme_id", id).await?;
        self.touch_theme();
        Ok(())
    }

    pub async fn save_theme(&self, theme: Theme) -> Result<()> {
        if self.db.theme(&theme.id).await.is_ok() {
            self.db.update_theme(&theme).await?;
        } else {
            self.db.insert_theme(&theme).await?;
        }
        self.touch_theme();
        Ok(())
    }

    pub async fn settings(&self) -> Result<Settings> {
        self.db.load_settings().await
    }

    pub async fn update_settings(&self, settings: &Settings) -> Result<()> {
        self.db.set_setting("language", &settings.language).await?;
        self.db.set_setting("theme_id", &settings.theme_id).await?;
        self.db
            .set_setting("concurrent_transfers", &settings.concurrent_transfers.to_string())
            .await?;
        self.db
            .set_setting("confirm_delete", if settings.confirm_delete { "1" } else { "0" })
            .await?;
        self.db
            .set_setting("auto_resume", if settings.auto_resume { "1" } else { "0" })
            .await?;
        self.db
            .set_setting("temp_cleanup_days", &settings.temp_cleanup_days.to_string())
            .await?;
        self.touch_theme();
        Ok(())
    }

    pub async fn windows(&self) -> Result<Vec<WindowModel>> {
        self.db.list_windows().await
    }

    pub async fn create_window(&self) -> Result<WindowModel> {
        let existing = self.db.list_windows().await?;
        let local = self.db.session(LOCAL_SESSION_ID).await?;
        let window = new_window_model(existing.len() as i32, &local.home_dir);
        self.db.insert_window(&window).await?;
        self.touch_layout();
        Ok(window)
    }

    pub async fn save_tabs(&self, window_id: &str, tabs: &[TabModel]) -> Result<()> {
        self.db.replace_tabs(window_id, tabs).await?;
        self.touch_layout();
        Ok(())
    }

    pub async fn delete_window(&self, id: &str) -> Result<()> {
        self.db.delete_window(id).await?;
        self.touch_layout();
        Ok(())
    }

    pub fn tasks(&self) -> Vec<TaskView> {
        self.engine.snapshot()
    }

    /// The question a task is waiting to have answered, if any.
    pub fn prompt(&self) -> Option<Prompt> {
        self.engine.prompt()
    }

    /// Answers a task's question; `apply_to_all` also answers the rest of its batch.
    pub fn answer(&self, task_id: &str, reply: Reply, apply_to_all: bool) {
        self.engine.answer(task_id, reply, apply_to_all);
    }

    /// Starting point for `task_failures_since` in a newly opened window.
    pub fn task_failure_cursor(&self) -> u64 {
        self.engine.failure_cursor()
    }

    pub fn task_failures_since(&self, cursor: u64) -> (u64, Vec<TaskFailure>) {
        self.engine.failures_since(cursor)
    }

    pub fn pause_task(&self, task_id: &str) {
        self.engine.pause(task_id);
    }

    pub async fn cancel_task(&self, task_id: &str) -> Result<()> {
        self.engine.cancel(task_id).await
    }

    pub async fn retry_task(&self, task_id: &str) -> Result<()> {
        self.engine.retry(task_id).await
    }

    pub async fn clear_finished_tasks(&self) -> Result<usize> {
        self.engine.clear_finished().await
    }

    pub async fn delete_task(&self, task_id: &str) -> Result<()> {
        self.engine.delete(task_id).await
    }

    pub async fn download_open(
        &self,
        session_id: &str,
        remote_path: &str,
        dest: &Path,
        progress: &AtomicU64,
        total_out: &AtomicU64,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let session = self.db.session(session_id).await?;
        let fs = self.registry.transfer(&session).await?;
        let stat = fs.stat(remote_path).await?;
        let total = stat.size.unwrap_or(0);
        total_out.store(total, Ordering::Relaxed);
        if fs.supports_streaming() {
            let local = LocalFs::new();
            let dest_path = dest.to_string_lossy().to_string();
            local.reset_file(&dest_path).await?;
            let durable = AtomicU64::new(0);
            let outcome = async {
                let mut source = crate::ops::cancellable(cancel, fs.open_source(remote_path, 0)).await?;
                let sink = local.open_sink(&dest_path, 0).await?;
                relay(source.as_mut(), sink, 0, progress, &durable, cancel).await
            }
            .await;
            return match outcome {
                Ok(_) => Ok(()),
                Err(err) => {
                    let _ = tokio::fs::remove_file(dest).await;
                    Err(err)
                }
            };
        }
        let cache = ByteCache::open(dest, 0, if total == 0 { None } else { Some(total) }).await?;
        let download = fs.pull_into(remote_path, 0, total, Arc::clone(&cache), cancel.clone());
        tokio::pin!(download);
        let pulled = loop {
            tokio::select! {
                result = &mut download => break result,
                _ = cancel.cancelled() => break Err(Error::Cancelled),
                _ = tokio::time::sleep(Duration::from_millis(80)) => {
                    progress.store(cache.cached(), Ordering::Relaxed);
                }
            }
        };
        match pulled {
            Ok(bytes) => {
                progress.store(bytes, Ordering::Relaxed);
                Ok(())
            }
            Err(err) => {
                let _ = tokio::fs::remove_file(dest).await;
                Err(err)
            }
        }
    }

    pub async fn read_text(
        &self,
        session_id: &str,
        path: &str,
        progress: &AtomicU64,
        total_out: &AtomicU64,
        cancel: &CancellationToken,
    ) -> Result<String> {
        let session = self.db.session(session_id).await?;
        if session.is_local() {
            let meta = tokio::fs::metadata(path).await?;
            if meta.is_dir() {
                return Err(Error::message("不能用文本编辑器打开目录"));
            }
            let total = crate::text::check_editable_size(Some(meta.len()))?;
            total_out.store(total, Ordering::Relaxed);
            let bytes = tokio::fs::read(path).await?;
            progress.store(bytes.len() as u64, Ordering::Relaxed);
            return crate::text::decode_editable_text(&bytes);
        }
        let fs = self.registry.transfer(&session).await?;
        let stat = fs.stat(path).await?;
        if stat.is_dir {
            return Err(Error::message("不能用文本编辑器打开目录"));
        }
        crate::text::check_editable_size(stat.size)?;
        let temp = self
            .data_dir
            .join("open")
            .join(format!("edit-{}.tmp", uuid::Uuid::new_v4()));
        if let Some(parent) = temp.parent() {
            let _ = tokio::fs::create_dir_all(parent).await;
        }
        self.download_open(session_id, path, &temp, progress, total_out, cancel)
            .await?;
        let bytes = tokio::fs::read(&temp).await;
        let _ = tokio::fs::remove_file(&temp).await;
        crate::text::decode_editable_text(&bytes?)
    }

    pub async fn save_text(&self, session_id: &str, path: &str, content: &str) -> Result<Option<String>> {
        crate::text::check_editable_size(Some(content.len() as u64))?;
        let session = self.db.session(session_id).await?;
        if session.is_local() {
            tokio::fs::write(path, content.as_bytes()).await?;
            self.touch_browse();
            return Ok(None);
        }
        let local = self.db.session(LOCAL_SESSION_ID).await?;
        let staging_dir = self.data_dir.join("open").join("save");
        tokio::fs::create_dir_all(&staging_dir).await?;
        let staging = staging_dir.join(format!("{}.tmp", uuid::Uuid::new_v4()));
        tokio::fs::write(&staging, content.as_bytes()).await?;
        let task_id = self
            .db
            .insert_task(&NewTask {
                parent_id: None,
                op: OP_OVERWRITE.into(),
                source_session_id: local.id,
                source_name: local.name,
                source_path: staging.to_string_lossy().into_owned(),
                dest_session_id: session.id,
                dest_name: session.name,
                dest_path: path.to_string(),
                is_dir: false,
                total_bytes: Some(content.len() as u64),
                cache_path: None,
                payload: None,
            })
            .await?;
        self.engine.wake();
        Ok(Some(task_id))
    }

    fn touch_browse(&self) {
        self.browse_generation.fetch_add(1, Ordering::Relaxed);
    }

    fn touch_sessions(&self) {
        self.session_generation.fetch_add(1, Ordering::Relaxed);
    }

    fn touch_theme(&self) {
        self.theme_generation.fetch_add(1, Ordering::Relaxed);
    }

    fn touch_layout(&self) {
        self.layout_generation.fetch_add(1, Ordering::Relaxed);
    }
}

fn validate_session(session: &NewSession) -> Result<()> {
    if session.name.trim().is_empty() {
        return Err(Error::message("session name is required"));
    }
    if session.protocol == PROTOCOL_LOCAL {
        return Ok(());
    }
    if session.protocol != PROTOCOL_FTP && session.protocol != PROTOCOL_SFTP {
        return Err(Error::message("protocol must be ftp or sftp"));
    }
    if session.host.as_deref().unwrap_or("").trim().is_empty() {
        return Err(Error::message("host is required"));
    }
    if session.username.as_deref().unwrap_or("").trim().is_empty() {
        return Err(Error::message("username is required"));
    }
    if session.protocol == PROTOCOL_SFTP && session.auth_kind == AUTH_PRIVATE_KEY {
        if session.key_path.as_deref().unwrap_or("").trim().is_empty() {
            return Err(Error::message("a private key file is required"));
        }
    } else if session.auth_kind != AUTH_PASSWORD && session.auth_kind != AUTH_PRIVATE_KEY {
        return Err(Error::message("choose password or private key authentication"));
    }
    let _ = AUTH_NONE;
    Ok(())
}

fn apply_permissions<'a>(
    fs: &'a dyn crate::fs::RemoteFs,
    path: &'a str,
    owner: u8,
    group: u8,
    other: u8,
    sticky_on: bool,
    executable_on: bool,
    recursive: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let stat = fs.stat(path).await?;
        let old = stat.mode.ok_or_else(|| Error::message("无法读取 Unix 权限"))?;
        let mode = crate::perms::compose_mode(old, stat.is_dir, owner, group, other, sticky_on, executable_on);
        fs.set_mode(path, mode).await?;
        if recursive && stat.is_dir {
            for entry in fs.list(path).await? {
                apply_permissions(fs, &entry.path, owner, group, other, sticky_on, executable_on, true).await?;
            }
        }
        Ok(())
    })
}

fn parent_fallback(protocol: &str) -> String {
    if protocol == PROTOCOL_LOCAL {
        paths::local_home()
    } else {
        "/".into()
    }
}

fn new_window_model(sort_index: i32, home: &str) -> WindowModel {
    let window_id = uuid::Uuid::new_v4().to_string();
    WindowModel {
        id: window_id.clone(),
        pos_x: None,
        pos_y: None,
        width: Some(1280),
        height: Some(800),
        sort_index,
        tabs: vec![TabModel {
            id: uuid::Uuid::new_v4().to_string(),
            window_id,
            kind: TAB_BROWSER.into(),
            session_id: Some(LOCAL_SESSION_ID.into()),
            path: Some(home.to_string()),
            sort_index: 0,
            active: true,
            pane: crate::model::PANE_LEFT.into(),
        }],
    }
}

fn cleanup_temp(dir: &Path, days: u32) {
    cleanup_temp_at(dir, days, SystemTime::now());
}

fn cleanup_temp_at(dir: &Path, days: u32, now: SystemTime) {
    if days == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let max_age = Duration::from_secs(u64::from(days) * 24 * 60 * 60);
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now
            .duration_since(modified)
            .map(|age| age > max_age)
            .unwrap_or(false)
        {
            if meta.is_dir() {
                let _ = std::fs::remove_dir_all(entry.path());
            } else {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

impl ThemeTokens {
    pub fn custom_from(name: &str) -> Theme {
        Theme {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            builtin: false,
            tokens: ThemeTokens::dark(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_temp_skips_deletion_when_days_is_zero_and_removes_expired_when_positive() {
        let dir = std::env::temp_dir().join(format!(
            "xsftp-cleanup-test-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let file = dir.join("cached.txt");
        std::fs::write(&file, b"hello").expect("write temp file");

        let future = SystemTime::now() + Duration::from_secs(10 * 24 * 60 * 60);
        cleanup_temp_at(&dir, 0, future);
        assert!(file.exists(), "days = 0 must disable automatic cleanup");

        cleanup_temp_at(&dir, 7, future);
        assert!(!file.exists(), "days = 7 must remove files older than 7 days");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
