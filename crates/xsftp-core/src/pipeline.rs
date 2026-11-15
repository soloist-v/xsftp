use std::collections::BTreeMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::stream::{FuturesUnordered, StreamExt};
use tokio_util::sync::CancellationToken;

use crate::cache::{ByteCache, CHUNK};
use crate::error::{Error, Result};

pub async fn pull_ordered(
    start: u64,
    total: u64,
    window: usize,
    cache: &ByteCache,
    cancel: &CancellationToken,
    read_at: Arc<dyn Fn(u64, usize) -> BoxFuture<'static, Result<Vec<u8>>> + Send + Sync>,
) -> Result<u64> {
    if start >= total {
        cache.commit_cached(start);
        cache.mark_pull_done();
        return Ok(start);
    }
    let window = window.max(1);
    let mut next_req = start;
    let mut next_commit = start;
    let mut stop_at = total;
    let mut pending: FuturesUnordered<BoxFuture<'static, Result<(u64, Vec<u8>, usize)>>> =
        FuturesUnordered::new();
    let mut buffered: BTreeMap<u64, Vec<u8>> = BTreeMap::new();

    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        while pending.len() < window && next_req < stop_at {
            let off = next_req;
            let len = usize::try_from(stop_at - off).unwrap_or(usize::MAX).min(CHUNK);
            let read_at = Arc::clone(&read_at);
            pending.push(Box::pin(async move {
                let data = read_at(off, len).await?;
                Ok((off, data, len))
            }));
            next_req += len as u64;
        }

        if pending.is_empty() {
            break;
        }
        let (off, data, requested) = match pending.next().await {
            Some(item) => item?,
            None => break,
        };
        if data.len() < requested {
            stop_at = off + data.len() as u64;
        }
        buffered.insert(off, data);
        while let Some(data) = buffered.remove(&next_commit) {
            if !data.is_empty() {
                cache.write_at(next_commit, &data).await?;
                next_commit += data.len() as u64;
                cache.commit_cached(next_commit);
            }
        }
        if next_commit >= stop_at && buffered.is_empty() {
            break;
        }
    }

    while let Some(data) = buffered.remove(&next_commit) {
        if !data.is_empty() {
            cache.write_at(next_commit, &data).await?;
            next_commit += data.len() as u64;
            cache.commit_cached(next_commit);
        }
    }
    cache.commit_cached(next_commit);
    cache.mark_pull_done();
    Ok(next_commit)
}

pub async fn push_ordered(
    start: u64,
    window: usize,
    cache: &ByteCache,
    cancel: &CancellationToken,
    write_at: Arc<dyn Fn(u64, Vec<u8>) -> BoxFuture<'static, Result<()>> + Send + Sync>,
) -> Result<u64> {
    let window = window.max(1);
    let mut next_commit = start;
    let mut next_req = start;
    let mut pending: FuturesUnordered<BoxFuture<'static, Result<(u64, u64)>>> = FuturesUnordered::new();
    let mut done: BTreeMap<u64, u64> = BTreeMap::new();

    loop {
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let have = cache.cached();
        while pending.len() < window && next_req < have {
            let off = next_req;
            let len = usize::try_from(have - off).unwrap_or(usize::MAX).min(CHUNK);
            let bytes = cache.read_at(off, len).await?;
            let n = bytes.len() as u64;
            if n == 0 {
                break;
            }
            let write_at = Arc::clone(&write_at);
            pending.push(Box::pin(async move {
                write_at(off, bytes).await?;
                Ok((off, n))
            }));
            next_req += n;
        }

        if pending.is_empty() {
            if cache.pull_done() && next_commit >= cache.cached() {
                return Ok(next_commit);
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            continue;
        }

        let (off, n) = match pending.next().await {
            Some(item) => item?,
            None => continue,
        };
        done.insert(off, n);
        while let Some(n) = done.remove(&next_commit) {
            next_commit += n;
            cache.commit_delivered(next_commit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn relay_roundtrip_and_resume() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src_path = dir.path().join("src.bin");
        let dst_path = dir.path().join("dst.bin");
        let cache_path = dir.path().join("cache.bin");
        let payload: Vec<u8> = (0..900_000u32).map(|n| (n % 251) as u8).collect();
        tokio::fs::write(&src_path, &payload).await.expect("write src");

        let cache = ByteCache::open(&cache_path, 0, Some(payload.len() as u64))
            .await
            .expect("cache");
        let src_path_pull = src_path.clone();
        let read_at = Arc::new(move |off: u64, len: usize| {
            let src_path_pull = src_path_pull.clone();
            Box::pin(async move {
                let mut file = tokio::fs::File::open(&src_path_pull).await?;
                use tokio::io::{AsyncReadExt, AsyncSeekExt};
                file.seek(std::io::SeekFrom::Start(off)).await?;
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
            }) as BoxFuture<'static, Result<Vec<u8>>>
        });
        let total = payload.len() as u64;
        let cache_pull = Arc::clone(&cache);
        let cancel = CancellationToken::new();
        let cancel_push = cancel.clone();
        let dst_for_write = dst_path.clone();
        tokio::fs::File::create(&dst_path).await.expect("create dst");
        let write_at = Arc::new(move |off: u64, data: Vec<u8>| {
            let dst_for_write = dst_for_write.clone();
            Box::pin(async move {
                let mut file = tokio::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .open(&dst_for_write)
                    .await?;
                use tokio::io::{AsyncSeekExt, AsyncWriteExt};
                file.seek(std::io::SeekFrom::Start(off)).await?;
                file.write_all(&data).await?;
                file.flush().await?;
                Ok(())
            }) as BoxFuture<'static, Result<()>>
        });

        let pull_cache = Arc::clone(&cache_pull);
        let pull = async move {
            pull_ordered(0, total, 8, &pull_cache, &cancel, read_at).await
        };
        let push = async move { push_ordered(0, 8, &cache, &cancel_push, write_at).await };
        let (pulled, pushed) = tokio::try_join!(pull, push).expect("relay");
        assert_eq!(pulled, total);
        assert_eq!(pushed, total);
        let got = tokio::fs::read(&dst_path).await.expect("read dst");
        assert_eq!(got, payload);

        let resume_from = 100_000u64;
        let cache2 = ByteCache::open(&cache_path, resume_from, Some(payload.len() as u64))
            .await
            .expect("cache2");
        assert_eq!(cache2.cached(), resume_from);
    }
}
