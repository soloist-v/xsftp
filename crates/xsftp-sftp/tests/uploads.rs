mod support;

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use xsftp_sftp::{Destination, Error, UploadOptions, Window, DEFAULT_PACKET_SIZE};

use support::{fixture, fixture_with_state, payload, Network, PeerConfig};

// The controlled peer's handle is the one-byte string "1".
const BLOCK_SIZE: usize = DEFAULT_PACKET_SIZE - 25 - 1;

#[tokio::test(start_paused = true)]
async fn uploads_exact_bytes_with_a_bounded_parallel_window() {
    let mut peer = fixture(PeerConfig::default()).await;
    let data = payload(3 * 1024 * 1024 + 37);
    let options = UploadOptions {
        window: Window::Fixed(8),
        ..UploadOptions::default()
    };
    let mut previous = 0;
    let report = peer
        .session
        .upload(
            "upload",
            &mut data.as_slice(),
            &options,
            &CancellationToken::new(),
            |sample| {
                assert!(sample.progress.acknowledged >= previous);
                assert!(sample.progress.acknowledged <= sample.progress.submitted);
                assert!(sample.progress.in_flight <= 8);
                previous = sample.progress.acknowledged;
            },
        )
        .await
        .unwrap();
    assert_eq!(peer.state.files.lock().unwrap()["upload"], data);
    assert_eq!(report.progress.acknowledged, data.len() as u64);
    assert_eq!(report.peak_in_flight, 8);
    assert_eq!(report.block_size, BLOCK_SIZE);
    assert_eq!(
        peer.state
            .max_received_packet
            .load(std::sync::atomic::Ordering::SeqCst),
        DEFAULT_PACKET_SIZE
    );
    assert!(report.peak_unacked_bytes <= options.max_unacked_bytes as u64);
    assert!(
        report.elapsed < Duration::from_secs(2),
        "requests should overlap: {report:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn delayed_first_ack_bounds_the_whole_unconfirmed_span() {
    let mut peer = fixture(PeerConfig {
        first_ack_delay: Duration::from_secs(1),
        ..PeerConfig::default()
    })
    .await;
    let data = payload(2 * 1024 * 1024);
    let options = UploadOptions {
        window: Window::Fixed(16),
        max_unacked_bytes: 4 * BLOCK_SIZE,
        ..UploadOptions::default()
    };
    let mut saw_gap = false;
    let report = peer
        .session
        .upload(
            "upload",
            &mut data.as_slice(),
            &options,
            &CancellationToken::new(),
            |sample| {
                if sample.request_latency.is_some() && sample.progress.acknowledged == 0 {
                    saw_gap = true;
                }
                assert!(
                    sample.progress.submitted - sample.progress.acknowledged
                        <= options.max_unacked_bytes as u64
                );
            },
        )
        .await
        .unwrap();
    assert!(
        saw_gap,
        "fixture must deliver out-of-order acknowledgements"
    );
    assert_eq!(report.peak_unacked_bytes, options.max_unacked_bytes as u64);
    assert_eq!(peer.state.files.lock().unwrap()["upload"], data);
}

#[tokio::test(start_paused = true)]
async fn write_errors_cannot_report_unconfirmed_data_as_success() {
    let mut peer = fixture(PeerConfig {
        fail_offset: Some(BLOCK_SIZE as u64),
        ..PeerConfig::default()
    })
    .await;
    let data = payload(1024 * 1024);
    let error = peer
        .session
        .upload(
            "upload",
            &mut data.as_slice(),
            &UploadOptions::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap_err();
    assert!(matches!(error.error, Error::Protocol(_)));
    assert!(error.progress.acknowledged <= BLOCK_SIZE as u64);
}

#[tokio::test(start_paused = true)]
async fn connection_loss_is_an_error_with_a_conservative_checkpoint() {
    let mut peer = fixture(PeerConfig {
        disconnect_offset: Some(BLOCK_SIZE as u64),
        ..PeerConfig::default()
    })
    .await;
    let data = payload(1024 * 1024);
    let error = peer
        .session
        .upload(
            "upload",
            &mut data.as_slice(),
            &UploadOptions::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap_err();
    assert!(matches!(error.error, Error::Protocol(_)));
    assert!(error.progress.acknowledged <= BLOCK_SIZE as u64);
}

#[tokio::test(start_paused = true)]
async fn a_request_timeout_does_not_skip_a_hole_in_the_checkpoint() {
    let mut peer = fixture(PeerConfig {
        first_ack_delay: Duration::from_secs(8),
        ..PeerConfig::default()
    })
    .await;
    let data = payload(2 * 1024 * 1024);
    let error = peer
        .session
        .upload(
            "upload",
            &mut data.as_slice(),
            &UploadOptions::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap_err();
    assert!(matches!(error.error, Error::Protocol(_)));
    assert_eq!(error.progress.acknowledged, 0);
    assert!(error.progress.submitted <= UploadOptions::default().max_unacked_bytes as u64);
}

#[tokio::test(start_paused = true)]
async fn dropping_the_upload_future_retires_the_dedicated_session() {
    let mut peer = fixture(PeerConfig::default()).await;
    let data = payload(1024 * 1024);
    let options = UploadOptions::default();
    let cancel = CancellationToken::new();
    let mut source = data.as_slice();
    let upload = peer
        .session
        .upload("upload", &mut source, &options, &cancel, |_| {});
    assert!(tokio::time::timeout(Duration::from_millis(10), upload)
        .await
        .is_err());
    tokio::task::yield_now().await;
    assert!(
        peer.session.remove("upload").await.is_err(),
        "a retired stream must not be reused"
    );
}

#[tokio::test(start_paused = true)]
async fn cancellation_and_resume_preserve_exact_content() {
    let mut peer = fixture(PeerConfig::default()).await;
    let data = payload(3 * 1024 * 1024 + 7);
    let cancel = CancellationToken::new();
    let error = peer
        .session
        .upload(
            "upload",
            &mut data.as_slice(),
            &UploadOptions::default(),
            &cancel,
            |sample| {
                if sample.progress.acknowledged >= 256 * 1024 {
                    cancel.cancel();
                }
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error.error, Error::Cancelled));
    let checkpoint = error.progress.acknowledged as usize;
    assert!(checkpoint > 0 && checkpoint < data.len());
    let state = Arc::clone(&peer.state);
    drop(peer);
    // The application verifies source identity and truncates an uncertain tail
    // before resuming. Simulate that explicit caller-owned preparation here.
    state
        .files
        .lock()
        .unwrap()
        .get_mut("upload")
        .unwrap()
        .truncate(checkpoint);
    let mut resumed = fixture_with_state(PeerConfig::default(), state).await;
    let options = UploadOptions {
        destination: Destination::Resume(checkpoint as u64),
        ..UploadOptions::default()
    };
    let report = resumed
        .session
        .upload(
            "upload",
            &mut &data[checkpoint..],
            &options,
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(report.bytes as usize, data.len() - checkpoint);
    assert_eq!(resumed.state.files.lock().unwrap()["upload"], data);
}

#[tokio::test(start_paused = true)]
async fn resume_rejects_a_remote_length_different_from_the_checkpoint() {
    let mut peer = fixture(PeerConfig::default()).await;
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("upload".into(), vec![1; 17]);
    let options = UploadOptions {
        destination: Destination::Resume(16),
        ..UploadOptions::default()
    };
    let error = peer
        .session
        .upload(
            "upload",
            &mut &[2; 8][..],
            &options,
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap_err();
    assert!(matches!(error.error, Error::InvalidResume));
    assert_eq!(peer.state.files.lock().unwrap()["upload"], vec![1; 17]);
}

#[tokio::test(start_paused = true)]
async fn creation_refuses_existing_files() {
    let mut peer = fixture(PeerConfig::default()).await;
    peer.state
        .files
        .lock()
        .unwrap()
        .insert("upload".into(), b"keep me".to_vec());
    assert!(peer
        .session
        .upload(
            "upload",
            &mut &b"replacement"[..],
            &UploadOptions::default(),
            &CancellationToken::new(),
            |_| {}
        )
        .await
        .is_err());
    assert_eq!(peer.state.files.lock().unwrap()["upload"], b"keep me");
}

#[tokio::test(start_paused = true)]
async fn server_write_limit_and_missing_extension_are_respected() {
    for (advertise_limits, limit, expected) in [(true, 4096, 4096), (false, 64 * 1024, 32 * 1024)] {
        let mut peer = fixture(PeerConfig {
            advertise_limits,
            write_limit: limit,
            ..PeerConfig::default()
        })
        .await;
        let data = payload(200_000);
        let report = peer
            .session
            .upload(
                "upload",
                &mut data.as_slice(),
                &UploadOptions::default(),
                &CancellationToken::new(),
                |_| {},
            )
            .await
            .unwrap();
        assert_eq!(report.block_size, expected);
        assert_eq!(peer.state.files.lock().unwrap()["upload"], data);
    }
}

#[tokio::test(start_paused = true)]
async fn the_negotiated_packet_cap_includes_all_write_headers() {
    let mut peer = fixture(PeerConfig {
        packet_limit: 4096,
        ..PeerConfig::default()
    })
    .await;
    let data = payload(20_000);
    let report = peer
        .session
        .upload(
            "upload",
            &mut data.as_slice(),
            &UploadOptions::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(report.block_size, 4096 - 25 - 1);
    assert_eq!(
        peer.state
            .max_received_packet
            .load(std::sync::atomic::Ordering::SeqCst),
        4096
    );
    assert_eq!(peer.state.files.lock().unwrap()["upload"], data);
}

#[tokio::test(start_paused = true)]
async fn empty_files_complete_without_write_requests() {
    let mut peer = fixture(PeerConfig::default()).await;
    let report = peer
        .session
        .upload(
            "empty",
            &mut &[][..],
            &UploadOptions::default(),
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(report.requests, 0);
    assert_eq!(report.progress.acknowledged, 0);
    assert!(peer.state.files.lock().unwrap()["empty"].is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_controller_does_not_tune_a_window_after_the_input_is_exhausted() {
    let mut peer = fixture(PeerConfig::default()).await;
    let data = payload(8 * BLOCK_SIZE);
    let options = UploadOptions {
        window: Window::Adaptive {
            initial: 16,
            min: 4,
            max: 128,
        },
        ..UploadOptions::default()
    };
    let report = peer
        .session
        .upload(
            "upload",
            &mut data.as_slice(),
            &options,
            &CancellationToken::new(),
            |_| {},
        )
        .await
        .unwrap();
    assert_eq!(report.window_changes, 0);
    assert_eq!(report.progress.window, 16);
    assert_eq!(peer.state.files.lock().unwrap()["upload"], data);
}

#[tokio::test(start_paused = true)]
async fn invalid_settings_and_pre_cancelled_uploads_do_not_create_files() {
    let mut peer = fixture(PeerConfig::default()).await;
    for window in [
        Window::Fixed(0),
        Window::Adaptive {
            initial: 1,
            min: 2,
            max: 8,
        },
    ] {
        let options = UploadOptions {
            window,
            ..UploadOptions::default()
        };
        let error = peer
            .session
            .upload(
                "upload",
                &mut &b"data"[..],
                &options,
                &CancellationToken::new(),
                |_| {},
            )
            .await
            .unwrap_err();
        assert!(matches!(error.error, Error::InvalidOptions(_)));
    }
    let cancel = CancellationToken::new();
    cancel.cancel();
    let error = peer
        .session
        .upload(
            "upload",
            &mut &b"data"[..],
            &UploadOptions::default(),
            &cancel,
            |_| {},
        )
        .await
        .unwrap_err();
    assert!(matches!(error.error, Error::Cancelled));
    assert!(peer.state.files.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn adaptation_grows_only_with_backlog_and_stays_inside_bounds() {
    let mut peer = fixture(PeerConfig::default()).await;
    let data = payload(16 * 1024 * 1024);
    let options = UploadOptions {
        window: Window::Adaptive {
            initial: 4,
            min: 2,
            max: 64,
        },
        ..UploadOptions::default()
    };
    let report = peer
        .session
        .upload(
            "upload",
            &mut data.as_slice(),
            &options,
            &CancellationToken::new(),
            |sample| {
                assert!((2..=64).contains(&sample.progress.window));
            },
        )
        .await
        .unwrap();
    assert!(
        report.peak_in_flight > 4,
        "controller never explored a larger window"
    );
    assert!(report.window_changes > 0);
    assert_eq!(peer.state.files.lock().unwrap()["upload"], data);
}

#[tokio::test(start_paused = true)]
async fn adaptation_reduces_the_window_when_service_capacity_drops() {
    let mut peer = fixture(PeerConfig {
        network: Network {
            latency: Duration::from_millis(100),
            bytes_per_second: 32 * 1024 * 1024,
        },
        change: Some((
            8 * 1024 * 1024,
            Network {
                latency: Duration::from_millis(100),
                bytes_per_second: 4 * 1024 * 1024,
            },
        )),
        ..PeerConfig::default()
    })
    .await;
    let data = payload(16 * 1024 * 1024);
    let options = UploadOptions {
        window: Window::Adaptive {
            initial: 16,
            min: 4,
            max: 128,
        },
        ..UploadOptions::default()
    };
    let mut largest_before_drop = 16;
    let report = peer
        .session
        .upload(
            "upload",
            &mut data.as_slice(),
            &options,
            &CancellationToken::new(),
            |sample| {
                if sample.progress.acknowledged < 8 * 1024 * 1024 {
                    largest_before_drop = largest_before_drop.max(sample.progress.window);
                }
            },
        )
        .await
        .unwrap();
    assert!(largest_before_drop > 16);
    assert!(report.progress.window < largest_before_drop);
    assert_eq!(peer.state.files.lock().unwrap()["upload"], data);
}
