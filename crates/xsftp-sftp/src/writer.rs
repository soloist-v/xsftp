use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh_sftp::protocol::OpenFlags;
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::connection::FileGuard;
use crate::control::Controller;
use crate::{
    Error, FileAttributes, Progress, Sample, Session, TransferOptions, UploadReport,
    MAX_PACKET_SIZE, WRITE_OVERHEAD,
};

#[derive(Clone, Copy, Debug)]
pub enum WriteMode {
    CreateNew,
    /// With `discard_tail`, truncate bytes beyond the confirmed offset before
    /// resuming. Without it, require the exact remote length, preserving the
    /// stricter standalone upload API. The caller authorizes this checkpoint.
    Resume {
        offset: u64,
        discard_tail: bool,
    },
    /// A bounded partial write; preserve the rest of an existing file.
    At(u64),
    Truncate,
}

#[derive(Default)]
struct Confirmed {
    offset: AtomicU64,
    out_of_order: Mutex<BTreeMap<u64, u64>>,
}

impl Confirmed {
    fn acknowledge(&self, offset: u64, length: u64) {
        let mut ready = self
            .out_of_order
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        ready.insert(offset, length);
        let mut committed = self.offset.load(Ordering::Relaxed);
        while let Some(length) = ready.remove(&committed) {
            committed += length;
        }
        self.offset.store(committed, Ordering::Release);
    }
}

struct Ack {
    latency: Duration,
}

/// A single remote handle and one bounded adaptive request window. Requests
/// progress independently while the caller is reading the next source chunk.
pub struct Writer {
    guard: FileGuard,
    options: TransferOptions,
    controller: Controller,
    pending: JoinSet<Result<Ack, Error>>,
    confirmed: Arc<Confirmed>,
    start: u64,
    next: u64,
    initial_size: u64,
    exact_size: bool,
    block_size: usize,
    staging: Vec<u8>,
    started: Instant,
    requests: u64,
    peak_bytes: u64,
    min_latency: Duration,
    latency_sum: Duration,
    max_latency: Duration,
    finished: bool,
}

impl Writer {
    pub(crate) async fn open(
        session: &Session,
        path: &str,
        mode: WriteMode,
        options: TransferOptions,
    ) -> Result<Self, Error> {
        options.validate()?;
        let started = Instant::now();
        let mut guard = session.file_guard()?;
        let flags = match mode {
            WriteMode::CreateNew => OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
            WriteMode::Resume {
                offset,
                discard_tail,
            } => {
                if offset == 0 && discard_tail {
                    OpenFlags::WRITE | OpenFlags::CREATE
                } else {
                    OpenFlags::WRITE
                }
            }
            WriteMode::At(_) => OpenFlags::WRITE | OpenFlags::CREATE,
            WriteMode::Truncate => OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE,
        };
        guard.handle = guard
            .raw
            .open(path, flags, FileAttributes::empty())
            .await?
            .handle;
        let initial_size = if matches!(mode, WriteMode::CreateNew | WriteMode::Truncate) {
            0
        } else {
            guard
                .raw
                .fstat(&guard.handle)
                .await?
                .attrs
                .size
                .ok_or(Error::MissingSize)?
        };
        let start = match mode {
            WriteMode::Resume {
                offset,
                discard_tail,
            } => {
                if initial_size < offset || (!discard_tail && initial_size != offset) {
                    return Err(Error::InvalidResume);
                }
                if discard_tail && initial_size > offset {
                    guard
                        .raw
                        .fsetstat(
                            &guard.handle,
                            FileAttributes {
                                size: Some(offset),
                                ..FileAttributes::empty()
                            },
                        )
                        .await?;
                }
                offset
            }
            WriteMode::At(offset) => offset,
            _ => 0,
        };
        let framed = session
            .limits
            .packet_len
            .unwrap_or(MAX_PACKET_SIZE as u64)
            .min(MAX_PACKET_SIZE as u64)
            .min(options.packet_size as u64) as usize;
        let payload = framed
            .checked_sub(WRITE_OVERHEAD + guard.handle.len())
            .ok_or(Error::InvalidOptions(
                "packet cannot fit the remote file handle",
            ))?;
        let block_size = payload.min(
            session
                .limits
                .write_len
                .unwrap_or(32 * 1024)
                .min(usize::MAX as u64) as usize,
        );
        if block_size == 0 {
            return Err(Error::InvalidOptions("packet cannot fit data"));
        }
        let confirmed = Arc::new(Confirmed {
            offset: AtomicU64::new(start),
            ..Confirmed::default()
        });
        Ok(Self {
            controller: Controller::new(options.window, block_size, options.max_buffered_bytes),
            guard,
            options,
            pending: JoinSet::new(),
            confirmed,
            start,
            next: start,
            initial_size,
            exact_size: !matches!(mode, WriteMode::At(_)),
            block_size,
            staging: Vec::with_capacity(block_size),
            started,
            requests: 0,
            peak_bytes: 0,
            min_latency: Duration::MAX,
            latency_sum: Duration::ZERO,
            max_latency: Duration::ZERO,
            finished: false,
        })
    }

    pub fn acknowledged(&self) -> u64 {
        self.confirmed.offset.load(Ordering::Acquire)
    }
    pub fn block_size(&self) -> usize {
        self.block_size
    }
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub fn progress(&self) -> Progress {
        let acknowledged = self.acknowledged();
        let submitted = self.next + self.staging.len() as u64;
        Progress {
            submitted,
            acknowledged,
            in_flight: self.controller.pending(),
            in_flight_bytes: self.controller.pending_bytes(),
            completed_bytes: self.controller.completed(),
            target_bytes: self.controller.budget(),
            unacked_bytes: submitted - acknowledged,
            window: self.controller.limit(),
        }
    }

    pub async fn write(&mut self, data: &[u8]) -> Result<(), Error> {
        self.write_observed(data, &mut |_| {}).await
    }

    pub(crate) async fn write_observed(
        &mut self,
        mut data: &[u8],
        observe: &mut impl FnMut(Sample),
    ) -> Result<(), Error> {
        self.ensure_live()?;
        let _demand = self.controller.demand();
        while !data.is_empty() {
            while let Some(result) = self.pending.try_join_next() {
                self.complete(result, observe)?;
            }
            // Staging is caller input, not a live request. Keep one partial
            // packet ready while the previous flight is being acknowledged.
            let room = (self.options.max_buffered_bytes as u64)
                .saturating_sub(self.progress().unacked_bytes) as usize;
            if room == 0 {
                self.controller
                    .waiting(self.controller.pending() >= self.controller.limit());
                let result = self.pending.join_next().await.ok_or(Error::UnexpectedEof)?;
                self.controller.waiting(false);
                self.complete(result, observe)?;
                continue;
            }
            let length = data
                .len()
                .min(self.block_size - self.staging.len())
                .min(room);
            self.next
                .checked_add(self.staging.len() as u64)
                .and_then(|offset| offset.checked_add(length as u64))
                .ok_or(Error::OffsetOverflow)?;
            self.staging.extend_from_slice(&data[..length]);
            data = &data[length..];
            self.peak_bytes = self.peak_bytes.max(self.progress().unacked_bytes);
            if self.staging.len() == self.block_size {
                self.submit(observe).await?;
            }
        }
        Ok(())
    }

    async fn submit(&mut self, observe: &mut impl FnMut(Sample)) -> Result<(), Error> {
        while self.controller.pending() >= self.controller.limit()
            || self
                .controller
                .pending_bytes()
                .saturating_add(self.staging.len() as u64)
                > self.controller.budget() as u64
        {
            self.controller.waiting(true);
            let result = self.pending.join_next().await.ok_or(Error::UnexpectedEof)?;
            self.controller.waiting(false);
            self.complete(result, observe)?;
        }
        if self.staging.is_empty() {
            return Ok(());
        }
        let bytes = std::mem::replace(&mut self.staging, Vec::with_capacity(self.block_size));
        let offset = self.next;
        let length = bytes.len() as u64;
        self.next = offset.checked_add(length).ok_or(Error::OffsetOverflow)?;
        let raw = Arc::clone(&self.guard.raw);
        let handle = self.guard.handle.clone();
        let confirmed = Arc::clone(&self.confirmed);
        let request = self.controller.request(length as usize);
        self.pending.spawn(async move {
            raw.write(handle, offset, bytes).await?;
            let latency = request.success(length as usize);
            confirmed.acknowledge(offset, length);
            Ok(Ack { latency })
        });
        Ok(())
    }

    fn complete(
        &mut self,
        result: Result<Result<Ack, Error>, tokio::task::JoinError>,
        observe: &mut impl FnMut(Sample),
    ) -> Result<(), Error> {
        let ack = match result.map_err(Error::from).and_then(|result| result) {
            Ok(ack) => ack,
            Err(error) => {
                self.abort();
                return Err(error);
            }
        };
        self.requests += 1;
        self.latency_sum += ack.latency;
        self.min_latency = self.min_latency.min(ack.latency);
        self.max_latency = self.max_latency.max(ack.latency);
        observe(Sample {
            progress: self.progress(),
            elapsed: self.started.elapsed(),
            request_latency: Some(ack.latency),
        });
        Ok(())
    }

    pub fn abort(&mut self) {
        self.controller.stop();
        self.guard.retire();
        self.pending.abort_all();
    }

    fn ensure_live(&self) -> Result<(), Error> {
        if self.finished || !self.guard.state.healthy.load(Ordering::Acquire) {
            return Err(Error::Retired);
        }
        Ok(())
    }

    pub async fn finish(mut self) -> Result<UploadReport, Error> {
        self.finish_observed(&mut |_| {}).await
    }

    pub(crate) async fn finish_observed(
        &mut self,
        observe: &mut impl FnMut(Sample),
    ) -> Result<UploadReport, Error> {
        self.ensure_live()?;
        self.controller.stop();
        self.submit(observe).await?;
        while let Some(result) = self.pending.join_next().await {
            self.complete(result, observe)?;
        }
        let size = self
            .guard
            .raw
            .fstat(&self.guard.handle)
            .await?
            .attrs
            .size
            .ok_or(Error::MissingSize)?;
        let minimum_size = if self.next == self.start {
            self.initial_size
        } else {
            self.initial_size.max(self.next)
        };
        if self.acknowledged() != self.next
            || (self.exact_size && size != self.next)
            || (!self.exact_size && size < minimum_size)
        {
            return Err(Error::SizeMismatch);
        }
        self.guard.close().await?;
        self.finished = true;
        Ok(UploadReport {
            progress: self.progress(),
            bytes: self.next - self.start,
            elapsed: self.started.elapsed(),
            requests: self.requests,
            block_size: self.block_size,
            peak_in_flight: self.controller.peak(),
            peak_unacked_bytes: self.peak_bytes,
            min_request_latency: if self.requests == 0 {
                Duration::ZERO
            } else {
                self.min_latency
            },
            mean_request_latency: if self.requests == 0 {
                Duration::ZERO
            } else {
                self.latency_sum.div_f64(self.requests as f64)
            },
            max_request_latency: self.max_latency,
            window_changes: self.controller.changes(),
        })
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if !self.finished {
            self.abort();
        }
    }
}
