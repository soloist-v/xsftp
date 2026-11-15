//! Adaptive SFTP file I/O over a caller-owned transport. Uploads, downloads and
//! streaming relays share bounded request schedulers. SSH stays outside here.

mod client;
mod connection;
mod control;
mod reader;
mod writer;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use russh_sftp::client::{rawsession::Limits, Config, RawSftpSession};
pub use russh_sftp::protocol;
pub use russh_sftp::protocol::FileAttributes;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio_util::sync::CancellationToken;

pub use client::DirEntry;
pub use reader::Reader;
pub use writer::{WriteMode, Writer};

pub const DEFAULT_PACKET_SIZE: usize = 64 * 1024;
const MAX_PACKET_SIZE: u32 = 256 * 1024;
const WRITE_OVERHEAD: usize = 25;

#[derive(Clone, Copy, Debug)]
pub enum Window {
    Fixed(usize),
    Adaptive {
        initial: usize,
        min: usize,
        max: usize,
    },
}

impl Window {
    fn initial(self) -> usize {
        match self {
            Self::Fixed(limit) => limit,
            Self::Adaptive { initial, .. } => initial,
        }
    }

    fn maximum(self) -> usize {
        match self {
            Self::Fixed(limit) => limit,
            Self::Adaptive { max, .. } => max,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TransferOptions {
    pub window: Window,
    pub packet_size: usize,
    /// Unconfirmed write span or unconsumed read span, including buffered data.
    pub max_buffered_bytes: usize,
}

impl Default for TransferOptions {
    fn default() -> Self {
        Self {
            window: Window::Adaptive {
                initial: 16,
                min: 4,
                max: 128,
            },
            packet_size: DEFAULT_PACKET_SIZE,
            max_buffered_bytes: 8 * 1024 * 1024,
        }
    }
}

impl TransferOptions {
    fn validate(&self) -> Result<(), Error> {
        match self.window {
            Window::Fixed(0) => return Err(Error::InvalidOptions("window must be positive")),
            Window::Adaptive { initial, min, max }
                if min == 0 || initial < min || initial > max =>
            {
                return Err(Error::InvalidOptions("expected 1 <= min <= initial <= max"));
            }
            _ => {}
        }
        if self.window.maximum() > 1024 {
            return Err(Error::InvalidOptions("window cannot exceed 1024 requests"));
        }
        if self.packet_size <= WRITE_OVERHEAD || self.packet_size > MAX_PACKET_SIZE as usize {
            return Err(Error::InvalidOptions(
                "packet size must fit a header and be at most 256 KiB",
            ));
        }
        if self.max_buffered_bytes < self.packet_size || self.max_buffered_bytes > 64 * 1024 * 1024
        {
            return Err(Error::InvalidOptions(
                "buffer budget must fit a packet and be at most 64 MiB",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Destination {
    /// Atomically refuses an existing path. Never silently truncates a file.
    CreateNew,
    /// Caller must position the input at this offset and verify the destination
    /// belongs to the same source. Remote length must equal the resume offset.
    Resume(u64),
}

#[derive(Clone, Debug)]
pub struct UploadOptions {
    pub window: Window,
    /// Preferred framed WRITE size, including protocol overhead and handle.
    pub packet_size: usize,
    /// Bounds the span from the first unacknowledged byte to the last submitted
    /// byte, including out-of-order successes waiting behind an earlier request.
    pub max_unacked_bytes: usize,
    pub destination: Destination,
}

impl Default for UploadOptions {
    fn default() -> Self {
        Self {
            window: TransferOptions::default().window,
            packet_size: DEFAULT_PACKET_SIZE,
            max_unacked_bytes: 8 * 1024 * 1024,
            destination: Destination::CreateNew,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    /// Absolute offset of the next byte to submit.
    pub submitted: u64,
    /// Absolute contiguous checkpoint: consumed output for reads, successful
    /// WRITE replies for writes. WRITE acceptance does not imply fsync.
    pub acknowledged: u64,
    /// Live requests only; completed tasks waiting to be collected are excluded.
    pub in_flight: usize,
    pub in_flight_bytes: u64,
    /// Successful response bytes, counted at completion independently of holes
    /// in the contiguous checkpoint. Relative to this handle's starting offset.
    pub completed_bytes: u64,
    /// Adaptive byte-window target; fixed mode retains the configured budget.
    pub target_bytes: usize,
    pub unacked_bytes: u64,
    pub window: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub progress: Progress,
    pub elapsed: Duration,
    pub request_latency: Option<Duration>,
}

#[derive(Clone, Debug)]
pub struct UploadReport {
    pub progress: Progress,
    pub bytes: u64,
    pub elapsed: Duration,
    pub requests: u64,
    pub block_size: usize,
    pub peak_in_flight: usize,
    pub peak_unacked_bytes: u64,
    pub min_request_latency: Duration,
    pub mean_request_latency: Duration,
    pub max_request_latency: Duration,
    pub window_changes: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Protocol(#[from] russh_sftp::client::error::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("invalid transfer options: {0}")]
    InvalidOptions(&'static str),
    #[error("transfer cancelled")]
    Cancelled,
    #[error("only SFTP version 3 is supported")]
    UnsupportedVersion,
    #[error("destination length differs from the resume offset")]
    InvalidResume,
    #[error("destination length differs from the completed upload")]
    SizeMismatch,
    #[error("file offset overflow")]
    OffsetOverflow,
    #[error("SFTP channel retired; reconnect before retrying")]
    Retired,
    #[error("the server did not provide a file size")]
    MissingSize,
    #[error("unexpected end of SFTP file")]
    UnexpectedEof,
    #[error("invalid SFTP read response")]
    InvalidRead,
    #[error("source file size changed during the read")]
    SourceChanged,
    #[error("the server does not support atomic file replacement")]
    AtomicReplaceUnsupported,
    #[error("SFTP worker: {0}")]
    Worker(#[from] tokio::task::JoinError),
}

impl Error {
    pub fn is_connection_error(&self) -> bool {
        use russh_sftp::client::error::Error as ProtocolError;
        matches!(self, Self::Retired | Self::Protocol(ProtocolError::IO(_) |
            ProtocolError::Timeout | ProtocolError::UnexpectedBehavior(_) | ProtocolError::UnexpectedPacket))
            || matches!(self, Self::Io(err) if matches!(err.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::UnexpectedEof |
                std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::NotConnected |
                std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::ConnectionReset))
    }

    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::Protocol(russh_sftp::client::error::Error::Status(status))
            if status.status_code == russh_sftp::protocol::StatusCode::NoSuchFile)
            || matches!(self, Self::Io(error) if error.kind() == std::io::ErrorKind::NotFound)
    }

    pub fn is_permission_denied(&self) -> bool {
        matches!(self, Self::Protocol(russh_sftp::client::error::Error::Status(status))
            if status.status_code == russh_sftp::protocol::StatusCode::PermissionDenied)
            || matches!(self, Self::Io(error) if error.kind() == std::io::ErrorKind::PermissionDenied)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{error} (confirmed offset: {progress_offset})", progress_offset = .progress.acknowledged)]
pub struct UploadError {
    #[source]
    pub error: Error,
    pub progress: Progress,
}

/// One SFTP channel, shared by metadata operations and owned file handles.
/// A failed or dropped transfer retires its channel and prevents pool reuse.
pub struct Session {
    raw: Arc<RawSftpSession>,
    limits: Limits,
    state: Arc<connection::State>,
    atomic_replace: bool,
}

impl Session {
    pub async fn new<S>(stream: S, request_timeout: Duration) -> Result<Self, Error>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let state = connection::State::new();
        let stream = connection::Transport::new(stream, Arc::clone(&state));
        let config = Config {
            max_packet_len: MAX_PACKET_SIZE,
            request_timeout_secs: request_timeout.as_secs().max(1),
            ..Config::default()
        };
        let mut raw = RawSftpSession::new_with_config(stream, config);
        let version = raw.init().await?;
        if version.version != 3 {
            return Err(Error::UnsupportedVersion);
        }
        let limits = if version
            .extensions
            .get("limits@openssh.com")
            .is_some_and(|version| version == "1")
        {
            raw.limits().await?.into()
        } else {
            Limits::default()
        };
        raw.set_limits(limits);
        let atomic_replace = version.extensions.get("posix-rename@openssh.com")
            .is_some_and(|version| version == "1");
        Ok(Self {
            raw: Arc::new(raw),
            limits,
            state,
            atomic_replace,
        })
    }

    fn ensure_live(&self) -> Result<(), Error> {
        if !self.state.healthy.load(Ordering::Acquire) {
            return Err(Error::Retired);
        }
        Ok(())
    }

    fn protocol_error(&self, error: russh_sftp::client::error::Error) -> Error {
        let error = Error::Protocol(error);
        if error.is_connection_error() {
            self.state.retire();
        }
        error
    }

    fn file_guard(&self) -> Result<connection::FileGuard, Error> {
        connection::FileGuard::preparing(Arc::clone(&self.raw), Arc::clone(&self.state))
    }

    pub fn is_idle(&self) -> bool {
        self.state.healthy.load(Ordering::Acquire) && self.state.active.load(Ordering::Acquire) == 0
    }

    pub fn is_healthy(&self) -> bool {
        self.state.healthy.load(Ordering::Acquire)
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub async fn remove(&self, path: &str) -> Result<(), Error> {
        self.ensure_live()?;
        self.raw.remove(path).await?;
        Ok(())
    }

    pub fn close(&self) -> Result<(), Error> {
        self.state.retire();
        self.raw.close_session()?;
        Ok(())
    }

    /// Convenience upload API using the same Writer as streaming application
    /// transfers. Fixed windows remain available for comparison experiments.
    pub async fn upload<R, F>(
        &mut self,
        path: &str,
        source: &mut R,
        options: &UploadOptions,
        cancel: &CancellationToken,
        mut observe: F,
    ) -> Result<UploadReport, UploadError>
    where
        R: AsyncRead + Unpin + Send,
        F: FnMut(Sample),
    {
        let (start, mode) = match options.destination {
            Destination::CreateNew => (0, WriteMode::CreateNew),
            Destination::Resume(offset) => (
                offset,
                WriteMode::Resume {
                    offset,
                    discard_tail: false,
                },
            ),
        };
        let initial = Progress {
            submitted: start,
            acknowledged: start,
            window: options.window.initial(),
            ..Progress::default()
        };
        let settings = TransferOptions {
            window: options.window,
            packet_size: options.packet_size,
            max_buffered_bytes: options.max_unacked_bytes,
        };
        let opened = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = self.open_writer_with(path, mode, settings) => result,
        };
        let mut writer = opened.map_err(|error| UploadError {
            error,
            progress: initial,
        })?;
        observe(Sample {
            progress: writer.progress(),
            elapsed: Duration::ZERO,
            request_latency: None,
        });
        let mut buffer = vec![0; writer.block_size()];
        loop {
            let read = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Error::Cancelled),
                result = source.read(&mut buffer) => result.map_err(Error::from),
            };
            let outcome = match read {
                Ok(0) => break,
                Ok(length) => tokio::select! {
                    biased;
                    _ = cancel.cancelled() => Err(Error::Cancelled),
                    result = writer.write_observed(&buffer[..length], &mut observe) => result,
                },
                Err(error) => Err(error),
            };
            if let Err(error) = outcome {
                writer.abort();
                let progress = writer.progress();
                observe(Sample {
                    progress,
                    elapsed: writer.elapsed(),
                    request_latency: None,
                });
                return Err(UploadError { error, progress });
            }
        }
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = writer.finish_observed(&mut observe) => result,
        };
        match outcome {
            Ok(report) => Ok(report),
            Err(error) => {
                writer.abort();
                let progress = writer.progress();
                observe(Sample {
                    progress,
                    elapsed: writer.elapsed(),
                    request_latency: None,
                });
                Err(UploadError { error, progress })
            }
        }
    }
}
