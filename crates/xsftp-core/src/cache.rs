use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Mutex;

use crate::error::Result;

pub const CHUNK: usize = 256 * 1024;

pub struct ByteCache {
    path: PathBuf,
    writer: Mutex<tokio::fs::File>,
    cached: AtomicU64,
    delivered: AtomicU64,
    pull_done: AtomicBool,
}

impl ByteCache {
    pub async fn open(path: &Path, durable_cached: u64, preallocate: Option<u64>) -> Result<Arc<Self>> {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(path)
            .await?;
        let len = file.metadata().await?.len();
        let cached = durable_cached.min(len);
        if let Some(total) = preallocate {
            if len < total {
                file.set_len(total).await?;
            }
        }
        Ok(Arc::new(Self {
            path: path.to_path_buf(),
            writer: Mutex::new(file),
            cached: AtomicU64::new(cached),
            delivered: AtomicU64::new(0),
            pull_done: AtomicBool::new(false),
        }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn cached(&self) -> u64 {
        self.cached.load(Ordering::Acquire)
    }

    pub fn delivered(&self) -> u64 {
        self.delivered.load(Ordering::Acquire)
    }

    pub fn commit_delivered(&self, contiguous: u64) {
        self.delivered.store(contiguous, Ordering::Release);
    }

    pub fn mark_pull_done(&self) {
        self.pull_done.store(true, Ordering::Release);
    }

    pub fn pull_done(&self) -> bool {
        self.pull_done.load(Ordering::Acquire)
    }

    pub fn commit_cached(&self, contiguous: u64) {
        self.cached.store(contiguous, Ordering::Release);
    }

    pub async fn write_at(&self, offset: u64, data: &[u8]) -> Result<()> {
        let mut file = self.writer.lock().await;
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        file.write_all(data).await?;
        // tokio files buffer writes; readers use another handle, so make the bytes visible now.
        file.flush().await?;
        Ok(())
    }

    pub async fn read_at(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let mut file = tokio::fs::File::open(&self.path).await?;
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        let mut buf = vec![0u8; len];
        file.read_exact(&mut buf).await?;
        Ok(buf)
    }

    pub async fn sync(&self) -> Result<()> {
        self.writer.lock().await.sync_all().await?;
        Ok(())
    }
}
