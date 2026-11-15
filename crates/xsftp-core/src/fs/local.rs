use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use super::stream::{ByteSink, ByteSource};
use super::{sort_entries, RemoteFs};
use crate::error::{io_not_found, Result};
use crate::model::{DirEntry, FileStat, PROTOCOL_LOCAL};
use crate::paths;

pub struct LocalFs;

struct LocalSource {
    file: tokio::fs::File,
}

#[async_trait]
impl ByteSource for LocalSource {
    async fn next_chunk(&mut self, max: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; max];
        let mut filled = 0;
        while filled < max {
            let n = self.file.read(&mut buf[filled..]).await?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        buf.truncate(filled);
        Ok(buf)
    }
}

struct LocalSink {
    file: tokio::fs::File,
    written: u64,
}

#[async_trait]
impl ByteSink for LocalSink {
    async fn put(&mut self, data: &[u8]) -> Result<()> {
        self.file.write_all(data).await?;
        self.file.flush().await?;
        self.written += data.len() as u64;
        Ok(())
    }

    fn durable(&self) -> u64 {
        self.written
    }

    async fn finish(mut self: Box<Self>) -> Result<()> {
        self.file.flush().await?;
        self.file.shutdown().await?;
        Ok(())
    }
}

impl LocalFs {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }

    fn path<'a>(path: &'a str) -> &'a Path {
        Path::new(path)
    }
}

#[async_trait]
impl RemoteFs for LocalFs {
    async fn is_symlink(&self, path: &str) -> Result<bool> {
        Ok(tokio::fs::symlink_metadata(Self::path(path)).await.map_err(|err| io_not_found(err, path))?.file_type().is_symlink())
    }

    fn parallel_window(&self) -> usize {
        4
    }

    fn shared(&self) -> Arc<dyn RemoteFs> {
        Arc::new(LocalFs)
    }

    async fn list(&self, path: &str) -> Result<Vec<DirEntry>> {
        if paths::is_windows_drive_list(path) {
            return Ok(windows_drives());
        }
        let mut entries = Vec::new();
        let mut read = tokio::fs::read_dir(Self::path(path)).await.map_err(|err| io_not_found(err, path))?;
        while let Some(item) = read.next_entry().await? {
            let name = item.file_name().to_string_lossy().into_owned();
            if name == "." || name == ".." {
                continue;
            }
            let meta = item.metadata().await?;
            let modified = meta.modified().ok().and_then(format_time);
            entries.push(DirEntry {
                path: item.path().to_string_lossy().into_owned(),
                name,
                is_dir: meta.is_dir(),
                size: if meta.is_dir() { None } else { Some(meta.len()) },
                modified,
            });
        }
        sort_entries(&mut entries);
        Ok(entries)
    }

    async fn stat(&self, path: &str) -> Result<FileStat> {
        let meta = tokio::fs::metadata(Self::path(path))
            .await
            .map_err(|err| io_not_found(err, path))?;
        Ok(FileStat {
            name: paths::file_name(PROTOCOL_LOCAL, path),
            path: path.to_string(),
            is_dir: meta.is_dir(),
            size: if meta.is_dir() { None } else { Some(meta.len()) },
            modified: meta.modified().ok().and_then(format_time),
            accessed: meta.accessed().ok().and_then(format_time),
            protocol: PROTOCOL_LOCAL.into(),
            mode: unix_mode(&meta),
            owner: unix_owner(&meta),
            group: unix_group(&meta),
        })
    }

    async fn set_mode(&self, path: &str, mode: u32) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(Self::path(path), std::fs::Permissions::from_mode(mode)).await?;
            return Ok(());
        }
        #[cfg(not(unix))]
        {
            let _ = (path, mode);
            Err(crate::error::Error::message("这个系统不能修改 Unix 权限"))
        }
    }

    async fn mkdir(&self, path: &str) -> Result<()> {
        tokio::fs::create_dir(Self::path(path)).await?;
        Ok(())
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        tokio::fs::rename(Self::path(from), Self::path(to)).await?;
        Ok(())
    }

    async fn rename_noreplace(&self, from: &str, to: &str) -> Result<()> {
        let from = from.to_string();
        let to = to.to_string();
        tokio::task::spawn_blocking(move || rename_noreplace(Path::new(&from), Path::new(&to)))
            .await.map_err(|err| crate::Error::message(err.to_string()))??;
        Ok(())
    }

    async fn canonicalize(&self, path: &str) -> Result<String> {
        Ok(tokio::fs::canonicalize(path).await.map_err(|err| io_not_found(err, path))?
            .to_string_lossy().into_owned())
    }

    async fn same_file(&self, from: &str, to: &str) -> Result<bool> {
        let from = from.to_string();
        let to = to.to_string();
        match tokio::task::spawn_blocking(move || same_file::is_same_file(from, to))
            .await.map_err(|err| crate::Error::message(err.to_string()))? {
            Ok(same) => Ok(same),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    async fn remove_file(&self, path: &str) -> Result<()> {
        tokio::fs::remove_file(Self::path(path)).await?;
        Ok(())
    }

    async fn remove_dir(&self, path: &str) -> Result<()> {
        tokio::fs::remove_dir(Self::path(path)).await?;
        Ok(())
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn open_source(&self, path: &str, start: u64) -> Result<Box<dyn ByteSource>> {
        let mut file = tokio::fs::File::open(Self::path(path))
            .await
            .map_err(|err| io_not_found(err, path))?;
        file.seek(std::io::SeekFrom::Start(start)).await?;
        Ok(Box::new(LocalSource { file }))
    }

    async fn open_sink(&self, path: &str, start: u64) -> Result<Box<dyn ByteSink>> {
        if let Some(parent) = Self::path(path).parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .open(Self::path(path))
            .await?;
        file.seek(std::io::SeekFrom::Start(start)).await?;
        Ok(Box::new(LocalSink {
            file,
            written: start,
        }))
    }

    async fn read_at(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        let mut file = tokio::fs::File::open(Self::path(path))
            .await
            .map_err(|err| io_not_found(err, path))?;
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        let mut buf = vec![0u8; len];
        let mut filled = 0;
        while filled < len {
            let n = file.read(&mut buf[filled..]).await?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        buf.truncate(filled);
        Ok(buf)
    }

    async fn write_at(&self, path: &str, offset: u64, data: &[u8]) -> Result<()> {
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .open(Self::path(path))
            .await?;
        if offset == 0 && data.is_empty() {
            file.set_len(0).await?;
            return Ok(());
        }
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        file.write_all(data).await?;
        file.flush().await?;
        Ok(())
    }

    async fn reset_file(&self, path: &str) -> Result<()> {
        tokio::fs::File::create(Self::path(path)).await?;
        Ok(())
    }
}

#[cfg(unix)]
fn unix_mode(meta: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.mode())
}

#[cfg(not(unix))]
fn unix_mode(_meta: &std::fs::Metadata) -> Option<u32> {
    None
}

#[cfg(unix)]
fn unix_owner(meta: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.uid().to_string())
}

#[cfg(not(unix))]
fn unix_owner(_meta: &std::fs::Metadata) -> Option<String> {
    None
}

#[cfg(unix)]
fn unix_group(meta: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.gid().to_string())
}

#[cfg(not(unix))]
fn unix_group(_meta: &std::fs::Metadata) -> Option<String> {
    None
}

fn format_time(time: std::time::SystemTime) -> Option<String> {
    let secs = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(
        chrono::DateTime::<chrono::Utc>::from_timestamp(secs as i64, 0)?
            .format("%Y-%m-%d %H:%M")
            .to_string(),
    )
}

fn windows_drives() -> Vec<DirEntry> {
    #[cfg(windows)]
    {
        extern "system" {
            fn GetLogicalDrives() -> u32;
        }
        let mask = unsafe {
            // GetLogicalDrives has no pointer arguments; it only returns a drive bitmask.
            GetLogicalDrives()
        };
        let mut entries = Vec::new();
        for index in 0..26u8 {
            if mask & (1 << index) == 0 {
                continue;
            }
            let root = format!("{}:\\", (b'A' + index) as char);
            entries.push(DirEntry {
                name: root.clone(),
                path: root,
                is_dir: true,
                size: None,
                modified: None,
            });
        }
        entries
    }
    #[cfg(not(windows))]
    Vec::new()
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    use rustix::fs::{renameat_with, RenameFlags, CWD};
    renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(Into::into)
}

#[cfg(windows)]
fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let from: Vec<u16> = from.as_os_str().encode_wide().collect();
    let to: Vec<u16> = to.as_os_str().encode_wide().collect();
    if from.contains(&0) || to.contains(&0) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let from: Vec<u16> = from.into_iter().chain(Some(0)).collect();
    let to: Vec<u16> = to.into_iter().chain(Some(0)).collect();
    // No REPLACE_EXISTING flag: existence is checked atomically by Windows.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn rename_noreplace(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "系统不支持安全重命名"))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;

    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::relay::relay;

    #[tokio::test]
    async fn streams_a_file_and_resumes_from_an_offset() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from.bin");
        let to = dir.path().join("nested").join("to.bin");
        let payload: Vec<u8> = (0..3_000_000u32).map(|n| (n % 253) as u8).collect();
        std::fs::write(&from, &payload).unwrap();
        let fs = LocalFs::new();
        let (from_s, to_s) = (from.to_string_lossy().to_string(), to.to_string_lossy().to_string());

        let read = AtomicU64::new(0);
        let durable = AtomicU64::new(0);
        let mut source = fs.open_source(&from_s, 0).await.unwrap();
        let sink = fs.open_sink(&to_s, 0).await.unwrap();
        let end = relay(source.as_mut(), sink, 0, &read, &durable, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(end, payload.len() as u64);
        assert_eq!(std::fs::read(&to).unwrap(), payload);

        let cut = 1_234_567u64;
        let mut damaged = payload.clone();
        damaged[cut as usize..].fill(0);
        std::fs::write(&to, &damaged).unwrap();
        let read = AtomicU64::new(cut);
        let durable = AtomicU64::new(cut);
        let mut source = fs.open_source(&from_s, cut).await.unwrap();
        let sink = fs.open_sink(&to_s, cut).await.unwrap();
        relay(source.as_mut(), sink, cut, &read, &durable, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), payload);
        assert_eq!(durable.load(std::sync::atomic::Ordering::Relaxed), payload.len() as u64);
    }
}
