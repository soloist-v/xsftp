//! Operations that are not byte transfers but still take time (delete,
//! compress, extract). They run as tasks, so each is cancellable and reports
//! its failure through the task instead of blocking the caller.

use std::future::Future;
use std::io::Read;
use std::process::Stdio;
use std::time::Duration;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio_util::sync::CancellationToken;

use crate::archive::{self, ArchiveFormat, LocalCompress};
use crate::error::{Error, Result};
use crate::fs::{remove_tree_cancellable, SessionRegistry};
use crate::model::{Session, PROTOCOL_LOCAL, PROTOCOL_SFTP};

/// Input a task needs beyond its source and destination paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskPayload {
    Compress {
        names: Vec<String>,
        #[serde(with = "format_id")]
        format: ArchiveFormat,
    },
    Extract {
        overwrite: bool,
    },
}

mod format_id {
    use super::*;

    pub fn serialize<S: Serializer>(format: &ArchiveFormat, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(format.id())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<ArchiveFormat, D::Error> {
        let raw = String::deserialize(deserializer)?;
        ArchiveFormat::parse(&raw).ok_or_else(|| D::Error::custom(format!("unknown archive format {raw}")))
    }
}

impl TaskPayload {
    pub fn encode(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|err| Error::message(err.to_string()))
    }

    pub fn decode(raw: Option<&str>) -> Result<Self> {
        let raw = raw.ok_or_else(|| Error::message("任务缺少参数"))?;
        serde_json::from_str(raw).map_err(|err| Error::message(format!("任务参数无效: {err}")))
    }
}

/// Runs `work` until it finishes or `cancel` fires, whichever comes first.
pub async fn cancellable<T>(cancel: &CancellationToken, work: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Cancelled),
        result = work => result,
    }
}

/// Deletes a file or a whole directory tree. A path that is already gone
/// counts as deleted, so retrying an interrupted delete just finishes it.
pub async fn delete_path(
    registry: &SessionRegistry,
    session: &Session,
    path: &str,
    is_dir: bool,
    cancel: &CancellationToken,
) -> Result<()> {
    crate::paths::check_delete_path(&session.protocol, path).await?;
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let fs = registry.transfer(session).await?;
    if is_dir && session.protocol == PROTOCOL_SFTP {
        if let Ok(command) = archive::remote_remove_dir_command(path) {
            // One server-side `rm -rf` instead of a round trip per entry. The
            // outcome is not trusted: SFTP-only accounts may refuse or ignore
            // it, so the directory must really be gone, otherwise the
            // client-side walk below finishes the job and reports the error.
            if let Err(Error::Cancelled) = cancellable(cancel, registry.exec_sftp(session, &command)).await {
                return Err(Error::Cancelled);
            }
            if matches!(fs.stat(path).await, Err(Error::NotFound(_))) {
                return Ok(());
            }
        }
    }
    match remove_tree_cancellable(fs.as_ref(), path, is_dir, cancel).await {
        Err(err) if err.is_not_found() => Ok(()),
        other => other,
    }
}

pub async fn compress(
    registry: &SessionRegistry,
    session: &Session,
    directory: &str,
    names: &[String],
    archive_path: &str,
    format: ArchiveFormat,
    cancel: &CancellationToken,
) -> Result<()> {
    let outcome = match session.protocol.as_str() {
        PROTOCOL_LOCAL => {
            let spec = archive::local_compress(directory, names, archive_path, format)?;
            run_local(spec, cancel).await
        }
        PROTOCOL_SFTP => {
            let command = archive::compress_command(directory, names, archive_path, format)?;
            cancellable(cancel, registry.exec_sftp(session, &command)).await
        }
        _ => Err(Error::message("只有本地目录和 SFTP 可以在当前位置压缩")),
    };
    if outcome.is_err() {
        // The archive path was free when the task started, so whatever is
        // there now is the unfinished output of this task.
        if let Ok(fs) = registry.transfer(session).await {
            let _ = fs.remove_file(archive_path).await;
        }
    }
    outcome
}

pub async fn extract(
    registry: &SessionRegistry,
    session: &Session,
    archive_path: &str,
    dest_dir: &str,
    overwrite: bool,
    cancel: &CancellationToken,
) -> Result<()> {
    if session.protocol != PROTOCOL_SFTP {
        return Err(Error::message("只有 SFTP 会话可以在远程解压"));
    }
    let command = archive::extract_command(archive_path, dest_dir, overwrite)?;
    cancellable(cancel, registry.exec_sftp(session, &command)).await
}

enum Ran {
    Finished { ok: bool, stderr: String },
    Cancelled,
}

async fn run_local(spec: LocalCompress, cancel: &CancellationToken) -> Result<()> {
    let program = spec.program;
    let cancel = cancel.clone();
    let ran = tokio::task::spawn_blocking(move || run_blocking(spec, &cancel))
        .await
        .map_err(|err| Error::message(err.to_string()))?;
    match ran {
        Ok(Ran::Finished { ok: true, .. }) => Ok(()),
        Ok(Ran::Finished { ok: false, stderr }) => {
            let detail = stderr.trim();
            Err(Error::message(if detail.is_empty() {
                format!("压缩失败，请确认本机有 {program} 命令")
            } else {
                format!("压缩失败: {detail}")
            }))
        }
        Ok(Ran::Cancelled) => Err(Error::Cancelled),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(Error::message(format!("压缩失败，请确认本机有 {program} 命令")))
        }
        Err(err) => Err(Error::from(err)),
    }
}

/// Runs the archiver and kills it as soon as the task is cancelled.
fn run_blocking(spec: LocalCompress, cancel: &CancellationToken) -> std::io::Result<Ran> {
    let mut command = std::process::Command::new(spec.program);
    command.args(spec.args);
    if let Some(dir) = spec.current_dir {
        command.current_dir(dir);
    }
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut pipe = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(pipe) = pipe.as_mut() {
            let _ = pipe.read_to_string(&mut text);
        }
        text
    });
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Ok(Ran::Cancelled);
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    let stderr = reader.join().unwrap_or_default();
    Ok(Ran::Finished {
        ok: status.success(),
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_roundtrips_and_rejects_garbage() {
        let compress = TaskPayload::Compress {
            names: vec!["a b".into(), "c".into()],
            format: ArchiveFormat::TarGz,
        };
        let raw = compress.encode().expect("encode");
        assert!(raw.contains("\"tar.gz\""));
        assert_eq!(TaskPayload::decode(Some(&raw)).expect("decode"), compress);
        let extract = TaskPayload::Extract { overwrite: false };
        assert_eq!(
            TaskPayload::decode(Some(&extract.encode().expect("encode"))).expect("decode"),
            extract
        );
        assert!(TaskPayload::decode(None).is_err());
        assert!(TaskPayload::decode(Some("{\"kind\":\"compress\",\"names\":[],\"format\":\"rar\"}")).is_err());
        assert!(TaskPayload::decode(Some("nonsense")).is_err());
    }

    #[tokio::test]
    async fn cancellation_wins_over_pending_work() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result: Result<()> = cancellable(&cancel, std::future::pending()).await;
        assert!(matches!(result, Err(Error::Cancelled)));
        let live = CancellationToken::new();
        assert_eq!(cancellable(&live, async { Ok(7) }).await.expect("value"), 7);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cancelled_archiver_is_killed() {
        let cancel = CancellationToken::new();
        let spec = LocalCompress {
            program: "sleep",
            args: vec!["30".into()],
            current_dir: None,
        };
        let stopper = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(150)).await;
            stopper.cancel();
        });
        let started = std::time::Instant::now();
        let result = run_local(spec, &cancel).await;
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn archiver_failures_carry_the_reason() {
        let cancel = CancellationToken::new();
        let spec = LocalCompress {
            program: "sh",
            args: vec!["-c".into(), "echo disk full >&2; exit 3".into()],
            current_dir: None,
        };
        let err = run_local(spec, &cancel).await.expect_err("fails");
        assert!(err.to_string().contains("disk full"), "{err}");
    }
}
