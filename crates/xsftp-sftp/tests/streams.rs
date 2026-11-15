mod support;

use std::sync::Arc;
use std::time::Duration;

use xsftp_sftp::{Error, TransferOptions, Window, WriteMode};

use support::{fixture, fixture_with_state, payload, Network, PeerConfig};

#[tokio::test(start_paused = true)]
async fn atomic_replacement_is_explicit_and_ordinary_rename_refuses_existing_files() {
    let peer = fixture(PeerConfig::default()).await;
    for (name, data) in [("/tmp/新 文件", b"new".to_vec()), ("target", b"old".to_vec())] {
        peer.state.files.lock().unwrap().insert(name.into(), data);
    }
    assert!(peer.session.rename("/tmp/新 文件", "target").await.is_err());
    assert_eq!(peer.state.files.lock().unwrap()["target"], b"old");
    assert!(peer.session.supports_atomic_replace());
    peer.session.replace_file("/tmp/新 文件", "target").await.unwrap();
    assert_eq!(peer.state.files.lock().unwrap()["target"], b"new");
    assert!(!peer.state.files.lock().unwrap().contains_key("/tmp/新 文件"));
}

#[tokio::test(start_paused = true)]
async fn servers_without_atomic_rename_keep_both_files_untouched() {
    let peer = fixture(PeerConfig { advertise_posix_rename: false, ..PeerConfig::default() }).await;
    peer.state.files.lock().unwrap().insert("stage".into(), b"new".to_vec());
    peer.state.files.lock().unwrap().insert("target".into(), b"old".to_vec());
    assert!(!peer.session.supports_atomic_replace());
    assert!(matches!(peer.session.replace_file("stage", "target").await, Err(Error::AtomicReplaceUnsupported)));
    assert_eq!(peer.state.files.lock().unwrap()["target"], b"old");
    assert_eq!(peer.state.files.lock().unwrap()["stage"], b"new");
}

#[tokio::test(start_paused = true)]
async fn streaming_download_is_ordered_bounded_and_releases_its_handle() {
    let peer = fixture(PeerConfig {
        first_ack_delay: Duration::from_millis(300),
        ..PeerConfig::default()
    })
    .await;
    let data = payload(4 * 1024 * 1024 + 137);
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), data.clone());
    let mut reader = peer.session.open_reader("source", 0).await.unwrap();
    assert!(!peer.session.is_idle());
    let mut received = Vec::new();
    loop {
        let chunk = reader.read_chunk(70_003).await.unwrap();
        if chunk.is_empty() {
            break;
        }
        received.extend_from_slice(&chunk);
        assert_eq!(reader.progress().acknowledged, received.len() as u64);
        assert!(
            reader.progress().unacked_bytes <= TransferOptions::default().max_buffered_bytes as u64
        );
    }
    assert_eq!(received, data);
    assert!(reader.peak_in_flight() > 1);
    assert!(peer.session.is_idle());
}

#[tokio::test(start_paused = true)]
async fn servers_returning_short_reads_are_retried_without_gaps() {
    let peer = fixture(PeerConfig {
        read_reply_limit: Some(8192),
        ..PeerConfig::default()
    })
    .await;
    let data = payload(600_037);
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), data.clone());
    assert_eq!(
        peer.session.read_at("source", 0, data.len()).await.unwrap(),
        data
    );
    assert!(peer.session.is_idle());
}

#[tokio::test(start_paused = true)]
async fn ranged_reads_and_partial_writes_preserve_the_other_bytes() {
    let peer = fixture(PeerConfig::default()).await;
    let mut data = payload(400_017);
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), data.clone());
    assert_eq!(
        peer.session
            .read_at("source", 12_003, 210_019)
            .await
            .unwrap(),
        data[12_003..222_022]
    );
    assert!(peer
        .session
        .read_at("source", data.len() as u64 + 1, 99)
        .await
        .unwrap()
        .is_empty());
    peer.session
        .write_at("source", 13, b"replacement")
        .await
        .unwrap();
    data[13..24].copy_from_slice(b"replacement");
    assert_eq!(peer.state.files.lock().unwrap()["source"], data);
    assert!(peer.session.is_idle());
}

#[tokio::test(start_paused = true)]
async fn writer_confirmations_advance_while_the_caller_is_busy_elsewhere() {
    let peer = fixture(PeerConfig::default()).await;
    let data = payload(1024 * 1024);
    let mut writer = peer
        .session
        .open_writer("target", WriteMode::CreateNew)
        .await
        .unwrap();
    writer.write(&data).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        writer.acknowledged() > 0,
        "ACK processing must not depend on the next write call"
    );
    let report = writer.finish().await.unwrap();
    assert_eq!(report.progress.acknowledged, data.len() as u64);
    assert_eq!(peer.state.files.lock().unwrap()["target"], data);
    assert!(peer.session.is_idle());
}

#[tokio::test(start_paused = true)]
async fn small_input_chunks_are_coalesced_into_full_write_packets() {
    let peer = fixture(PeerConfig::default()).await;
    let data = payload(500_001);
    let mut writer = peer
        .session
        .open_writer("target", WriteMode::CreateNew)
        .await
        .unwrap();
    for chunk in data.chunks(311) {
        writer.write(chunk).await.unwrap();
    }
    let report = writer.finish().await.unwrap();
    assert_eq!(
        report.requests as usize,
        data.len().div_ceil(report.block_size)
    );
    assert_eq!(peer.state.files.lock().unwrap()["target"], data);
}

#[tokio::test(start_paused = true)]
async fn two_server_streaming_relay_preserves_content_and_bounds_both_windows() {
    let source = fixture(PeerConfig::default()).await;
    let target = fixture(PeerConfig {
        network: Network {
            latency: Duration::from_millis(100),
            bytes_per_second: 4 * 1024 * 1024,
        },
        ..PeerConfig::default()
    })
    .await;
    let data = payload(6 * 1024 * 1024 + 57);
    source
        .state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), data.clone());
    let mut reader = source.session.open_reader("source", 0).await.unwrap();
    let mut writer = target
        .session
        .open_writer("target", WriteMode::CreateNew)
        .await
        .unwrap();
    loop {
        let chunk = reader.read_chunk(1024 * 1024).await.unwrap();
        if chunk.is_empty() {
            break;
        }
        writer.write(&chunk).await.unwrap();
        assert!(reader.progress().unacked_bytes <= 8 * 1024 * 1024);
        assert!(writer.progress().unacked_bytes <= 8 * 1024 * 1024);
    }
    writer.finish().await.unwrap();
    assert_eq!(target.state.files.lock().unwrap()["target"], data);
    assert_eq!(source.state.files.lock().unwrap()["source"], data);
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_read_future_can_be_retried_without_skipping_bytes() {
    let peer = fixture(PeerConfig {
        first_ack_delay: Duration::from_secs(1),
        ..PeerConfig::default()
    })
    .await;
    let data = payload(300_001);
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), data.clone());
    let mut reader = peer.session.open_reader("source", 0).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(200), reader.read_chunk(1024 * 1024))
            .await
            .is_err()
    );
    assert_eq!(reader.progress().acknowledged, 0);
    let mut received = Vec::new();
    loop {
        let chunk = reader.read_chunk(1024 * 1024).await.unwrap();
        if chunk.is_empty() {
            break;
        }
        received.extend_from_slice(&chunk);
    }
    assert_eq!(received, data);
}

#[tokio::test(start_paused = true)]
async fn a_source_truncated_during_download_is_an_error_not_a_successful_eof() {
    let peer = fixture(PeerConfig::default()).await;
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), payload(2 * 1024 * 1024));
    let mut reader = peer.session.open_reader("source", 0).await.unwrap();
    assert!(!reader.read_chunk(64 * 1024).await.unwrap().is_empty());
    peer.state
        .files
        .lock()
        .unwrap()
        .get_mut("source")
        .unwrap()
        .truncate(65_000);
    let error = loop {
        match reader.read_chunk(64 * 1024).await {
            Err(error) => break error,
            Ok(chunk) => assert!(!chunk.is_empty(), "truncated file must not be accepted"),
        }
    };
    assert!(matches!(error, Error::UnexpectedEof | Error::SourceChanged));
    assert!(!peer.session.is_idle());
}

#[tokio::test(start_paused = true)]
async fn dropping_an_unfinished_reader_retires_the_channel() {
    let peer = fixture(PeerConfig::default()).await;
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), payload(2 * 1024 * 1024));
    let mut reader = peer.session.open_reader("source", 0).await.unwrap();
    reader.read_chunk(4096).await.unwrap();
    drop(reader);
    assert!(!peer.session.is_idle());
    assert!(matches!(
        peer.session.metadata("source").await,
        Err(Error::Retired)
    ));
}

#[tokio::test(start_paused = true)]
async fn resumed_streaming_discards_only_the_unconfirmed_tail() {
    let peer = fixture(PeerConfig::default()).await;
    let data = payload(1_000_003);
    let offset = 200_000;
    let mut partial = data[..offset].to_vec();
    partial.extend_from_slice(b"uncertain old tail");
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("target".into(), partial);
    let mut writer = peer
        .session
        .open_writer(
            "target",
            WriteMode::Resume {
                offset: offset as u64,
                discard_tail: true,
            },
        )
        .await
        .unwrap();
    writer.write(&data[offset..]).await.unwrap();
    let report = writer.finish().await.unwrap();
    assert_eq!(report.bytes, (data.len() - offset) as u64);
    assert_eq!(peer.state.files.lock().unwrap()["target"], data);
}

#[tokio::test(start_paused = true)]
async fn dropped_writes_can_resume_over_a_fresh_channel_from_a_confirmed_checkpoint() {
    let peer = fixture(PeerConfig::default()).await;
    let data = payload(2 * 1024 * 1024 + 19);
    let mut writer = peer
        .session
        .open_writer("target", WriteMode::CreateNew)
        .await
        .unwrap();
    writer.write(&data[..1024 * 1024]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let checkpoint = writer.acknowledged() as usize;
    assert!(checkpoint > 0);
    drop(writer);
    assert!(!peer.session.is_idle());
    let state = Arc::clone(&peer.state);
    drop(peer);
    let resumed = fixture_with_state(PeerConfig::default(), state).await;
    let mut writer = resumed
        .session
        .open_writer(
            "target",
            WriteMode::Resume {
                offset: checkpoint as u64,
                discard_tail: true,
            },
        )
        .await
        .unwrap();
    writer.write(&data[checkpoint..]).await.unwrap();
    writer.finish().await.unwrap();
    assert_eq!(resumed.state.files.lock().unwrap()["target"], data);
}

#[tokio::test(start_paused = true)]
async fn directory_and_file_operations_share_the_new_client() {
    let peer = fixture(PeerConfig::default()).await;
    peer.session.create_dir("/folder").await.unwrap();
    peer.session
        .write_at("/folder/file", 0, b"payload")
        .await
        .unwrap();
    let entries = peer.session.read_dir("/folder").await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "file");
    assert_eq!(entries[0].metadata.size, Some(7));
    peer.session
        .rename("/folder/file", "/folder/renamed")
        .await
        .unwrap();
    assert!(peer
        .session
        .metadata("/folder/file")
        .await
        .unwrap_err()
        .is_not_found());
    peer.session.reset_file("/folder/renamed").await.unwrap();
    assert_eq!(
        peer.session.metadata("/folder/renamed").await.unwrap().size,
        Some(0)
    );
    peer.session.remove_file("/folder/renamed").await.unwrap();
    peer.session.remove_dir("/folder").await.unwrap();
    assert!(peer.session.is_idle());
}

#[tokio::test(start_paused = true)]
async fn downloads_adapt_within_the_configured_bounds() {
    let peer = fixture(PeerConfig::default()).await;
    let data = payload(16 * 1024 * 1024);
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), data.clone());
    let options = TransferOptions {
        window: Window::Adaptive {
            initial: 4,
            min: 2,
            max: 64,
        },
        ..TransferOptions::default()
    };
    let mut reader = peer
        .session
        .open_reader_with("source", 0, options)
        .await
        .unwrap();
    let mut received = Vec::new();
    loop {
        let chunk = reader.read_chunk(1024 * 1024).await.unwrap();
        if chunk.is_empty() {
            break;
        }
        received.extend_from_slice(&chunk);
        assert!((2..=64).contains(&reader.progress().window));
    }
    assert!(reader.peak_in_flight() > 4);
    assert_eq!(received, data);
}
