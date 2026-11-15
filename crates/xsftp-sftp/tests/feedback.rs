mod support;

use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use xsftp_sftp::{TransferOptions, UploadOptions, Window, WriteMode, DEFAULT_PACKET_SIZE};

use support::{fixture, payload, Network, PeerConfig};

#[tokio::test(start_paused = true)]
async fn aborting_requests_releases_live_bytes_without_counting_success() {
    let peer = fixture(PeerConfig::default()).await;
    let mut writer = peer
        .session
        .open_writer("target", WriteMode::CreateNew)
        .await
        .unwrap();
    let data = payload(writer.block_size() * 8);
    writer.write(&data).await.unwrap();
    assert_eq!(writer.progress().in_flight, 8);
    writer.abort();
    tokio::task::yield_now().await;
    let progress = writer.progress();
    assert_eq!(progress.in_flight, 0);
    assert_eq!(progress.in_flight_bytes, 0);
    assert_eq!(progress.completed_bytes, 0);
    assert_eq!(progress.acknowledged, 0);
}

#[tokio::test(start_paused = true)]
async fn completed_but_uncollected_writes_are_not_live_or_a_reason_to_grow() {
    let peer = fixture(PeerConfig {
        network: Network {
            latency: Duration::from_millis(300),
            bytes_per_second: 32 * 1024 * 1024,
        },
        ..PeerConfig::default()
    })
    .await;
    let mut writer = peer
        .session
        .open_writer("target", WriteMode::CreateNew)
        .await
        .unwrap();
    let data = payload(writer.block_size() * 16);
    writer.write(&data).await.unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let idle = writer.progress();
    assert_eq!(idle.in_flight, 0);
    assert_eq!(idle.in_flight_bytes, 0);
    assert_eq!(idle.completed_bytes, data.len() as u64);
    assert_eq!(idle.acknowledged, data.len() as u64);
    assert_eq!(idle.window, 16);
    // Collect the old results, but submit no new complete packet.
    writer.write(b"x").await.unwrap();
    assert_eq!(writer.progress().window, 16);
    let report = writer.finish().await.unwrap();
    assert_eq!(report.window_changes, 0);
    assert_eq!(
        peer.state.files.lock().unwrap()["target"],
        [data.as_slice(), b"x"].concat()
    );
}

#[tokio::test(start_paused = true)]
async fn successful_out_of_order_bytes_are_measured_separately_from_the_resume_checkpoint() {
    let peer = fixture(PeerConfig {
        first_ack_delay: Duration::from_secs(1),
        ..PeerConfig::default()
    })
    .await;
    let mut writer = peer
        .session
        .open_writer_with(
            "target",
            WriteMode::CreateNew,
            TransferOptions {
                window: Window::Fixed(8),
                ..TransferOptions::default()
            },
        )
        .await
        .unwrap();
    let data = payload(writer.block_size() * 8);
    writer.write(&data).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let progress = writer.progress();
    assert_eq!(progress.acknowledged, 0);
    assert_eq!(progress.in_flight, 1);
    assert_eq!(progress.completed_bytes, (writer.block_size() * 7) as u64);
    let report = writer.finish().await.unwrap();
    assert_eq!(report.progress.completed_bytes, data.len() as u64);
    assert_eq!(report.progress.in_flight, 0);
    assert_eq!(peer.state.files.lock().unwrap()["target"], data);
}

#[tokio::test(start_paused = true)]
async fn a_slow_upload_source_does_not_trigger_window_exploration() {
    let mut peer = fixture(PeerConfig::default()).await;
    let data = payload(8 * 1024 * 1024);
    let source_data = data.clone();
    let (mut source_tx, mut source_rx) = tokio::io::duplex(1024 * 1024);
    let source = tokio::spawn(async move {
        for chunk in source_data.chunks(1024 * 1024) {
            source_tx.write_all(chunk).await.unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    });
    let report = peer
        .session
        .upload(
            "target",
            &mut source_rx,
            &UploadOptions::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    source.await.unwrap();
    assert_eq!(report.window_changes, 0);
    assert_eq!(report.progress.window, 16);
    assert_eq!(peer.state.files.lock().unwrap()["target"], data);
}

#[tokio::test(start_paused = true)]
async fn a_slow_download_consumer_keeps_prefetch_bounded_and_freezes_learning() {
    let peer = fixture(PeerConfig::default()).await;
    let data = payload(4 * 1024 * 1024);
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), data.clone());
    let mut reader = peer.session.open_reader("source", 0).await.unwrap();
    let mut output = reader.read_chunk(64 * 1024).await.unwrap();
    let checkpoint = output.len();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let idle = reader.progress();
    assert_eq!(idle.in_flight, 0);
    assert_eq!(idle.acknowledged, checkpoint as u64);
    assert!(idle.completed_bytes > checkpoint as u64);
    loop {
        let chunk = reader.read_chunk(1024 * 1024).await.unwrap();
        if chunk.is_empty() {
            break;
        }
        output.extend_from_slice(&chunk);
        assert_eq!(reader.progress().window, 16);
        assert!(reader.progress().unacked_bytes <= reader.progress().target_bytes as u64);
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert_eq!(reader.window_changes(), 0);
    assert_eq!(output, data);
}

#[tokio::test(start_paused = true)]
async fn a_memory_budget_smaller_than_the_configured_minimum_window_still_makes_progress() {
    let mut peer = fixture(PeerConfig::default()).await;
    let data = payload(400_019);
    let options = UploadOptions {
        max_unacked_bytes: DEFAULT_PACKET_SIZE,
        ..UploadOptions::default()
    };
    let report = peer
        .session
        .upload(
            "target",
            &mut data.as_slice(),
            &options,
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(report.peak_in_flight, 1);
    assert!(report.peak_unacked_bytes <= DEFAULT_PACKET_SIZE as u64);
    assert_eq!(peer.state.files.lock().unwrap()["target"], data);
}

#[tokio::test(start_paused = true)]
async fn capacity_recovery_can_reenter_fast_exploration_after_a_drop() {
    let fast = Network {
        latency: Duration::from_millis(100),
        bytes_per_second: 32 * 1024 * 1024,
    };
    let slow = Network {
        latency: fast.latency,
        bytes_per_second: 4 * 1024 * 1024,
    };
    let mut peer = fixture(PeerConfig {
        network: fast,
        phases: vec![(16 * 1024 * 1024, slow), (40 * 1024 * 1024, fast)],
        ..PeerConfig::default()
    })
    .await;
    let data = payload(80 * 1024 * 1024);
    let mut slow_min = 128;
    let mut recovered_max = 0;
    let mut trace = Vec::new();
    let report = peer
        .session
        .upload(
            "target",
            &mut data.as_slice(),
            &UploadOptions::default(),
            &CancellationToken::new(),
            |sample| {
                if trace.last().map(|(_, n)| *n) != Some(sample.progress.window) {
                    trace.push((sample.progress.completed_bytes, sample.progress.window));
                }
                if (24 * 1024 * 1024..40 * 1024 * 1024).contains(&sample.progress.completed_bytes) {
                    slow_min = slow_min.min(sample.progress.window);
                }
                if sample.progress.completed_bytes >= 48 * 1024 * 1024 {
                    recovered_max = recovered_max.max(sample.progress.window);
                }
                assert!(sample.progress.unacked_bytes <= 8 * 1024 * 1024);
            },
        )
        .await
        .unwrap();
    assert!(
        recovered_max > slow_min,
        "did not recover: slow={slow_min}, recovered={recovered_max}, trace={trace:?}"
    );
    assert!(report.peak_in_flight <= 128);
    assert_eq!(peer.state.files.lock().unwrap()["target"], data);
}

#[tokio::test(start_paused = true)]
async fn downloads_can_shrink_and_recover_despite_failed_probe_cooldown() {
    let fast = Network {
        latency: Duration::from_millis(100),
        bytes_per_second: 32 * 1024 * 1024,
    };
    let slow = Network {
        latency: fast.latency,
        bytes_per_second: 4 * 1024 * 1024,
    };
    let peer = fixture(PeerConfig {
        network: fast,
        phases: vec![(16 * 1024 * 1024, slow), (40 * 1024 * 1024, fast)],
        ..PeerConfig::default()
    })
    .await;
    let data = payload(80 * 1024 * 1024);
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), data.clone());
    let mut reader = peer.session.open_reader("source", 0).await.unwrap();
    let mut output = Vec::new();
    let mut before_drop = 16;
    let mut slow_min = 128;
    let mut recovered_max = 0;
    let mut trace = Vec::new();
    loop {
        let chunk = reader.read_chunk(1024 * 1024).await.unwrap();
        if chunk.is_empty() {
            break;
        }
        output.extend_from_slice(&chunk);
        let progress = reader.progress();
        if trace.last().map(|(_, n)| *n) != Some(progress.window) {
            trace.push((progress.completed_bytes, progress.window));
        }
        if progress.completed_bytes < 16 * 1024 * 1024 {
            before_drop = before_drop.max(progress.window);
        }
        if (24 * 1024 * 1024..40 * 1024 * 1024).contains(&progress.completed_bytes) {
            slow_min = slow_min.min(progress.window);
        }
        if progress.completed_bytes >= 48 * 1024 * 1024 {
            recovered_max = recovered_max.max(progress.window);
        }
        assert!(progress.unacked_bytes <= 8 * 1024 * 1024);
        assert!((4..=128).contains(&progress.window));
    }
    assert!(slow_min < before_drop, "did not shrink: {trace:?}");
    assert!(recovered_max > slow_min, "did not recover: {trace:?}");
    assert_eq!(output, data);
}

#[tokio::test(start_paused = true)]
async fn a_download_pause_after_learning_does_not_probe_without_demand() {
    let peer = fixture(PeerConfig {
        network: Network {
            latency: Duration::from_millis(100),
            bytes_per_second: 32 * 1024 * 1024,
        },
        ..PeerConfig::default()
    })
    .await;
    let data = payload(48 * 1024 * 1024);
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("source".into(), data.clone());
    let mut reader = peer.session.open_reader("source", 0).await.unwrap();
    let mut output = Vec::new();
    let mut paused = false;
    let mut resumed_peak = 0;
    loop {
        let chunk = reader.read_chunk(1024 * 1024).await.unwrap();
        if chunk.is_empty() {
            break;
        }
        output.extend_from_slice(&chunk);
        let progress = reader.progress();
        assert!(progress.unacked_bytes <= 8 * 1024 * 1024);
        if !paused && output.len() >= 16 * 1024 * 1024 {
            assert!(progress.window > 16, "learning never started");
            tokio::time::sleep(Duration::from_millis(800)).await;
            let idle = reader.progress();
            assert_eq!(idle.in_flight, 0);
            assert!(idle.window <= progress.window);
            tokio::time::sleep(Duration::from_millis(800)).await;
            assert_eq!(reader.progress().window, idle.window);
            paused = true;
        } else if paused {
            resumed_peak = resumed_peak.max(progress.window);
        }
    }
    assert!(paused);
    assert!(resumed_peak > 16, "learning did not resume");
    assert_eq!(output, data);
}
