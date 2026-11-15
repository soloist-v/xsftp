use std::sync::Arc;

use async_trait::async_trait;
use futures::future::BoxFuture;
use tokio_util::sync::CancellationToken;

use crate::cache::ByteCache;
use crate::error::{Error, Result};
use crate::model::{DirEntry, FileStat};
use stream::{ByteSink, ByteSource};
use crate::pipeline::{pull_ordered, push_ordered};

pub mod ftp;
pub mod local;
pub mod registry;
pub mod sftp;
pub mod stream;

#[async_trait]
pub trait RemoteFs: Send + Sync {
    async fn list(&self, path: &str) -> Result<Vec<DirEntry>>;
    async fn stat(&self, path: &str) -> Result<FileStat>;
    async fn is_symlink(&self, path: &str) -> Result<bool> {
        let _ = path;
        Ok(false)
    }
    async fn set_mode(&self, path: &str, mode: u32) -> Result<()> {
        let _ = (path, mode);
        Err(Error::message("cannot change permissions"))
    }
    async fn mkdir(&self, path: &str) -> Result<()>;
    async fn rename(&self, from: &str, to: &str) -> Result<()>;
    /// Interactive rename never authorizes replacing an existing entry.
    async fn rename_noreplace(&self, from: &str, to: &str) -> Result<()> {
        match self.stat(to).await {
            Ok(_) => return Err(Error::message("目标名称已存在，请使用其他名称")),
            Err(err) if err.is_not_found() => {}
            Err(err) => return Err(err),
        }
        self.rename(from, to).await
    }
    async fn canonicalize(&self, path: &str) -> Result<String> {
        Ok(crate::paths::normalize_remote(path))
    }
    async fn canonical_home(&self) -> Result<String> {
        self.canonicalize(".").await
    }
    async fn same_file(&self, from: &str, to: &str) -> Result<bool> {
        let from = self.canonicalize(from).await?;
        match self.canonicalize(to).await {
            Ok(to) => Ok(from == to),
            Err(err) if err.is_not_found() => Ok(false),
            Err(err) => Err(err),
        }
    }
    async fn remove_file(&self, path: &str) -> Result<()>;
    async fn remove_dir(&self, path: &str) -> Result<()>;
    async fn read_at(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>>;
    async fn write_at(&self, path: &str, offset: u64, data: &[u8]) -> Result<()>;
    async fn reset_file(&self, path: &str) -> Result<()>;
    fn supports_atomic_replace(&self) -> bool {
        false
    }
    async fn create_new_file(&self, path: &str) -> Result<()> {
        let _ = path;
        Err(Error::message("exclusive file creation is not supported"))
    }
    async fn replace_file(&self, from: &str, to: &str) -> Result<()> {
        let _ = (from, to);
        Err(Error::message("atomic file replacement is not supported"))
    }
    fn parallel_window(&self) -> usize {
        1
    }

    async fn pull_into(
        &self,
        path: &str,
        start: u64,
        total: u64,
        cache: Arc<ByteCache>,
        cancel: CancellationToken,
    ) -> Result<u64> {
        let window = self.parallel_window();
        let path_owned = path.to_string();
        let fs = self.shared();
        let read_at = Arc::new(move |off: u64, len: usize| {
            let fs = Arc::clone(&fs);
            let path_owned = path_owned.clone();
            Box::pin(async move { fs.read_at(&path_owned, off, len).await })
                as BoxFuture<'static, Result<Vec<u8>>>
        });
        pull_ordered(start, total, window, &cache, &cancel, read_at).await
    }

    async fn push_from(
        &self,
        path: &str,
        start: u64,
        cache: Arc<ByteCache>,
        cancel: CancellationToken,
    ) -> Result<u64> {
        let window = self.parallel_window();
        let path_owned = path.to_string();
        let fs = self.shared();
        let write_at = Arc::new(move |off: u64, data: Vec<u8>| {
            let fs = Arc::clone(&fs);
            let path_owned = path_owned.clone();
            Box::pin(async move { fs.write_at(&path_owned, off, &data).await })
                as BoxFuture<'static, Result<()>>
        });
        push_ordered(start, window, &cache, &cancel, write_at).await
    }

    /// True when `open_source` and `open_sink` are implemented.
    fn supports_streaming(&self) -> bool {
        false
    }

    async fn open_source(&self, path: &str, start: u64) -> Result<Box<dyn ByteSource>> {
        let _ = (path, start);
        Err(Error::message("streaming reads are not supported"))
    }

    async fn open_sink(&self, path: &str, start: u64) -> Result<Box<dyn ByteSink>> {
        let _ = (path, start);
        Err(Error::message("streaming writes are not supported"))
    }

    fn shared(&self) -> Arc<dyn RemoteFs>;
}

pub async fn remove_tree(fs: &dyn RemoteFs, path: &str, is_dir: bool) -> Result<()> {
    remove_tree_cancellable(fs, path, is_dir, &CancellationToken::new()).await
}

/// Deletes depth first and stops between entries once `cancel` fires, so a
/// cancelled delete leaves a consistent (partially emptied) tree behind.
pub async fn remove_tree_cancellable(
    fs: &dyn RemoteFs,
    path: &str,
    is_dir: bool,
    cancel: &CancellationToken,
) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(Error::Cancelled);
    }
    if !is_dir {
        return fs.remove_file(path).await;
    }
    let entries = fs.list(path).await?;
    for entry in entries {
        if entry.name == "." || entry.name == ".." {
            continue;
        }
        Box::pin(remove_tree_cancellable(fs, &entry.path, entry.is_dir, cancel)).await?;
    }
    fs.remove_dir(path).await
}

pub fn sort_entries(entries: &mut [DirEntry]) {
    entries.sort_by(|left, right| {
        right
            .is_dir
            .cmp(&left.is_dir)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
}

pub use registry::SessionRegistry;
