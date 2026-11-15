//! Deterministic mechanism experiment, not a real-network performance benchmark.
#[path = "../tests/support/mod.rs"]
mod support;

use std::time::Duration;

use serde_json::json;
use tokio_util::sync::CancellationToken;
use xsftp_sftp::{UploadOptions, Window};

use support::{fixture, payload, Network, PeerConfig};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    tokio::time::pause();
    let mib = std::env::var("XSFTP_BENCH_MIB")
        .unwrap_or_else(|_| "16".into())
        .parse::<usize>()
        .unwrap();
    assert!((1..=512).contains(&mib));
    let data = payload(mib * 1024 * 1024);
    let cases = [
        (
            "low_latency",
            Network {
                latency: Duration::from_millis(5),
                bytes_per_second: 32 * 1024 * 1024,
            },
            None,
        ),
        (
            "high_latency",
            Network {
                latency: Duration::from_millis(100),
                bytes_per_second: 32 * 1024 * 1024,
            },
            None,
        ),
        (
            "slow_service",
            Network {
                latency: Duration::from_millis(100),
                bytes_per_second: 4 * 1024 * 1024,
            },
            None,
        ),
        (
            "capacity_drop",
            Network {
                latency: Duration::from_millis(100),
                bytes_per_second: 32 * 1024 * 1024,
            },
            Some((
                data.len() as u64 / 2,
                Network {
                    latency: Duration::from_millis(100),
                    bytes_per_second: 4 * 1024 * 1024,
                },
            )),
        ),
    ];
    for (name, network, change) in cases {
        for window in [
            Window::Fixed(4),
            Window::Fixed(8),
            Window::Fixed(16),
            Window::Fixed(32),
            Window::Fixed(64),
            Window::Fixed(128),
            Window::Adaptive {
                initial: 16,
                min: 4,
                max: 128,
            },
        ] {
            let mut peer = fixture(PeerConfig {
                network,
                change,
                ..PeerConfig::default()
            })
            .await;
            let options = UploadOptions {
                window,
                ..UploadOptions::default()
            };
            let mut latencies = Vec::new();
            let mut windows = Vec::new();
            let mut previous_window = 0;
            let report = peer.session.upload("experiment", &mut data.as_slice(), &options, &CancellationToken::new(), |sample| {
                if let Some(latency) = sample.request_latency {
                    latencies.push(latency.as_secs_f64() * 1000.0);
                }
                if sample.progress.window != previous_window {
                    windows.push(json!({"seconds":sample.elapsed.as_secs_f64(),"window":sample.progress.window,
                        "acknowledged":sample.progress.acknowledged}));
                    previous_window = sample.progress.window;
                }
            }).await.unwrap();
            assert_eq!(peer.state.files.lock().unwrap()["experiment"], data);
            latencies.sort_by(f64::total_cmp);
            println!(
                "{}",
                json!({
                    "experiment":"byte_service_model", "case":name, "mode":format!("{window:?}"),
                "bytes":report.bytes, "packet_bytes":options.packet_size,"block_bytes":report.block_size,
                "seconds":report.elapsed.as_secs_f64(),
                    "mib_per_second":report.bytes as f64 / 1048576.0 / report.elapsed.as_secs_f64(),
                    "ack_p95_ms":latencies[(latencies.len()*95/100).min(latencies.len()-1)],
                    "peak_requests":report.peak_in_flight, "peak_unacked_bytes":report.peak_unacked_bytes,
                    "final_window":report.progress.window, "window_trace":windows, "content_verified":true,
                })
            );
        }
    }
}
