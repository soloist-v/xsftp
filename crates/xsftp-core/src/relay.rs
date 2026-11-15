use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio_util::sync::CancellationToken;

use crate::error::{Error, Result};
use crate::fs::stream::{ByteSink, ByteSource};

/// Bytes moved per iteration. Memory in flight per transfer is bounded by this
/// plus the read-ahead and write windows owned by the two endpoints.
pub const RELAY_CHUNK: usize = 1024 * 1024;

/// Where a transfer restarts after an interruption.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumePlan {
    /// Continue at this offset, keeping what the destination already holds.
    Continue(u64),
    /// Throw the destination content away and copy from the beginning.
    Restart,
}

/// Decides whether a recorded offset can still be trusted.
///
/// * `recorded` – durable offset stored with the task.
/// * `recorded_total` – source size stored with the task.
/// * `total` – source size right now (0 = unknown).
/// * `dest_size` – destination size right now, if the destination exists.
pub fn plan_resume(
    recorded: u64,
    recorded_total: Option<u64>,
    total: u64,
    dest_size: Option<u64>,
) -> ResumePlan {
    if recorded == 0 {
        return ResumePlan::Continue(0);
    }
    let source_changed = matches!(recorded_total, Some(old) if total > 0 && old != total);
    let beyond_source = total > 0 && recorded > total;
    let dest_short = !matches!(dest_size, Some(size) if size >= recorded);
    if source_changed || beyond_source || dest_short {
        ResumePlan::Restart
    } else {
        ResumePlan::Continue(recorded)
    }
}

async fn guarded<T>(cancel: &CancellationToken, work: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Cancelled),
        outcome = work => outcome,
    }
}

/// Chunks that may wait between reading and writing. Together with the endpoints' own
/// windows this bounds memory per transfer.
const CHUNKS_IN_FLIGHT: usize = 4;

/// Pipes `source` into `sink`, reading ahead while the previous chunk is still being
/// written, so a transfer runs at the speed of the slower side instead of the sum of
/// both (which is what reading and writing in turn costs on a high-latency link).
///
/// `read` follows the bytes taken from the source, `durable` the bytes the
/// destination has acknowledged; only the latter is safe to persist for resume.
/// Returns the final offset after the destination has acknowledged everything.
pub async fn relay(
    source: &mut dyn ByteSource,
    mut sink: Box<dyn ByteSink>,
    start: u64,
    read: &AtomicU64,
    durable: &AtomicU64,
    cancel: &CancellationToken,
) -> Result<u64> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(CHUNKS_IN_FLIGHT);
    // Owns `tx`: when the reader ends, the writer sees the end of the data.
    let reading = async move {
        let mut taken = start;
        loop {
            let chunk = guarded(cancel, source.next_chunk(RELAY_CHUNK)).await?;
            if chunk.is_empty() {
                return Ok::<(), Error>(());
            }
            taken += chunk.len() as u64;
            read.store(taken, Ordering::Relaxed);
            // The writer is gone only when it failed; its error is the one to report.
            let delivered = guarded(cancel, async { Ok(tx.send(chunk).await.is_ok()) }).await?;
            if !delivered {
                return Ok(());
            }
        }
    };
    let writing = async {
        let mut offset = start;
        while let Some(chunk) = rx.recv().await {
            guarded(cancel, sink.put(&chunk)).await?;
            offset += chunk.len() as u64;
            durable.fetch_max(sink.durable().min(offset), Ordering::Relaxed);
        }
        guarded(cancel, sink.finish()).await?;
        durable.fetch_max(offset, Ordering::Relaxed);
        Ok::<u64, Error>(offset)
    };
    // An error on either side stops the other at once.
    let ((), offset) = tokio::try_join!(reading, writing)?;
    Ok(offset)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;

    use super::*;

    struct Memory {
        data: Vec<u8>,
        pos: usize,
    }

    #[async_trait]
    impl ByteSource for Memory {
        async fn next_chunk(&mut self, max: usize) -> Result<Vec<u8>> {
            let end = (self.pos + max).min(self.data.len());
            let chunk = self.data[self.pos..end].to_vec();
            self.pos = end;
            Ok(chunk)
        }
    }

    struct Collect {
        out: Arc<Mutex<Vec<u8>>>,
        start: u64,
        lag: u64,
        finished: Arc<Mutex<bool>>,
    }

    #[async_trait]
    impl ByteSink for Collect {
        async fn put(&mut self, data: &[u8]) -> Result<()> {
            self.out.lock().unwrap().extend_from_slice(data);
            Ok(())
        }

        fn durable(&self) -> u64 {
            let queued = self.start + self.out.lock().unwrap().len() as u64;
            queued.saturating_sub(self.lag)
        }

        async fn finish(self: Box<Self>) -> Result<()> {
            *self.finished.lock().unwrap() = true;
            Ok(())
        }
    }

    #[tokio::test]
    async fn relays_everything_and_acknowledges_at_the_end() {
        let payload: Vec<u8> = (0..(RELAY_CHUNK * 2 + 17)).map(|n| (n % 251) as u8).collect();
        let mut source = Memory {
            data: payload.clone(),
            pos: 0,
        };
        let out = Arc::new(Mutex::new(Vec::new()));
        let finished = Arc::new(Mutex::new(false));
        let sink = Box::new(Collect {
            out: Arc::clone(&out),
            start: 0,
            lag: 4096,
            finished: Arc::clone(&finished),
        });
        let read = AtomicU64::new(0);
        let durable = AtomicU64::new(0);
        let end = relay(&mut source, sink, 0, &read, &durable, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(end, payload.len() as u64);
        assert_eq!(*out.lock().unwrap(), payload);
        assert_eq!(read.load(Ordering::Relaxed), payload.len() as u64);
        assert_eq!(durable.load(Ordering::Relaxed), payload.len() as u64);
        assert!(*finished.lock().unwrap());
    }

    struct CancelAfter {
        inner: Memory,
        served: usize,
        limit: usize,
        token: CancellationToken,
    }

    #[async_trait]
    impl ByteSource for CancelAfter {
        async fn next_chunk(&mut self, max: usize) -> Result<Vec<u8>> {
            if self.served == self.limit {
                self.token.cancel();
                std::future::pending::<()>().await;
            }
            self.served += 1;
            self.inner.next_chunk(max).await
        }
    }

    #[tokio::test]
    async fn interrupted_relay_reports_only_vouched_bytes() {
        let token = CancellationToken::new();
        let mut source = CancelAfter {
            inner: Memory {
                data: vec![7u8; RELAY_CHUNK * 3],
                pos: 0,
            },
            served: 0,
            limit: 2,
            token: token.clone(),
        };
        let lag = RELAY_CHUNK as u64 / 2;
        let sink = Box::new(Collect {
            out: Arc::new(Mutex::new(Vec::new())),
            start: 0,
            lag,
            finished: Arc::new(Mutex::new(false)),
        });
        let read = AtomicU64::new(0);
        let durable = AtomicU64::new(0);
        let result = relay(&mut source, sink, 0, &read, &durable, &token).await;
        assert!(matches!(result, Err(Error::Cancelled)));
        // Reading runs ahead of writing, so how much was written when the stop came is
        // not fixed; what matters is that nothing beyond what was read is ever vouched
        // for, and that the destination's lag is never counted as safe.
        let read = read.load(Ordering::Relaxed);
        let durable = durable.load(Ordering::Relaxed);
        assert_eq!(read, 2 * RELAY_CHUNK as u64);
        assert!(durable + lag <= read, "durable {durable} must trail read {read} by the sink's lag");
    }

    /// A source that counts the chunks it has handed out.
    struct Counting {
        served: Arc<std::sync::atomic::AtomicUsize>,
        remaining: usize,
    }

    #[async_trait]
    impl ByteSource for Counting {
        async fn next_chunk(&mut self, max: usize) -> Result<Vec<u8>> {
            if self.remaining == 0 {
                return Ok(Vec::new());
            }
            self.remaining -= 1;
            self.served.fetch_add(1, Ordering::SeqCst);
            Ok(vec![1u8; max])
        }
    }

    /// A sink whose writes wait until the test lets them through.
    struct Gated {
        gate: Arc<tokio::sync::Semaphore>,
        written: u64,
    }

    #[async_trait]
    impl ByteSink for Gated {
        async fn put(&mut self, data: &[u8]) -> Result<()> {
            let permit = self.gate.acquire().await.map_err(|err| Error::message(err.to_string()))?;
            permit.forget();
            self.written += data.len() as u64;
            Ok(())
        }

        fn durable(&self) -> u64 {
            self.written
        }

        async fn finish(self: Box<Self>) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn reading_runs_ahead_while_the_destination_is_slow() {
        let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let total_chunks = 3;
        let worker = tokio::spawn({
            let served = Arc::clone(&served);
            let gate = Arc::clone(&gate);
            async move {
                let mut source = Counting { served, remaining: total_chunks };
                let sink = Box::new(Gated { gate, written: 0 });
                let read = AtomicU64::new(0);
                let durable = AtomicU64::new(0);
                relay(&mut source, sink, 0, &read, &durable, &CancellationToken::new()).await
            }
        });
        // The first write is blocked, yet the source is drained into the buffer.
        let started = std::time::Instant::now();
        while served.load(Ordering::SeqCst) < total_chunks {
            assert!(started.elapsed() < std::time::Duration::from_secs(5), "the reader never got ahead");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        gate.add_permits(total_chunks);
        let end = worker.await.expect("join").expect("relay");
        assert_eq!(end, (total_chunks * RELAY_CHUNK) as u64);
    }

    #[tokio::test]
    async fn a_failing_destination_stops_the_reader_and_reports_its_error() {
        struct Broken;

        #[async_trait]
        impl ByteSink for Broken {
            async fn put(&mut self, _data: &[u8]) -> Result<()> {
                Err(Error::message("disk full"))
            }

            fn durable(&self) -> u64 {
                0
            }

            async fn finish(self: Box<Self>) -> Result<()> {
                Ok(())
            }
        }

        let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut source = Counting { served: Arc::clone(&served), remaining: 1000 };
        let read = AtomicU64::new(0);
        let durable = AtomicU64::new(0);
        let result = relay(&mut source, Box::new(Broken), 0, &read, &durable, &CancellationToken::new()).await;
        assert!(matches!(result, Err(ref err) if err.to_string().contains("disk full")), "{result:?}");
        assert!(served.load(Ordering::SeqCst) < 1000, "the reader kept going after the writer failed");
    }

    #[tokio::test]
    async fn cancellation_stops_the_relay() {
        let mut source = Memory {
            data: vec![1u8; RELAY_CHUNK],
            pos: 0,
        };
        let sink = Box::new(Collect {
            out: Arc::new(Mutex::new(Vec::new())),
            start: 0,
            lag: 0,
            finished: Arc::new(Mutex::new(false)),
        });
        let token = CancellationToken::new();
        token.cancel();
        let read = AtomicU64::new(0);
        let durable = AtomicU64::new(0);
        let result = relay(&mut source, sink, 0, &read, &durable, &token).await;
        assert!(matches!(result, Err(Error::Cancelled)));
        assert_eq!(durable.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn resume_plan_trusts_only_consistent_state() {
        use ResumePlan::*;
        assert_eq!(plan_resume(0, None, 100, None), Continue(0));
        assert_eq!(plan_resume(40, Some(100), 100, Some(40)), Continue(40));
        assert_eq!(plan_resume(40, Some(100), 100, Some(90)), Continue(40));
        assert_eq!(plan_resume(40, Some(100), 100, Some(39)), Restart);
        assert_eq!(plan_resume(40, Some(100), 100, None), Restart);
        assert_eq!(plan_resume(40, Some(100), 120, Some(60)), Restart);
        assert_eq!(plan_resume(40, None, 100, Some(60)), Continue(40));
        assert_eq!(plan_resume(140, Some(100), 100, Some(200)), Restart);
        assert_eq!(plan_resume(40, Some(100), 0, Some(60)), Continue(40));
    }
}
