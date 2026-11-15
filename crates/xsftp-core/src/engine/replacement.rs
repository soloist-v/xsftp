//! Persistent staging for an explicitly authorized SFTP overwrite. The original
//! inode stays intact until all bytes have arrived, including across pause/retry.

use serde::{Deserialize, Serialize};

use super::*;

#[derive(Serialize, Deserialize)]
pub(super) struct Replacement {
    target_path: String,
    pub(super) staging_path: String,
    mode: Option<u32>,
}

impl Replacement {
    pub(super) fn load(task: &TaskRecord) -> Result<Option<Self>> {
        task.payload
            .as_deref()
            .map(|payload| {
                serde_json::from_str(payload)
                    .map_err(|err| Error::message(format!("覆盖任务参数无效: {err}")))
            })
            .transpose()
    }

    pub(super) async fn begin(
        db: &Db,
        task: &mut TaskRecord,
        fs: &dyn RemoteFs,
    ) -> Result<Option<Self>> {
        let Some(replacement) = Self::create(fs, &task.dest_path).await? else {
            return Ok(None);
        };
        let payload =
            serde_json::to_string(&replacement).map_err(|err| Error::message(err.to_string()))?;
        if let Err(err) = db.set_task_payload(&task.id, &payload).await {
            let _ = fs.remove_file(&replacement.staging_path).await;
            return Err(err);
        }
        task.payload = Some(payload);
        Ok(Some(replacement))
    }

    pub(super) async fn create(fs: &dyn RemoteFs, dest_path: &str) -> Result<Option<Self>> {
        if !fs.supports_atomic_replace() {
            return Ok(None);
        }
        // Follow an existing symlink, preserving the link itself. Resolve first
        // so the staging file and the target are on the same filesystem.
        let target_path = fs.canonicalize(dest_path).await?;
        let mode = fs.stat(&target_path).await?.mode;
        let parent = paths::parent(PROTOCOL_SFTP, &target_path)
            .ok_or_else(|| Error::message("无法确定覆盖文件的父目录"))?;
        let staging_path = paths::join(
            PROTOCOL_SFTP,
            &parent,
            &format!(".xsftp-{}.part", uuid::Uuid::new_v4()),
        );
        fs.create_new_file(&staging_path)
            .await
            .map_err(|err| match err {
                Error::Io(ref io) if io.kind() == std::io::ErrorKind::PermissionDenied => err,
                _ => Error::message(format!("创建覆盖临时文件 {staging_path} 失败: {err}")),
            })?;
        let replacement = Self {
            target_path,
            staging_path,
            mode,
        };
        Ok(Some(replacement))
    }

    pub(super) async fn prepare(
        &self,
        db: &Db,
        task: &mut TaskRecord,
        fs: &dyn RemoteFs,
    ) -> Result<()> {
        match fs.stat(&self.staging_path).await {
            Ok(stat) if !stat.is_dir => Ok(()),
            Ok(_) => Err(Error::message("覆盖临时文件已被替换为目录")),
            Err(err) if err.is_not_found() => {
                // A previous commit may have succeeded before the connection
                // died, or a cancelled task may be retried. Recopy safely.
                fs.create_new_file(&self.staging_path).await?;
                task.cached_bytes = 0;
                task.written_bytes = 0;
                db.set_task_progress(&task.id, 0, 0, task.total_bytes).await
            }
            Err(err) => Err(err),
        }
    }

    pub(super) async fn commit(
        &self,
        fs: &dyn RemoteFs,
        size: u64,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let stat = fs.stat(&self.staging_path).await?;
        if stat.size != Some(size) {
            return Err(Error::message("覆盖临时文件大小不匹配，原文件已保留"));
        }
        if let Some(mode) = self.mode {
            // Preserve read/write/execute permissions; never copy setuid/setgid.
            fs.set_mode(&self.staging_path, mode & 0o777).await?;
        }
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        fs.replace_file(&self.staging_path, &self.target_path)
            .await
            .map_err(|err| {
                Error::message(format!(
                    "替换 {} 失败，临时文件保留于 {}: {err}",
                    self.target_path, self.staging_path
                ))
            })
    }
}

impl Inner {
    pub(super) async fn cleanup_replacement(&self, task: &TaskRecord) {
        if !matches!(task.op.as_str(), OP_COPY | OP_MOVE | OP_OVERWRITE) {
            return;
        }
        let Ok(Some(replacement)) = Replacement::load(task) else {
            return;
        };
        let cleanup = async {
            let session = self.db.session(&task.dest_session_id).await?;
            let fs = self.registry.transfer(&session).await?;
            match fs.remove_file(&replacement.staging_path).await {
                Ok(()) => Ok(()),
                Err(err) if err.is_not_found() => Ok(()),
                Err(err) => Err(err),
            }
        };
        // Cancellation remains responsive when the network itself is down.
        match tokio::time::timeout(Duration::from_secs(5), cleanup).await {
            Ok(Ok(())) => {}
            outcome => tracing::debug!(
                "cleanup staging file {}: {:?}",
                replacement.staging_path,
                outcome
            ),
        }
    }
}
