use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::*;
use crate::cache::ByteCache;
use crate::relay::relay;

use super::test_wire as wire;

struct Peer {
    fs: Arc<SftpFs>,
    state: Arc<wire::State>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn peer() -> Peer {
    let (client, server) = tokio::io::duplex(1024 * 1024);
    let state = Arc::new(wire::State::default());
    let server_state = Arc::clone(&state);
    let config = wire::PeerConfig {
        network: wire::Network {
            latency: Duration::from_millis(1),
            bytes_per_second: 128 * 1024 * 1024,
        },
        ..wire::PeerConfig::default()
    };
    let server = tokio::spawn(wire::serve(server, config, server_state));
    let session = SftpSession::new(client, Duration::from_secs(5))
        .await
        .unwrap();
    Peer {
        fs: Arc::new(SftpFs::new(session)),
        state,
        server,
    }
}

#[tokio::test]
async fn the_application_relay_uses_adaptive_readers_and_writers_on_both_servers() {
    let source = peer().await;
    let target = peer().await;
    let data = wire::payload(2 * 1024 * 1024 + 29);
    source
        .state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), data.clone());
    let mut reader = source.fs.open_source("source", 0).await.unwrap();
    let writer = target.fs.open_sink("target", 0).await.unwrap();
    let read = AtomicU64::new(0);
    let written = AtomicU64::new(0);
    let count = relay(
        reader.as_mut(),
        writer,
        0,
        &read,
        &written,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(count, data.len() as u64);
    assert_eq!(read.load(Ordering::Relaxed), count);
    assert_eq!(written.load(Ordering::Relaxed), count);
    assert_eq!(target.state.files.lock().unwrap()["target"], data);
    assert!(source.fs.session.is_idle());
    assert!(target.fs.session.is_idle());
}

#[tokio::test]
async fn cached_protocol_fallbacks_use_one_adaptive_handle_and_preserve_content() {
    let source = peer().await;
    let target = peer().await;
    let data = wire::payload(1_000_019);
    source
        .state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), data.clone());
    let directory = tempfile::tempdir().unwrap();
    let cache = ByteCache::open(&directory.path().join("cache"), 0, Some(data.len() as u64))
        .await
        .unwrap();
    let cancel = CancellationToken::new();
    let (pulled, pushed) = tokio::try_join!(
        source.fs.pull_into(
            "source",
            0,
            data.len() as u64,
            Arc::clone(&cache),
            cancel.clone()
        ),
        target
            .fs
            .push_from("target", 0, Arc::clone(&cache), cancel.clone()),
    )
    .unwrap();
    assert_eq!(pulled, data.len() as u64);
    assert_eq!(pushed, pulled);
    assert_eq!(cache.delivered(), pulled);
    assert_eq!(target.state.files.lock().unwrap()["target"], data);
    assert!(source.fs.session.is_idle());
    assert!(target.fs.session.is_idle());
}

#[tokio::test]
async fn resuming_a_transfer_replaces_an_uncertain_tail_without_touching_the_prefix() {
    let source = peer().await;
    let target = peer().await;
    let data = wire::payload(500_021);
    let offset = 128_007;
    source
        .state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), data.clone());
    let mut partial = data[..offset].to_vec();
    partial.extend_from_slice(b"uncertain tail from an interrupted connection");
    target
        .state
        .files
        .lock()
        .unwrap()
        .insert("target".into(), partial);
    let mut reader = source
        .fs
        .open_source("source", offset as u64)
        .await
        .unwrap();
    let writer = target.fs.open_sink("target", offset as u64).await.unwrap();
    let read = AtomicU64::new(offset as u64);
    let written = AtomicU64::new(offset as u64);
    relay(
        reader.as_mut(),
        writer,
        offset as u64,
        &read,
        &written,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(target.state.files.lock().unwrap()["target"], data);
    assert_eq!(written.load(Ordering::Relaxed), data.len() as u64);
}

#[tokio::test]
async fn dropped_sinks_retire_the_session_instead_of_returning_it_to_the_idle_pool() {
    let peer = peer().await;
    let mut sink = peer.fs.open_sink("target", 0).await.unwrap();
    sink.put(&wire::payload(128 * 1024)).await.unwrap();
    drop(sink);
    assert!(!peer.fs.session.is_idle());
    assert!(!peer.fs.session.is_healthy());
}

#[tokio::test]
async fn metadata_and_direct_file_operations_use_the_new_client_too() {
    let peer = peer().await;
    peer.fs.mkdir("/folder").await.unwrap();
    peer.fs
        .write_at("/folder/file", 0, b"payload")
        .await
        .unwrap();
    assert_eq!(
        peer.fs.read_at("/folder/file", 0, 20).await.unwrap(),
        b"payload"
    );
    assert_eq!(peer.fs.list("/folder").await.unwrap()[0].name, "file");
    peer.fs.rename("/folder/file", "/folder/new").await.unwrap();
    assert!(matches!(
        peer.fs.stat("/folder/file").await,
        Err(Error::NotFound(_))
    ));
    peer.fs.reset_file("/folder/new").await.unwrap();
    assert_eq!(peer.fs.stat("/folder/new").await.unwrap().size, Some(0));
}
