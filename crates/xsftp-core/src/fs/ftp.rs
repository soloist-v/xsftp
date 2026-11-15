use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use rustls::ClientConfig;
use rustls::RootCertStore;
use suppaftp::list::File;
use suppaftp::tokio::{AsyncFtpStream, AsyncRustlsConnector, AsyncRustlsFtpStream};
use suppaftp::types::FileType;
use suppaftp::Mode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio_rustls::TlsConnector;
use tokio_util::sync::CancellationToken;

use super::RemoteFs;
use crate::cache::{ByteCache, CHUNK};
use crate::error::{Error, Result};
use crate::model::{DirEntry, FileStat, Session, PROTOCOL_FTP};
use crate::paths;

enum FtpConn {
    Plain(AsyncFtpStream),
    Tls(AsyncRustlsFtpStream),
}

fn ftp_error(err: suppaftp::types::FtpError) -> Error {
    if matches!(err, suppaftp::types::FtpError::ConnectionError(_) | suppaftp::types::FtpError::BadResponse) {
        Error::Connection(err.to_string())
    } else {
        Error::message(err.to_string())
    }
}

macro_rules! ftp {
    ($conn:expr, |$stream:ident| $body:expr) => {
        match $conn {
            FtpConn::Plain($stream) => $body,
            FtpConn::Tls($stream) => $body,
        }
    };
}

pub struct FtpFs {
    stream: Mutex<FtpConn>,
}

impl FtpFs {
    pub async fn connect(session: &Session, secret: &str) -> Result<Self> {
        let host = session
            .host
            .as_deref()
            .ok_or_else(|| Error::message("ftp host is required"))?;
        let port = session.port.unwrap_or(21);
        let username = session
            .username
            .as_deref()
            .ok_or_else(|| Error::message("ftp username is required"))?;
        let addr = format!("{host}:{port}");
        let conn = if session.ftp_explicit_tls {
            let connector = rustls_connector()?;
            let stream = AsyncRustlsFtpStream::connect(&addr)
                .await
                .map_err(ftp_error)?;
            let mut stream = stream
                .into_secure(connector, host)
                .await
                .map_err(ftp_error)?;
            prepare(&mut stream, username, secret, session.ftp_passive).await?;
            FtpConn::Tls(stream)
        } else {
            let mut stream = AsyncFtpStream::connect(&addr)
                .await
                .map_err(ftp_error)?;
            prepare(&mut stream, username, secret, session.ftp_passive).await?;
            FtpConn::Plain(stream)
        };
        Ok(Self {
            stream: Mutex::new(conn),
        })
    }

    pub async fn canonical_cwd(&self) -> Result<String> {
        let mut conn = self.stream.lock().await;
        ftp!(&mut *conn, |stream| {
            stream.pwd().await.map_err(ftp_error)
        })
    }
}

async fn prepare<T>(stream: &mut T, username: &str, secret: &str, passive: bool) -> Result<()>
where
    T: FtpPrepared,
{
    stream.login(username, secret).await?;
    stream.set_mode(if passive { Mode::Passive } else { Mode::Active });
    stream.transfer_type(FileType::Binary).await?;
    Ok(())
}

trait FtpPrepared {
    async fn login(&mut self, user: &str, password: &str) -> Result<()>;
    fn set_mode(&mut self, mode: Mode);
    async fn transfer_type(&mut self, kind: FileType) -> Result<()>;
}

macro_rules! impl_prepared {
    ($ty:ty) => {
        impl FtpPrepared for $ty {
            async fn login(&mut self, user: &str, password: &str) -> Result<()> {
                suppaftp::tokio::ImplAsyncFtpStream::login(self, user, password)
                    .await
                    .map_err(|err| Error::message(err.to_string()))
            }
            fn set_mode(&mut self, mode: Mode) {
                suppaftp::tokio::ImplAsyncFtpStream::set_mode(self, mode);
            }
            async fn transfer_type(&mut self, kind: FileType) -> Result<()> {
                suppaftp::tokio::ImplAsyncFtpStream::transfer_type(self, kind)
                    .await
                    .map_err(|err| Error::message(err.to_string()))
            }
        }
    };
}

impl_prepared!(AsyncFtpStream);
impl_prepared!(AsyncRustlsFtpStream);

fn rustls_connector() -> Result<AsyncRustlsConnector> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(AsyncRustlsConnector::from(TlsConnector::from(Arc::new(config))))
}

#[async_trait]
impl RemoteFs for FtpFs {
    async fn canonical_home(&self) -> Result<String> {
        self.canonical_cwd().await
    }

    async fn list(&self, path: &str) -> Result<Vec<DirEntry>> {
        let mut conn = self.stream.lock().await;
        let lines = ftp!(&mut *conn, |stream| {
            stream
                .list(Some(path))
                .await
                .map_err(ftp_error)
        })?;
        let mut entries = Vec::new();
        for line in lines {
            let Ok(file) = File::try_from(line.as_str()) else {
                continue;
            };
            let name = file.name().to_string();
            if name == "." || name == ".." {
                continue;
            }
            entries.push(DirEntry {
                path: paths::join(PROTOCOL_FTP, path, &name),
                is_dir: file.is_directory(),
                size: if file.is_directory() {
                    None
                } else {
                    Some(file.size() as u64)
                },
                modified: ftp_time(file.modified()),
                name,
            });
        }
        super::sort_entries(&mut entries);
        Ok(entries)
    }

    async fn stat(&self, path: &str) -> Result<FileStat> {
        let parent = paths::parent(PROTOCOL_FTP, path).unwrap_or_else(|| "/".into());
        let name = paths::file_name(PROTOCOL_FTP, path);
        let entries = self.list(&parent).await?;
        entries
            .into_iter()
            .find(|entry| entry.name == name)
            .map(|entry| FileStat {
                path: path.to_string(),
                name: entry.name,
                is_dir: entry.is_dir,
                size: entry.size,
                modified: entry.modified,
                accessed: None,
                protocol: PROTOCOL_FTP.into(),
                mode: None,
                owner: None,
                group: None,
            })
            .ok_or_else(|| Error::NotFound(path.to_string()))
    }

    async fn mkdir(&self, path: &str) -> Result<()> {
        let mut conn = self.stream.lock().await;
        ftp!(&mut *conn, |stream| {
            stream
                .mkdir(path)
                .await
                .map_err(|err| Error::message(err.to_string()))
        })
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        let mut conn = self.stream.lock().await;
        ftp!(&mut *conn, |stream| {
            stream
                .rename(from, to)
                .await
                .map_err(|err| Error::message(err.to_string()))
        })
    }

    async fn remove_file(&self, path: &str) -> Result<()> {
        let mut conn = self.stream.lock().await;
        ftp!(&mut *conn, |stream| {
            stream
                .rm(path)
                .await
                .map_err(|err| Error::message(err.to_string()))
        })
    }

    async fn remove_dir(&self, path: &str) -> Result<()> {
        let mut conn = self.stream.lock().await;
        ftp!(&mut *conn, |stream| {
            stream
                .rmdir(path)
                .await
                .map_err(|err| Error::message(err.to_string()))
        })
    }

    async fn read_at(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        let mut conn = self.stream.lock().await;
        ftp!(&mut *conn, |stream| {
            if offset > 0 {
                stream
                    .resume_transfer(offset as usize)
                    .await
                    .map_err(|err| Error::message(err.to_string()))?;
            }
            let mut data = stream
                .retr_as_stream(path)
                .await
                .map_err(|err| Error::message(err.to_string()))?;
            let mut buf = vec![0u8; len];
            let n = data
                .read(&mut buf)
                .await
                .map_err(|err| Error::message(err.to_string()))?;
            buf.truncate(n);
            data.finish()
                .await
                .map_err(|err| Error::message(err.to_string()))?;
            Ok(buf)
        })
    }

    async fn write_at(&self, path: &str, offset: u64, data: &[u8]) -> Result<()> {
        let mut conn = self.stream.lock().await;
        ftp!(&mut *conn, |stream| {
            if offset > 0 {
                stream
                    .resume_transfer(offset as usize)
                    .await
                    .map_err(|err| Error::message(err.to_string()))?;
            }
            let mut out = stream
                .put_with_stream(path)
                .await
                .map_err(|err| Error::message(err.to_string()))?;
            out.write_all(data)
                .await
                .map_err(|err| Error::message(err.to_string()))?;
            out.finish()
                .await
                .map_err(|err| Error::message(err.to_string()))?;
            Ok(())
        })
    }

    async fn reset_file(&self, path: &str) -> Result<()> {
        self.write_at(path, 0, b"").await
    }

    async fn pull_into(
        &self,
        path: &str,
        start: u64,
        total: u64,
        cache: Arc<ByteCache>,
        cancel: CancellationToken,
    ) -> Result<u64> {
        let mut conn = self.stream.lock().await;
        ftp!(&mut *conn, |stream| {
            if start > 0 {
                stream
                    .resume_transfer(start as usize)
                    .await
                    .map_err(|err| Error::message(err.to_string()))?;
            }
            let mut data = stream
                .retr_as_stream(path)
                .await
                .map_err(|err| Error::message(err.to_string()))?;
            let mut offset = start;
            let mut buf = vec![0u8; CHUNK];
            loop {
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let n = data
                    .read(&mut buf)
                    .await
                    .map_err(|err| Error::message(err.to_string()))?;
                if n == 0 {
                    break;
                }
                cache.write_at(offset, &buf[..n]).await?;
                offset += n as u64;
                cache.commit_cached(offset);
                if total > 0 && offset >= total {
                    break;
                }
            }
            data.finish()
                .await
                .map_err(|err| Error::message(err.to_string()))?;
            cache.mark_pull_done();
            Ok(offset)
        })
    }

    async fn push_from(
        &self,
        path: &str,
        start: u64,
        cache: Arc<ByteCache>,
        cancel: CancellationToken,
    ) -> Result<u64> {
        let mut conn = self.stream.lock().await;
        ftp!(&mut *conn, |stream| {
            if start > 0 {
                stream
                    .resume_transfer(start as usize)
                    .await
                    .map_err(|err| Error::message(err.to_string()))?;
            }
            let mut out = stream
                .put_with_stream(path)
                .await
                .map_err(|err| Error::message(err.to_string()))?;
            let mut offset = start;
            loop {
                if cancel.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                let have = cache.cached();
                if offset >= have {
                    if cache.pull_done() && offset >= cache.cached() {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    continue;
                }
                let len = usize::try_from(have - offset).unwrap_or(usize::MAX).min(CHUNK);
                let bytes = cache.read_at(offset, len).await?;
                if bytes.is_empty() {
                    break;
                }
                out.write_all(&bytes)
                    .await
                    .map_err(|err| Error::message(err.to_string()))?;
                offset += bytes.len() as u64;
                cache.commit_delivered(offset);
            }
            out.finish()
                .await
                .map_err(|err| Error::message(err.to_string()))?;
            Ok(offset)
        })
    }

    fn shared(&self) -> Arc<dyn RemoteFs> {
        Arc::new(UnavailableFtp)
    }
}

fn ftp_time(time: SystemTime) -> Option<String> {
    let secs = time.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    Some(
        chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0)?
            .format("%Y-%m-%d %H:%M")
            .to_string(),
    )
}

struct UnavailableFtp;

#[async_trait]
impl RemoteFs for UnavailableFtp {
    fn shared(&self) -> Arc<dyn RemoteFs> {
        Arc::new(UnavailableFtp)
    }

    async fn list(&self, _: &str) -> Result<Vec<DirEntry>> {
        Err(Error::message("ftp connection is not shared"))
    }
    async fn stat(&self, _: &str) -> Result<FileStat> {
        Err(Error::message("ftp connection is not shared"))
    }
    async fn mkdir(&self, _: &str) -> Result<()> {
        Err(Error::message("ftp connection is not shared"))
    }
    async fn rename(&self, _: &str, _: &str) -> Result<()> {
        Err(Error::message("ftp connection is not shared"))
    }
    async fn remove_file(&self, _: &str) -> Result<()> {
        Err(Error::message("ftp connection is not shared"))
    }
    async fn remove_dir(&self, _: &str) -> Result<()> {
        Err(Error::message("ftp connection is not shared"))
    }
    async fn read_at(&self, _: &str, _: u64, _: usize) -> Result<Vec<u8>> {
        Err(Error::message("ftp connection is not shared"))
    }
    async fn write_at(&self, _: &str, _: u64, _: &[u8]) -> Result<()> {
        Err(Error::message("ftp connection is not shared"))
    }
    async fn reset_file(&self, _: &str) -> Result<()> {
        Err(Error::message("ftp connection is not shared"))
    }
}
