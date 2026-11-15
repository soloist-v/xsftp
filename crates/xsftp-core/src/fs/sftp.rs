use std::fmt;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use russh::client::{self, Handler};
use russh::ChannelMsg;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use xsftp_sftp::{Reader, Session as SftpSession, WriteMode, Writer};
use tokio_util::sync::CancellationToken;

use crate::cache::ByteCache;
use tokio::sync::mpsc;

use super::stream::{ByteSink, ByteSource};
use super::RemoteFs;
use crate::error::{Error, Result};
use crate::model::{DirEntry, FileStat, HostKeyInfo, PROTOCOL_SFTP};
use crate::paths;
use crate::terminal::{shell_in_dir_command, StartupGate, TermChannel, TermEvent, TermInput, TermRequest};

/// Seconds one SFTP request may take before the connection is considered stuck.
const REQUEST_TIMEOUT_SECS: u64 = 120;
const BROWSE_TIMEOUT_SECS: u64 = 12;

#[cfg(all(test, target_os = "linux"))]
mod monitor_tests;

#[cfg(test)]
mod transfer_tests;

#[cfg(test)]
mod connection_tests;

#[cfg(test)]
#[allow(dead_code)]
#[path = "../../../xsftp-sftp/tests/support/mod.rs"]
mod test_wire;

struct SftpSource {
    reader: Reader,
}

#[async_trait]
impl ByteSource for SftpSource {
    async fn next_chunk(&mut self, max: usize) -> Result<Vec<u8>> {
        self.reader.read_chunk(max).await.map_err(adaptive_error)
    }
}

struct SftpSink {
    writer: Writer,
}

#[async_trait]
impl ByteSink for SftpSink {
    async fn put(&mut self, data: &[u8]) -> Result<()> {
        self.writer.write(data).await.map_err(adaptive_error)
    }

    fn durable(&self) -> u64 {
        self.writer.acknowledged()
    }

    async fn finish(self: Box<Self>) -> Result<()> {
        self.writer.finish().await.map_err(adaptive_error)?;
        Ok(())
    }
}

pub struct SftpFs {
    session: Arc<SftpSession>,
    /// Set for channels borrowed from a link; they go back to its idle pool on drop.
    lease: Option<TransferLease>,
}

struct TransferLease {
    shared: Arc<SftpShared>,
    requests: Requests,
}

struct IdleChannel {
    session: Arc<SftpSession>,
    requests: Requests,
}

/// Idle transfer channels kept per connection so small files do not each pay
/// for a channel open, subsystem request and protocol handshake.
const MAX_IDLE_CHANNELS: usize = 8;

impl Drop for SftpFs {
    fn drop(&mut self) {
        let Some(lease) = self.lease.take() else {
            return;
        };
        if Arc::strong_count(&self.session) != 1 || !self.session.is_idle() {
            return;
        }
        let Ok(current) = lease.shared.transfer_requests.try_lock() else { return; };
        if !current.as_ref().is_some_and(|requests|
            requests.same_channel(&lease.requests) && !requests.is_closed()) {
            return;
        }
        let mut idle = lease.shared.idle.lock().unwrap_or_else(|err| err.into_inner());
        if idle.len() < MAX_IDLE_CHANNELS {
            idle.push(IdleChannel { session: Arc::clone(&self.session), requests: lease.requests.clone() });
        }
    }
}

impl SftpFs {
    fn new(session: SftpSession) -> Self {
        Self {
            session: Arc::new(session),
            lease: None,
        }
    }

    pub async fn canonical_cwd(&self) -> Result<String> {
        self.session
            .canonicalize(".")
            .await
            .map_err(adaptive_error)
    }
}

#[async_trait]
impl RemoteFs for SftpFs {
    async fn is_symlink(&self, path: &str) -> Result<bool> {
        let metadata = self.session.symlink_metadata(path).await.map_err(|err| map_missing(err, path))?;
        Ok(metadata.permissions.is_some_and(|mode| mode & 0o170000 == 0o120000))
    }

    fn shared(&self) -> Arc<dyn RemoteFs> {
        Arc::new(SftpFs {
            session: Arc::clone(&self.session),
            lease: None,
        })
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    async fn open_source(&self, path: &str, start: u64) -> Result<Box<dyn ByteSource>> {
        let reader = self.session.open_reader(path, start).await.map_err(|err| map_missing(err, path))?;
        Ok(Box::new(SftpSource { reader }))
    }

    async fn open_sink(&self, path: &str, start: u64) -> Result<Box<dyn ByteSink>> {
        let writer = self.session.open_writer(path, WriteMode::Resume { offset: start, discard_tail: true })
            .await.map_err(|err| map_missing(err, path))?;
        Ok(Box::new(SftpSink { writer }))
    }

    async fn list(&self, path: &str) -> Result<Vec<DirEntry>> {
        let listing = self
            .session
            .read_dir(path)
            .await
            .map_err(adaptive_error)?;
        let mut entries = Vec::new();
        for entry in listing {
            let name = entry.name;
            if name == "." || name == ".." {
                continue;
            }
            let meta = entry.metadata;
            entries.push(DirEntry {
                path: paths::join(PROTOCOL_SFTP, path, &name),
                name: name.to_string(),
                is_dir: meta.is_dir(),
                size: if meta.is_dir() { None } else { Some(meta.len()) },
                modified: meta.modified().ok().and_then(system_time_string),
            });
        }
        super::sort_entries(&mut entries);
        Ok(entries)
    }

    async fn stat(&self, path: &str) -> Result<FileStat> {
        let meta = self
            .session
            .metadata(path)
            .await
            .map_err(|err| map_missing(err, path))?;
        Ok(FileStat {
            name: paths::file_name(PROTOCOL_SFTP, path),
            path: path.to_string(),
            is_dir: meta.is_dir(),
            size: if meta.is_dir() { None } else { Some(meta.len()) },
            modified: meta.modified().ok().and_then(system_time_string),
            accessed: meta.accessed().ok().and_then(system_time_string),
            protocol: PROTOCOL_SFTP.into(),
            mode: meta.permissions,
            owner: meta.user.clone().or_else(|| meta.uid.map(|id| id.to_string())),
            group: meta.group.clone().or_else(|| meta.gid.map(|id| id.to_string())),
        })
    }

    async fn set_mode(&self, path: &str, mode: u32) -> Result<()> {
        let mut attrs = xsftp_sftp::FileAttributes::default();
        attrs.permissions = Some(mode);
        self.session
            .set_metadata(path, attrs)
            .await
            .map_err(|err| map_missing(err, path))
    }

    async fn mkdir(&self, path: &str) -> Result<()> {
        self.session
            .create_dir(path)
            .await
            .map_err(|err| Error::message(err.to_string()))
    }

    async fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.session
            .rename(from, to)
            .await
            .map_err(|err| Error::message(err.to_string()))
    }

    async fn canonicalize(&self, path: &str) -> Result<String> {
        self.session.canonicalize(path).await.map_err(|err| map_missing(err, path))
    }

    async fn remove_file(&self, path: &str) -> Result<()> {
        self.session
            .remove_file(path)
            .await
            .map_err(|err| Error::message(err.to_string()))
    }

    async fn remove_dir(&self, path: &str) -> Result<()> {
        self.session
            .remove_dir(path)
            .await
            .map_err(|err| Error::message(err.to_string()))
    }

    async fn read_at(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.session.read_at(path, offset, len).await.map_err(|err| map_missing(err, path))
    }

    async fn write_at(&self, path: &str, offset: u64, data: &[u8]) -> Result<()> {
        self.session.write_at(path, offset, data).await.map_err(|err| map_missing(err, path))
    }

    async fn reset_file(&self, path: &str) -> Result<()> {
        self.session.reset_file(path).await.map_err(|err| map_missing(err, path))
    }

    fn supports_atomic_replace(&self) -> bool {
        self.session.supports_atomic_replace()
    }

    async fn create_new_file(&self, path: &str) -> Result<()> {
        self.session.open_writer(path, WriteMode::CreateNew).await
            .map_err(|err| map_missing(err, path))?
            .finish().await.map_err(adaptive_error)?;
        // This entry is a staging file: keep partial contents private until commit.
        if let Err(err) = self.set_mode(path, 0o600).await {
            let _ = self.remove_file(path).await;
            return Err(err);
        }
        Ok(())
    }

    async fn replace_file(&self, from: &str, to: &str) -> Result<()> {
        self.session.replace_file(from, to).await.map_err(adaptive_error)
    }

    async fn pull_into(&self, path: &str, start: u64, total: u64, cache: Arc<ByteCache>, cancel: CancellationToken) -> Result<u64> {
        let mut reader = crate::ops::cancellable(&cancel, async {
            self.session.open_reader(path, start).await.map_err(|err| map_missing(err, path))
        }).await?;
        if total > 0 && reader.total_len() != total {
            return Err(Error::message("源文件大小已经改变"));
        }
        let mut offset = start;
        loop {
            let data = crate::ops::cancellable(&cancel, async {
                reader.read_chunk(crate::relay::RELAY_CHUNK).await.map_err(adaptive_error)
            }).await?;
            if data.is_empty() { break; }
            cache.write_at(offset, &data).await?;
            offset += data.len() as u64;
            cache.commit_cached(offset);
        }
        cache.mark_pull_done();
        Ok(offset)
    }

    async fn push_from(&self, path: &str, start: u64, cache: Arc<ByteCache>, cancel: CancellationToken) -> Result<u64> {
        let mut sink = crate::ops::cancellable(&cancel, self.open_sink(path, start)).await?;
        let mut offset = start;
        loop {
            if cancel.is_cancelled() { return Err(Error::Cancelled); }
            let available = cache.cached();
            if offset >= available {
                if cache.pull_done() { break; }
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(Error::Cancelled),
                    _ = tokio::time::sleep(std::time::Duration::from_millis(5)) => {}
                }
                continue;
            }
            let length = (available - offset).min(crate::relay::RELAY_CHUNK as u64) as usize;
            let data = cache.read_at(offset, length).await?;
            crate::ops::cancellable(&cancel, sink.put(&data)).await?;
            offset += data.len() as u64;
            cache.commit_delivered(sink.durable());
        }
        crate::ops::cancellable(&cancel, sink.finish()).await?;
        cache.commit_delivered(offset);
        Ok(offset)
    }

}

/// Where and as whom to connect; kept so the transfer connection can be opened later.
#[derive(Clone)]
struct Credentials {
    host: String,
    port: u16,
    username: String,
    secret: String,
    key_path: Option<String>,
    trusted_fingerprint: Option<String>,
}

type Requests = mpsc::UnboundedSender<LinkRequest>;

/// A session uses two SSH connections: one for browsing and one for transfers
/// and remote commands. A transfer keeps its connection's send queue full, so on
/// a shared connection every directory listing would wait behind the file data.
struct SftpShared {
    browse_requests: Requests,
    transfer_requests: tokio::sync::Mutex<Option<Requests>>,
    credentials: Credentials,
    browse: Mutex<Option<Arc<SftpFs>>>,
    browse_connecting: tokio::sync::Mutex<()>,
    idle: Mutex<Vec<IdleChannel>>,
}

#[derive(Clone)]
pub struct SftpLink {
    inner: Arc<SftpShared>,
}

/// A monitor owns its connection. Neither sampling nor dropping it touches the
/// browse/transfer request queues or an interactive terminal's connection.
pub struct MonitorConnection {
    handle: Option<client::Handle<AcceptKey>>,
}

impl MonitorConnection {
    pub async fn sample(&self, full: bool) -> Result<crate::monitor::Sample> {
        let command = crate::monitor::command(full);
        let handle = self.handle.as_ref().expect("live monitor connection");
        let output = tokio::time::timeout(std::time::Duration::from_secs(8), monitor_command(handle, &command))
            .await.map_err(|_| Error::message("服务器监控采样超时"))??;
        crate::monitor::parse(&output)
    }
}

impl Drop for MonitorConnection {
    fn drop(&mut self) {
        if let (Some(handle), Ok(runtime)) = (self.handle.take(), tokio::runtime::Handle::try_current()) {
            runtime.spawn(async move {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(1), handle.disconnect(russh::Disconnect::ByApplication, "monitor closed", "")).await;
            });
        }
    }
}

enum LinkRequest {
    OpenSftp(u64, tokio::sync::oneshot::Sender<Result<SftpFs>>),
    Exec(String, CancellationToken, tokio::sync::oneshot::Sender<Result<()>>),
}

/// Serves requests on one SSH connection, one at a time, until every sender is gone.
fn serve(mut handle: client::Handle<AcceptKey>) -> Requests {
    let (tx, mut rx) = mpsc::unbounded_channel::<LinkRequest>();
    tokio::spawn(async move {
        loop {
            let request = tokio::select! {
                biased;
                _ = &mut handle => break,
                request = rx.recv() => match request {
                    Some(request) => request,
                    None => break,
                },
            };
            match request {
                LinkRequest::OpenSftp(timeout, reply) => {
                    let _ = reply.send(open_channel(&handle, timeout).await);
                }
                LinkRequest::Exec(command, cancel, reply) => {
                    if cancel.is_cancelled() || reply.is_closed() { continue; }
                    let _ = reply.send(exec_command(&handle, &command, &cancel).await);
                }
            }
        }
    });
    tx
}

async fn ask<T>(
    requests: &Requests,
    make: impl FnOnce(tokio::sync::oneshot::Sender<Result<T>>) -> LinkRequest,
) -> Result<T> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    requests
        .send(make(tx))
        .map_err(|_| Error::Connection("sftp connection closed".into()))?;
    rx.await
        .map_err(|_| Error::Connection("sftp connection closed".into()))?
}

impl SftpLink {
    pub async fn connect(
        host: &str,
        port: u16,
        username: &str,
        secret: &str,
        key_path: Option<&str>,
        trusted_fingerprint: Option<String>,
    ) -> Result<Self> {
        let credentials = Credentials {
            host: host.to_string(),
            port,
            username: username.to_string(),
            secret: secret.to_string(),
            key_path: key_path.map(str::to_string),
            trusted_fingerprint,
        };
        let handle = connect_with(&credentials).await?;
        Ok(Self {
            inner: Arc::new(SftpShared {
                browse_requests: serve(handle),
                transfer_requests: tokio::sync::Mutex::new(None),
                credentials,
                browse: Mutex::new(None),
                browse_connecting: tokio::sync::Mutex::new(()),
                idle: Mutex::new(Vec::new()),
            }),
        })
    }

    pub fn cached_browse(&self) -> Option<Arc<SftpFs>> {
        if !self.is_connected() { return None; }
        self.inner
            .browse
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .as_ref().filter(|fs| fs.session.is_healthy()).cloned()
    }

    pub async fn browse(&self) -> Result<Arc<SftpFs>> {
        if let Some(existing) = self.cached_browse() {
            return Ok(existing);
        }
        let _connecting = self.inner.browse_connecting.lock().await;
        if let Some(existing) = self.cached_browse() {
            return Ok(existing);
        }
        let opened = Arc::new(self.open().await?);
        *self.inner.browse.lock().unwrap_or_else(|err| err.into_inner()) = Some(Arc::clone(&opened));
        Ok(opened)
    }

    /// Borrows a transfer channel, reusing an idle one when it still answers.
    /// Transfer channels live on their own connection, opened on first use.
    pub async fn lease(&self) -> Result<SftpFs> {
        loop {
            let idle = self
                .inner
                .idle
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .pop();
            let Some(IdleChannel { session, requests }) = idle else {
                break;
            };
            if !session.is_idle() || requests.is_closed() {
                let _ = session.close();
                continue;
            }
            // A silent TCP blackhole must not cost 120 seconds per idle channel.
            let probe = tokio::time::timeout(std::time::Duration::from_secs(3), session.canonicalize(".")).await;
            if matches!(probe, Ok(Ok(_))) {
                let current = self.inner.transfer_requests.lock().await;
                if !current.as_ref().is_some_and(|now| now.same_channel(&requests)) {
                    let _ = session.close();
                    continue;
                }
                return Ok(SftpFs {
                    session,
                    lease: Some(TransferLease { shared: Arc::clone(&self.inner), requests }),
                });
            }
            let _ = session.close();
            self.reset_transfer(&requests).await;
            break;
        }
        self.transfer_channel().await
    }

    /// A new SFTP channel on the browse connection.
    pub async fn open(&self) -> Result<SftpFs> {
        tokio::time::timeout(std::time::Duration::from_secs(BROWSE_TIMEOUT_SECS),
            ask(&self.inner.browse_requests, |reply| LinkRequest::OpenSftp(BROWSE_TIMEOUT_SECS, reply)))
            .await.map_err(|_| Error::Connection("打开 SFTP 浏览通道超时".into()))?
    }

    /// Runs a command on the transfer connection, so a long one cannot stall browsing.
    pub async fn exec(&self, command: &str) -> Result<()> {
        let command = command.to_string();
        let cancel = CancellationToken::new();
        let _on_drop = cancel.clone().drop_guard();
        // A command that exits with an error says nothing about the connection.
        self.on_transfer_connection(false, |requests| async move {
            ask(&requests, |reply| LinkRequest::Exec(command, cancel, reply)).await
        })
        .await
    }

    async fn transfer_channel(&self) -> Result<SftpFs> {
        let shared = Arc::clone(&self.inner);
        self.on_transfer_connection(true, |requests| async move {
            let mut fs = tokio::time::timeout(std::time::Duration::from_secs(BROWSE_TIMEOUT_SECS),
                ask(&requests, |reply| LinkRequest::OpenSftp(REQUEST_TIMEOUT_SECS, reply)))
                .await.map_err(|_| Error::Connection("打开 SFTP 传输通道超时".into()))??;
            fs.lease = Some(TransferLease { shared, requests });
            Ok(fs)
        }).await
    }

    /// Runs `work` against the transfer connection, connecting first if needed.
    /// With `reset_on_error`, a failure drops the connection (and the channels
    /// pooled on it) so the next transfer starts from a fresh one.
    async fn on_transfer_connection<T, F, Fut>(&self, reset_on_error: bool, work: F) -> Result<T>
    where
        F: FnOnce(Requests) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let requests = {
            let mut slot = self.inner.transfer_requests.lock().await;
            match slot.as_ref().filter(|requests| !requests.is_closed()) {
                Some(requests) => requests.clone(),
                None => {
                    self.inner.idle.lock().unwrap_or_else(|err| err.into_inner()).clear();
                    let handle = connect_with(&self.inner.credentials).await?;
                    let requests = serve(handle);
                    *slot = Some(requests.clone());
                    requests
                }
            }
        };
        let outcome = work(requests.clone()).await;
        if outcome.as_ref().err().is_some_and(|err| reset_on_error || err.is_connection_error()) {
            self.reset_transfer(&requests).await;
        }
        outcome
    }

    async fn reset_transfer(&self, failed: &Requests) {
        let mut current = self.inner.transfer_requests.lock().await;
        if current.as_ref().is_some_and(|now| now.same_channel(failed)) {
            *current = None;
            self.inner.idle.lock().unwrap_or_else(|err| err.into_inner()).clear();
        }
    }

    pub fn is_connected(&self) -> bool {
        !self.inner.browse_requests.is_closed()
    }

    pub fn same_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    pub fn owns_browse(&self, fs: &Arc<dyn RemoteFs>) -> bool {
        self.inner.browse.lock().unwrap_or_else(|err| err.into_inner()).as_ref()
            .is_some_and(|current| Arc::ptr_eq(&(current.clone() as Arc<dyn RemoteFs>), fs))
    }

    /// Starts an interactive shell on a connection of its own, so a busy shell never
    /// holds up browsing or transfers and closing it never disturbs them.
    pub async fn open_terminal(&self, request: TermRequest) -> Result<TermChannel> {
        let handle = connect_with(&self.inner.credentials).await?;
        let channel = handle
            .channel_open_session()
            .await
            .map_err(|err| Error::message(err.to_string()))?;
        channel
            .request_pty(true, "xterm-256color", u32::from(request.cols), u32::from(request.rows), 0, 0, &[])
            .await
            .map_err(|err| Error::message(err.to_string()))?;
        let started = match &request.work_dir {
            Some(dir) => channel.exec(true, shell_in_dir_command(dir)).await,
            None => channel.request_shell(true).await,
        };
        started.map_err(|err| Error::message(err.to_string()))?;
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        tokio::spawn(pump_terminal(handle, channel, input_rx, events_tx, request.startup));
        Ok(TermChannel { input: input_tx, events: events_rx })
    }

    pub async fn open_monitor(&self, trusted_fingerprint: Option<String>) -> Result<MonitorConnection> {
        // The user may have accepted a new host key since the browser connected.
        let credentials = Credentials { trusted_fingerprint, ..self.inner.credentials.clone() };
        Ok(MonitorConnection { handle: Some(connect_with(&credentials).await?) })
    }

    pub fn invalidate(&self) {
        *self.inner.browse.lock().unwrap_or_else(|err| err.into_inner()) = None;
    }
}

/// Moves bytes between the shell channel and the terminal until either side ends.
/// The connection lives exactly as long as this task.
async fn pump_terminal(
    handle: client::Handle<AcceptKey>,
    mut channel: russh::Channel<client::Msg>,
    mut input: mpsc::UnboundedReceiver<TermInput>,
    events: mpsc::UnboundedSender<TermEvent>,
    startup: Option<String>,
) {
    let mut gate = StartupGate::new(startup, std::time::Instant::now());
    // Whether the shell ended by itself (`exit`), as opposed to the connection going away.
    let mut exited = false;
    let reason = loop {
        let due = gate.due();
        tokio::select! {
            message = channel.wait() => match message {
                Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                    gate.output_seen(std::time::Instant::now());
                    if events.send(TermEvent::Data(data.to_vec())).is_err() {
                        break None;
                    }
                }
                Some(ChannelMsg::ExitSignal { error_message, signal_name, .. }) => {
                    break Some(if error_message.is_empty() {
                        format!("{signal_name:?}")
                    } else {
                        error_message
                    });
                }
                Some(ChannelMsg::Failure) => break Some("服务器拒绝打开终端".to_string()),
                Some(ChannelMsg::ExitStatus { .. }) => exited = true,
                Some(ChannelMsg::Close) | None => {
                    break if exited { None } else { Some("连接已断开".to_string()) };
                }
                Some(_) => {}
            },
            typed = input.recv() => match typed {
                None => break None,
                Some(TermInput::Data(bytes)) => {
                    if let Err(err) = channel.data(&bytes[..]).await {
                        break Some(err.to_string());
                    }
                }
                Some(TermInput::Resize { rows, cols }) => {
                    let _ = channel.window_change(u32::from(cols), u32::from(rows), 0, 0).await;
                }
            },
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due.unwrap_or_else(std::time::Instant::now))), if due.is_some() => {
                if let Some(text) = gate.take() {
                    if let Err(err) = channel.data(text.as_bytes()).await {
                        break Some(err.to_string());
                    }
                }
            }
        }
    };
    let _ = channel.close().await;
    let _ = events.send(TermEvent::Closed(reason));
    drop(handle);
}

async fn exec_command(handle: &client::Handle<AcceptKey>, command: &str, cancel: &CancellationToken) -> Result<()> {
    let mut channel = handle
        .channel_open_session()
        .await
        .map_err(|err| Error::Connection(err.to_string()))?;
    channel
        .exec(true, command)
        .await
        .map_err(|err| Error::Connection(err.to_string()))?;
    let mut stderr = String::new();
    let mut stdout = String::new();
    let mut status = None;
    loop {
        let message = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = tokio::time::timeout(std::time::Duration::from_secs(1), channel.signal(russh::Sig::TERM)).await;
                let _ = tokio::time::timeout(std::time::Duration::from_secs(1), channel.close()).await;
                return Err(Error::Cancelled);
            },
            message = channel.wait() => match message { Some(message) => message, None => break },
        };
        match message {
            ChannelMsg::Data { data } => {
                if stdout.len() < 64 * 1024 { stdout.push_str(&String::from_utf8_lossy(&data)); }
            },
            ChannelMsg::ExtendedData { data, ext: 1 } => {
                if stderr.len() < 64 * 1024 { stderr.push_str(&String::from_utf8_lossy(&data)); }
            }
            ChannelMsg::Eof => {}
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            ChannelMsg::ExitSignal { error_message, .. } => {
                return Err(Error::message(if error_message.is_empty() {
                    "remote extract was killed".into()
                } else {
                    error_message
                }));
            }
            ChannelMsg::Close => break,
            ChannelMsg::Failure => return Err(Error::message("服务器拒绝执行远程命令")),
            _ => {}
        }
    }
    match status {
        Some(0) => Ok(()),
        None => Err(Error::Connection("远程命令未返回退出状态，操作结果尚未确认".into())),
        Some(code) => {
            let detail = if stderr.trim().is_empty() {
                stdout.trim()
            } else {
                stderr.trim()
            };
            Err(Error::message(if detail.is_empty() {
                format!("远程命令失败，退出状态 {code}")
            } else {
                format!("远程命令失败，退出状态 {code}: {detail}")
            }))
        }
    }
}

async fn monitor_command(handle: &client::Handle<AcceptKey>, command: &str) -> Result<String> {
    const OUTPUT_LIMIT: usize = 256 * 1024;
    let mut channel = handle.channel_open_session().await.map_err(|err| Error::message(err.to_string()))?;
    channel.exec(true, command).await.map_err(|err| Error::message(err.to_string()))?;
    let mut output = Vec::new();
    let mut stderr = Vec::new();
    let mut status = None;
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } => output.extend_from_slice(&data),
            ChannelMsg::ExtendedData { data, ext: 1 } => stderr.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            ChannelMsg::ExitSignal { .. } | ChannelMsg::Failure => return Err(Error::message("服务器拒绝或中止了监控采样命令")),
            ChannelMsg::Close => break,
            _ => {}
        }
        if output.len().saturating_add(stderr.len()) > OUTPUT_LIMIT {
            let _ = channel.close().await;
            return Err(Error::message("服务器监控数据超出大小限制"));
        }
    }
    if status != Some(0) {
        return Err(Error::message(format!("监控采样失败：{}", String::from_utf8_lossy(&stderr).trim())));
    }
    String::from_utf8(output).map_err(|_| Error::message("服务器监控数据编码无效"))
}

async fn open_channel(handle: &client::Handle<AcceptKey>, timeout_secs: u64) -> Result<SftpFs> {
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|err| Error::Connection(err.to_string()))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|err| Error::Connection(err.to_string()))?;
    let session = SftpSession::new(channel.into_stream(), std::time::Duration::from_secs(timeout_secs))
        .await
        .map_err(adaptive_error)?;
    Ok(SftpFs::new(session))
}

/// Longest a connection attempt (TCP, key exchange and login) may take. Without a
/// limit, an unreachable host holds the caller until the operating system gives up.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

async fn connect_with(credentials: &Credentials) -> Result<client::Handle<AcceptKey>> {
    let attempt = connect_ssh(
        &credentials.host,
        credentials.port,
        &credentials.username,
        &credentials.secret,
        credentials.key_path.as_deref(),
        credentials.trusted_fingerprint.clone(),
    );
    match tokio::time::timeout(CONNECT_TIMEOUT, attempt).await {
        Ok(outcome) => outcome,
        Err(_) => Err(Error::message(format!(
            "连接 {}:{} 超过 {} 秒没有完成",
            credentials.host,
            credentials.port,
            CONNECT_TIMEOUT.as_secs()
        ))),
    }
}

async fn connect_ssh(
    host: &str,
    port: u16,
    username: &str,
    secret: &str,
    key_path: Option<&str>,
    trusted_fingerprint: Option<String>,
) -> Result<client::Handle<AcceptKey>> {
    let presented = Arc::new(Mutex::new(None));
    let handler = AcceptKey {
        trusted: trusted_fingerprint,
        presented: Arc::clone(&presented),
        host: host.to_string(),
        port,
    };
    let mut config = client::Config::default();
    config.nodelay = true;
    config.keepalive_interval = Some(std::time::Duration::from_secs(10));
    config.keepalive_max = 2;
    let mut handle = match client::connect(Arc::new(config), (host, port), handler).await {
        Ok(handle) => handle,
        Err(err) => {
            if let Some(info) = presented.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                return Err(Error::HostKeyUntrusted(info));
            }
            return Err(Error::Connection(err.to_string()));
        }
    };
    let auth = if let Some(path) = key_path {
        let key = load_key(path, secret)?;
        handle
            .authenticate_publickey(username, key)
            .await
            .map_err(|err| Error::Connection(err.to_string()))?
    } else {
        handle
            .authenticate_password(username, secret)
            .await
            .map_err(|err| Error::Connection(err.to_string()))?
    };
    if !matches!(auth, client::AuthResult::Success) {
        return Err(Error::Auth);
    }
    Ok(handle)
}

fn load_key(path: &str, passphrase: &str) -> Result<PrivateKeyWithHashAlg> {
    let passphrase = if passphrase.is_empty() {
        None
    } else {
        Some(passphrase)
    };
    let key = russh::keys::load_secret_key(path, passphrase).map_err(|err| Error::message(err.to_string()))?;
    Ok(PrivateKeyWithHashAlg::new(Arc::new(key), None))
}

struct AcceptKey {
    trusted: Option<String>,
    presented: Arc<Mutex<Option<HostKeyInfo>>>,
    host: String,
    port: u16,
}

impl Handler for AcceptKey {
    type Error = SshFail;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let info = describe_key(&self.host, self.port, server_public_key);
        if self.trusted.as_ref() == Some(&info.fingerprint) {
            return Ok(true);
        }
        *self.presented.lock().unwrap_or_else(|err| err.into_inner()) = Some(info);
        Ok(false)
    }
}

#[derive(Debug)]
struct SshFail(String);

impl fmt::Display for SshFail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<russh::Error> for SshFail {
    fn from(value: russh::Error) -> Self {
        Self(value.to_string())
    }
}

fn describe_key(host: &str, port: u16, key: &PublicKeyOrCertificate) -> HostKeyInfo {
    let public = match key {
        PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
        PublicKeyOrCertificate::Certificate(cert) => cert.public_key().clone().into(),
    };
    HostKeyInfo {
        host: host.to_string(),
        port,
        key_type: public.algorithm().to_string(),
        fingerprint: public.fingerprint(HashAlg::Sha256).to_string(),
        public_key: public.to_openssh().unwrap_or_default(),
    }
}

fn adaptive_error(err: xsftp_sftp::Error) -> Error {
    if err.is_connection_error() {
        return Error::Connection(err.to_string());
    }
    match err {
        xsftp_sftp::Error::Cancelled => Error::Cancelled,
        xsftp_sftp::Error::Io(error) => Error::Io(error),
        other => Error::message(other.to_string()),
    }
}

fn map_missing(err: xsftp_sftp::Error, path: &str) -> Error {
    if err.is_not_found() {
        Error::NotFound(path.to_string())
    } else if err.is_permission_denied() {
        Error::Io(std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("{path}: {err}")))
    } else {
        adaptive_error(err)
    }
}

fn system_time_string(time: std::time::SystemTime) -> Option<String> {
    let secs = time.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs() as i64;
    Some(
        chrono::DateTime::<chrono::Utc>::from_timestamp(secs, 0)?
            .format("%Y-%m-%d %H:%M")
            .to_string(),
    )
}
