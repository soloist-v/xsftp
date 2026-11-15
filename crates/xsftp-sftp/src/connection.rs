use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use russh_sftp::client::RawSftpSession;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::sync::CancellationToken;

use crate::Error;

pub(crate) struct State {
    pub(crate) healthy: AtomicBool,
    pub(crate) active: AtomicUsize,
    stop: CancellationToken,
    io_gate: Mutex<()>,
}

impl State {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            healthy: AtomicBool::new(true),
            active: AtomicUsize::new(0),
            stop: CancellationToken::new(),
            io_gate: Mutex::new(()),
        })
    }

    pub(crate) fn retire(&self) {
        let _gate = self
            .io_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.retire_locked();
    }

    fn retire_locked(&self) {
        self.healthy.store(false, Ordering::Release);
        self.stop.cancel();
    }
}

/// Closing a session must interrupt queued protocol I/O, rather than put a
/// shutdown marker behind all queued file data. Dropping the underlying SSH
/// channel stream then closes that channel without affecting other channels.
pub(crate) struct Transport<S> {
    inner: S,
    state: Arc<State>,
    read_cancel: Pin<Box<dyn Future<Output = ()> + Send + Sync>>,
    write_cancel: Pin<Box<dyn Future<Output = ()> + Send + Sync>>,
}

impl<S> Transport<S> {
    pub(crate) fn new(inner: S, state: Arc<State>) -> Self {
        Self {
            inner,
            read_cancel: Box::pin(state.stop.clone().cancelled_owned()),
            write_cancel: Box::pin(state.stop.clone().cancelled_owned()),
            state,
        }
    }
}

fn retired() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "SFTP channel retired")
}

impl<S: AsyncRead + Unpin> AsyncRead for Transport<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let _gate = this
            .state
            .io_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if this.read_cancel.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(retired()));
        }
        let before = buf.filled().len();
        let has_room = buf.remaining() > 0;
        let result = Pin::new(&mut this.inner).poll_read(cx, buf);
        if matches!(&result, Poll::Ready(Err(_)))
            || (has_room && matches!(&result, Poll::Ready(Ok(()))) && buf.filled().len() == before)
        {
            this.state.retire_locked();
        }
        result
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Transport<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let _gate = this
            .state
            .io_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if this.write_cancel.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(retired()));
        }
        let result = Pin::new(&mut this.inner).poll_write(cx, buf);
        if matches!(&result, Poll::Ready(Err(_)))
            || (!buf.is_empty() && matches!(&result, Poll::Ready(Ok(0))))
        {
            this.state.retire_locked();
        }
        result
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let _gate = this
            .state
            .io_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if this.write_cancel.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(retired()));
        }
        let result = Pin::new(&mut this.inner).poll_flush(cx);
        if matches!(&result, Poll::Ready(Err(_))) {
            this.state.retire_locked();
        }
        result
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

pub(crate) struct FileGuard {
    pub(crate) raw: Arc<RawSftpSession>,
    pub(crate) state: Arc<State>,
    pub(crate) handle: String,
    closed: bool,
}

impl FileGuard {
    pub(crate) fn preparing(raw: Arc<RawSftpSession>, state: Arc<State>) -> Result<Self, Error> {
        if !state.healthy.load(Ordering::Acquire) {
            return Err(Error::Retired);
        }
        state.active.fetch_add(1, Ordering::AcqRel);
        Ok(Self {
            raw,
            state,
            handle: String::new(),
            closed: false,
        })
    }

    pub(crate) async fn close(&mut self) -> Result<(), Error> {
        if !self.closed {
            self.raw.close(&self.handle).await?;
            self.closed = true;
            self.state.active.fetch_sub(1, Ordering::AcqRel);
        }
        Ok(())
    }

    pub(crate) fn retire(&self) {
        self.state.retire();
    }
}

impl Drop for FileGuard {
    fn drop(&mut self) {
        if !self.closed {
            self.state.retire();
            self.state.active.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn remote_eof_retires_the_connection_and_rejects_further_writes() {
        let (client, server) = tokio::io::duplex(64);
        let state = State::new();
        let mut transport = Transport::new(client, Arc::clone(&state));
        drop(server);
        assert_eq!(transport.read(&mut [0u8; 1]).await.unwrap(), 0);
        assert!(!state.healthy.load(Ordering::Acquire));
        assert_eq!(
            transport.write_all(b"request").await.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
    }

    #[tokio::test]
    async fn an_empty_read_does_not_mistake_a_healthy_connection_for_eof() {
        let (client, mut server) = tokio::io::duplex(64);
        let state = State::new();
        let mut transport = Transport::new(client, Arc::clone(&state));
        server.write_all(b"x").await.unwrap();
        assert_eq!(transport.read(&mut []).await.unwrap(), 0);
        assert!(state.healthy.load(Ordering::Acquire));
        let mut byte = [0];
        transport.read_exact(&mut byte).await.unwrap();
        assert_eq!(byte, *b"x");
    }
}
