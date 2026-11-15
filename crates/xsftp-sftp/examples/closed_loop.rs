//! Deterministic feedback experiment. Compile before/after a controller change
//! and compare identical traffic, payload, phase boundaries and integrity checks.
#[path = "../tests/support/mod.rs"]
mod support;

use std::time::Duration;

use anyhow::Result;
use serde_json::json;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use xsftp_sftp::{TransferOptions, UploadOptions, Window, WriteMode};

use support::{fixture, payload, Network, PeerConfig};

#[derive(Clone, Copy)]
enum CallerPause {
    Periodic(Duration),
    Once { at: usize, duration: Duration },
}

impl CallerPause {
    fn after(self, before: usize, after: usize) -> Option<Duration> {
        match self {
            Self::Periodic(duration) => Some(duration),
            Self::Once { at, duration } if before < at && after >= at => Some(duration),
            Self::Once { .. } => None,
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tokio::time::pause();
    let mib = std::env::var("XSFTP_CLOSED_MIB")
        .unwrap_or_else(|_| "64".into())
        .parse::<usize>()?;
    let label = std::env::var("XSFTP_CLOSED_LABEL").unwrap_or_else(|_| "current".into());
    let data = payload(mib * 1024 * 1024);
    let quarter = data.len() as u64 / 4;
    let net = |latency: u64, mib: u64| Network {
        latency: Duration::from_millis(latency),
        bytes_per_second: mib * 1024 * 1024,
    };
    let cases = [
        ("low_latency", net(5, 32), vec![], None),
        ("high_latency", net(100, 32), vec![], None),
        ("slow_service", net(100, 4), vec![], None),
        (
            "capacity_recovery",
            net(100, 32),
            vec![
                (quarter, net(100, 4)),
                (quarter * 2, net(100, 32)),
                (quarter * 3, net(100, 4)),
            ],
            None,
        ),
        (
            "latency_step",
            net(20, 16),
            vec![
                (quarter, net(150, 16)),
                (quarter * 2, net(20, 16)),
                (quarter * 3, net(80, 16)),
            ],
            None,
        ),
        (
            "caller_backpressure",
            net(30, 32),
            vec![],
            Some(CallerPause::Periodic(Duration::from_millis(150))),
        ),
        (
            "caller_short_pause",
            net(100, 32),
            vec![],
            Some(CallerPause::Once {
                at: quarter as usize,
                duration: Duration::from_millis(100),
            }),
        ),
        (
            "caller_long_pause",
            net(100, 32),
            vec![],
            Some(CallerPause::Once {
                at: quarter as usize,
                duration: Duration::from_millis(800),
            }),
        ),
    ];
    for (name, network, phases, pause) in cases {
        for window in [
            Window::Fixed(16),
            Window::Fixed(64),
            Window::Adaptive {
                initial: 16,
                min: 4,
                max: 128,
            },
        ] {
            for direction in ["upload", "download"] {
                let mut peer = fixture(PeerConfig {
                    network,
                    phases: phases.clone(),
                    ..PeerConfig::default()
                })
                .await;
                let mut trace = Vec::new();
                let mut last_window = 0;
                let mut checkpoints = Vec::new();
                let mut next_checkpoint = quarter;
                let started = Instant::now();
                let mut observe = |progress: xsftp_sftp::Progress| {
                    if progress.window != last_window {
                        trace.push(json!({"seconds":started.elapsed().as_secs_f64(),"window":progress.window,"target_bytes":progress.target_bytes,"offset":progress.acknowledged,"completed_bytes":progress.completed_bytes,"live_requests":progress.in_flight,"live_bytes":progress.in_flight_bytes}));
                        last_window = progress.window;
                    }
                    if progress.acknowledged >= next_checkpoint {
                        checkpoints.push(json!({"offset":progress.acknowledged,"seconds":started.elapsed().as_secs_f64()}));
                        next_checkpoint += quarter;
                    }
                };
                let (peak, changes) = if direction == "upload" && pause.is_none() {
                    let report = peer
                        .session
                        .upload(
                            "target",
                            &mut data.as_slice(),
                            &UploadOptions {
                                window,
                                ..UploadOptions::default()
                            },
                            &CancellationToken::new(),
                            |sample| observe(sample.progress),
                        )
                        .await?;
                    assert_eq!(peer.state.files.lock().unwrap()["target"], data);
                    (report.peak_in_flight, report.window_changes)
                } else if direction == "upload" {
                    let mut writer = peer
                        .session
                        .open_writer_with(
                            "target",
                            WriteMode::CreateNew,
                            TransferOptions {
                                window,
                                ..TransferOptions::default()
                            },
                        )
                        .await?;
                    let mut submitted = 0;
                    for chunk in data.chunks(1024 * 1024) {
                        writer.write(chunk).await?;
                        observe(writer.progress());
                        if let Some(duration) =
                            pause.and_then(|p| p.after(submitted, submitted + chunk.len()))
                        {
                            tokio::time::sleep(duration).await;
                        }
                        submitted += chunk.len();
                    }
                    let report = writer.finish().await?;
                    assert_eq!(peer.state.files.lock().unwrap()["target"], data);
                    (report.peak_in_flight, report.window_changes)
                } else {
                    peer.state
                        .files
                        .lock()
                        .unwrap()
                        .insert("source".into(), data.clone());
                    let mut reader = peer
                        .session
                        .open_reader_with(
                            "source",
                            0,
                            TransferOptions {
                                window,
                                ..TransferOptions::default()
                            },
                        )
                        .await?;
                    let mut output = Vec::new();
                    loop {
                        let chunk = reader.read_chunk(1024 * 1024).await?;
                        if chunk.is_empty() {
                            break;
                        }
                        let before = output.len();
                        output.extend_from_slice(&chunk);
                        observe(reader.progress());
                        if let Some(duration) = pause.and_then(|p| p.after(before, output.len())) {
                            tokio::time::sleep(duration).await;
                        }
                    }
                    assert_eq!(output, data);
                    (reader.peak_in_flight(), reader.window_changes())
                };
                let seconds = started.elapsed().as_secs_f64();
                println!(
                    "{}",
                    json!({"experiment":"feedback_byte_service_model","label":label,"case":name,"direction":direction,"mode":format!("{window:?}"),"bytes":data.len(),"seconds":seconds,"mib_per_second":mib as f64/seconds,"peak_requests":peak,"window_changes":changes,"trace":trace,"checkpoints":checkpoints,"content_verified":true})
                );
            }
        }
    }
    Ok(())
}
