use async_trait::async_trait;

use crate::error::Result;

/// Sequential reader positioned at the offset it was opened with.
///
/// One value owns one remote handle for the whole transfer, so the
/// implementation is free to read ahead without paying an open/close per chunk.
#[async_trait]
pub trait ByteSource: Send {
    /// Next chunk of at most `max` bytes. An empty chunk means end of file.
    async fn next_chunk(&mut self, max: usize) -> Result<Vec<u8>>;
}

/// Sequential writer positioned at the offset it was opened with.
#[async_trait]
pub trait ByteSink: Send {
    /// Hands `data` to the destination. May return before it is acknowledged.
    async fn put(&mut self, data: &[u8]) -> Result<()>;

    /// Absolute offset below which every byte is guaranteed to be stored on the
    /// destination. Never larger than the real acknowledged offset and never
    /// decreasing, so it is always safe to resume from.
    fn durable(&self) -> u64;

    /// Waits for every outstanding write and closes the destination.
    async fn finish(self: Box<Self>) -> Result<()>;
}
