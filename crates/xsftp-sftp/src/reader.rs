use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use russh_sftp::client::error::Error as ProtocolError;
use russh_sftp::protocol::{OpenFlags, StatusCode};
use tokio::task::JoinSet;

use crate::connection::FileGuard;
use crate::control::Controller;
use crate::{Error, FileAttributes, Progress, Session, TransferOptions, MAX_PACKET_SIZE};

struct ReadAck {
    offset: u64,
    requested: usize,
    bytes: Vec<u8>,
}

/// Adaptive read-ahead, bounded by the span of unconsumed data. Each READ's
/// completion time is measured by its own task, including while the consumer
/// is busy writing the previous chunk to another server.
pub struct Reader {
    guard: FileGuard,
    controller: Controller,
    options: TransferOptions,
    pending: JoinSet<Result<ReadAck, Error>>,
    ready: BTreeMap<u64, Vec<u8>>,
    retry: VecDeque<(u64, usize)>,
    next_request: u64,
    delivered: u64,
    end: u64,
    source_size: u64,
    block_size: usize,
    finished: bool,
}

impl Reader {
    pub(crate) async fn open(
        session: &Session,
        path: &str,
        start: u64,
        length: Option<usize>,
        options: TransferOptions,
    ) -> Result<Self, Error> {
        options.validate()?;
        let mut guard = session.file_guard()?;
        guard.handle = guard
            .raw
            .open(path, OpenFlags::READ, FileAttributes::empty())
            .await?
            .handle;
        let source_size = guard
            .raw
            .fstat(&guard.handle)
            .await?
            .attrs
            .size
            .ok_or(Error::MissingSize)?;
        if start > source_size && length.is_none() {
            return Err(Error::InvalidResume);
        }
        let end = match length {
            Some(length) => start
                .checked_add(length as u64)
                .ok_or(Error::OffsetOverflow)?
                .min(source_size)
                .max(start),
            None => source_size,
        };
        let packet_limit = session
            .limits
            .packet_len
            .unwrap_or(MAX_PACKET_SIZE as u64)
            .min(MAX_PACKET_SIZE as u64)
            .min(options.packet_size as u64);
        let available = packet_limit
            .checked_sub(13)
            .ok_or(Error::InvalidOptions("packet cannot fit READ data"))?;
        let block_size = available
            .min(session.limits.read_len.unwrap_or(32 * 1024))
            .min(u32::MAX as u64) as usize;
        if block_size == 0 {
            return Err(Error::InvalidOptions("server read limit is zero"));
        }
        Ok(Self {
            guard,
            controller: Controller::new(options.window, block_size, options.max_buffered_bytes),
            options,
            pending: JoinSet::new(),
            ready: BTreeMap::new(),
            retry: VecDeque::new(),
            next_request: start,
            delivered: start,
            end,
            source_size,
            block_size,
            finished: false,
        })
    }

    pub fn total_len(&self) -> u64 {
        self.source_size
    }
    pub fn peak_in_flight(&self) -> usize {
        self.controller.peak()
    }
    pub fn window_changes(&self) -> usize {
        self.controller.changes()
    }
    pub fn progress(&self) -> Progress {
        Progress {
            submitted: self.next_request,
            acknowledged: self.delivered,
            in_flight: self.controller.pending(),
            in_flight_bytes: self.controller.pending_bytes(),
            completed_bytes: self.controller.completed(),
            target_bytes: self.controller.budget(),
            unacked_bytes: self.next_request - self.delivered,
            window: self.controller.limit(),
        }
    }

    fn fill(&mut self) {
        while self.controller.pending() < self.controller.limit() {
            let (offset, length) = if let Some(range) = self.retry.pop_front() {
                range
            } else if self.next_request < self.end {
                let length = (self.end - self.next_request).min(self.block_size as u64) as usize;
                if self.next_request - self.delivered + length as u64
                    > self
                        .controller
                        .budget()
                        .min(self.options.max_buffered_bytes) as u64
                {
                    break;
                }
                let offset = self.next_request;
                self.next_request += length as u64;
                (offset, length)
            } else {
                break;
            };
            let raw = Arc::clone(&self.guard.raw);
            let handle = self.guard.handle.clone();
            let request = self.controller.request(length);
            self.pending.spawn(async move {
                let bytes = match raw.read(handle, offset, length as u32).await {
                    Ok(data) => data.data,
                    Err(ProtocolError::Status(status)) if status.status_code == StatusCode::Eof => {
                        return Err(Error::UnexpectedEof)
                    }
                    Err(error) => return Err(error.into()),
                };
                if bytes.is_empty() {
                    return Err(Error::UnexpectedEof);
                }
                if bytes.len() > length {
                    return Err(Error::InvalidRead);
                }
                request.success(bytes.len());
                Ok(ReadAck {
                    offset,
                    requested: length,
                    bytes,
                })
            });
        }
        let more = self.next_request < self.end || !self.retry.is_empty();
        self.controller
            .waiting(more && self.controller.pending() >= self.controller.limit());
        if !more {
            self.controller.stop();
        }
    }

    fn complete(
        &mut self,
        result: Result<Result<ReadAck, Error>, tokio::task::JoinError>,
    ) -> Result<(), Error> {
        let ack = result??;
        if ack.bytes.len() < ack.requested {
            self.retry.push_front((
                ack.offset + ack.bytes.len() as u64,
                ack.requested - ack.bytes.len(),
            ));
        }
        self.ready.insert(ack.offset, ack.bytes);
        Ok(())
    }

    pub async fn read_chunk(&mut self, max: usize) -> Result<Vec<u8>, Error> {
        let _demand = self.controller.demand();
        let result = self.read_inner(max).await;
        if result.is_err() {
            self.controller.stop();
            self.guard.retire();
            self.pending.abort_all();
        }
        result
    }

    async fn read_inner(&mut self, max: usize) -> Result<Vec<u8>, Error> {
        if max == 0 {
            return Err(Error::InvalidOptions("read size must be positive"));
        }
        if self.finished {
            return Ok(Vec::new());
        }
        if !self.guard.state.healthy.load(Ordering::Acquire) {
            return Err(Error::Retired);
        }
        if self.delivered == self.end {
            self.finish().await?;
            return Ok(Vec::new());
        }
        loop {
            while let Some(result) = self.pending.try_join_next() {
                self.complete(result)?;
            }
            self.fill();
            if self.ready.contains_key(&self.delivered) {
                break;
            }
            let result = self.pending.join_next().await.ok_or(Error::UnexpectedEof)?;
            self.complete(result)?;
        }
        // Determine the contiguous result before changing the cursor. No bytes
        // are consumed across an await, so cancelling a read cannot skip data.
        let mut available = 0;
        let mut cursor = self.delivered;
        while let Some(bytes) = self.ready.get(&cursor) {
            let length = bytes.len().min(max - available);
            available += length;
            cursor += length as u64;
            if available == max {
                break;
            }
        }
        if cursor == self.end {
            self.finish().await?;
        }
        let mut output = Vec::with_capacity(available);
        while output.len() < available {
            let mut bytes = self
                .ready
                .remove(&self.delivered)
                .ok_or(Error::InvalidRead)?;
            let take = bytes.len().min(available - output.len());
            let remainder = bytes.split_off(take);
            output.extend_from_slice(&bytes);
            self.delivered += take as u64;
            if !remainder.is_empty() {
                self.ready.insert(self.delivered, remainder);
            }
        }
        if !self.finished {
            self.fill();
        }
        Ok(output)
    }

    pub async fn finish(&mut self) -> Result<(), Error> {
        self.controller.stop();
        if self.finished {
            return Ok(());
        }
        self.pending.abort_all();
        while self.pending.join_next().await.is_some() {}
        let size = self
            .guard
            .raw
            .fstat(&self.guard.handle)
            .await?
            .attrs
            .size
            .ok_or(Error::MissingSize)?;
        if size != self.source_size {
            return Err(Error::SourceChanged);
        }
        self.guard.close().await?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        if !self.finished {
            self.guard.retire();
            self.pending.abort_all();
        }
    }
}
