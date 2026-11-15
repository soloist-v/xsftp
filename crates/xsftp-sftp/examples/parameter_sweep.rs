//! Fixed inflight bytes, varying request count and effective payload. Experiment
//! only: does not change the application's adaptive controller or defaults.
#[path = "../tests/support/mod.rs"]
mod peer;
#[path = "support/ssh.rs"]
mod ssh;

use std::time::Duration;

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use xsftp_sftp::{Session, TransferOptions, UploadOptions, Window, WriteMode};

#[derive(Clone, Copy)]
struct Point {
    bytes: usize,
    block: usize,
    requests: usize,
}

struct Config {
    adaptive: bool,
    pinned: bool,
    data: Vec<u8>,
    hash: String,
    points: Vec<Point>,
    rounds: usize,
    directions: Vec<String>,
    timeout: Duration,
    buffer_budget: Option<usize>,
}

impl Config {
    fn from_env() -> Result<Self> {
        let mib = number("XSFTP_SWEEP_MIB", 32)?;
        let rounds = number("XSFTP_SWEEP_ROUNDS", 3)?;
        ensure!(
            (1..=512).contains(&mib) && (1..=10).contains(&rounds),
            "invalid size or rounds"
        );
        let windows = numbers("XSFTP_SWEEP_WINDOWS_KIB", "512,1024,2048,4096")?;
        let blocks = numbers("XSFTP_SWEEP_BLOCKS_KIB", "16,32,64,128")?;
        let mut points = Vec::new();
        for kib in windows {
            let bytes = kib.checked_mul(1024).context("window overflow")?;
            ensure!(
                (64 * 1024..=64 * 1024 * 1024).contains(&bytes),
                "invalid byte window"
            );
            ensure!(
                mib * 1024 * 1024 >= bytes * 4,
                "file must span at least four byte windows"
            );
            for block_kib in &blocks {
                let block = block_kib.checked_mul(1024).context("block overflow")?;
                ensure!(
                    (1024..=128 * 1024).contains(&block),
                    "payload must be 1..128 KiB"
                );
                if bytes % block == 0 && (4..=128).contains(&(bytes / block)) {
                    points.push(Point {
                        bytes,
                        block,
                        requests: bytes / block,
                    });
                }
            }
        }
        ensure!(!points.is_empty(), "no feasible points");
        let directions: Vec<_> = std::env::var("XSFTP_SWEEP_DIRECTIONS")
            .unwrap_or_else(|_| "upload,download".into())
            .split(',')
            .map(str::to_owned)
            .collect();
        ensure!(
            !directions.is_empty()
                && directions
                    .iter()
                    .all(|d| matches!(d.as_str(), "upload" | "download")),
            "invalid direction"
        );
        let data = peer::payload(mib * 1024 * 1024);
        let hash = format!("{:x}", Sha256::digest(&data));
        let mode = std::env::var("XSFTP_SWEEP_MODE").unwrap_or_else(|_| "fixed".into());
        ensure!(
            matches!(mode.as_str(), "fixed" | "adaptive" | "pinned"),
            "invalid mode"
        );
        Ok(Self {
            adaptive: mode != "fixed",
            pinned: mode == "pinned",
            data,
            hash,
            points,
            rounds,
            directions,
            timeout: Duration::from_secs(number("XSFTP_SWEEP_TIMEOUT", 180)? as u64),
            buffer_budget: std::env::var("XSFTP_SWEEP_BUDGET_KIB")
                .ok()
                .map(|value| value.parse::<usize>().map(|kib| kib * 1024))
                .transpose()?,
        })
    }
}

fn number(key: &str, default: usize) -> Result<usize> {
    Ok(std::env::var(key)
        .unwrap_or_else(|_| default.to_string())
        .parse()?)
}

fn numbers(key: &str, default: &str) -> Result<Vec<usize>> {
    std::env::var(key)
        .unwrap_or_else(|_| default.into())
        .split(',')
        .map(|s| s.parse().context("invalid integer list"))
        .collect()
}

fn main() -> Result<()> {
    let target = std::env::args()
        .nth(1)
        .context("usage: parameter_sweep model | seed OUTPUT | HOST [USER]")?;
    let config = Config::from_env()?;
    if target == "seed" {
        let path = std::env::args()
            .nth(2)
            .context("seed requires an output path")?;
        std::fs::write(path, &config.data)?;
        println!(
            "{}",
            json!({"bytes":config.data.len(),"sha256":config.hash})
        );
        return Ok(());
    }
    let threads = number("XSFTP_SWEEP_THREADS", 1)?;
    let mut runtime = if target == "model" || threads == 1 {
        tokio::runtime::Builder::new_current_thread()
    } else {
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        if threads > 1 {
            builder.worker_threads(threads);
        }
        builder
    };
    runtime.enable_all().build()?.block_on(run(target, config))
}

async fn run(target: String, config: Config) -> Result<()> {
    if target == "model" {
        tokio::time::pause();
        for (name, latency, overhead) in [
            ("byte_service_low_latency", 5, 0),
            ("byte_service_high_latency", 100, 0),
            ("request_cost_high_latency", 100, 2000),
        ] {
            for round in 0..config.rounds {
                for direction in &config.directions {
                    for point in ordered(&config.points, round) {
                        let mut fixture = peer::fixture(peer::PeerConfig {
                            network: peer::Network {
                                latency: Duration::from_millis(latency),
                                bytes_per_second: 32 * 1024 * 1024,
                            },
                            request_overhead: Duration::from_micros(overhead),
                            ..peer::PeerConfig::default()
                        })
                        .await;
                        if direction == "download" {
                            fixture
                                .state
                                .files
                                .lock()
                                .unwrap()
                                .insert("data".into(), config.data.clone());
                        }
                        let mut record =
                            measure(&mut fixture.session, "data", &config, point, direction, 26)
                                .await?;
                        if direction == "upload" {
                            ensure!(
                                fixture.state.files.lock().unwrap()["data"] == config.data,
                                "model content differs"
                            );
                        }
                        record["environment"] = json!(name);
                        record["round"] = json!(round);
                        record["content_verified"] = json!(true);
                        record["model_latency_ms"] = json!(latency);
                        record["model_request_cost_us"] = json!(overhead);
                        println!("{record}");
                    }
                }
            }
        }
        return Ok(());
    }
    real(&target, &config).await
}

// Forward/reverse passes and rotated starts balance persistent order effects.
fn ordered(points: &[Point], round: usize) -> Vec<Point> {
    let mut result = points.to_vec();
    if round % 2 == 1 {
        result.reverse();
    }
    let length = result.len();
    result.rotate_left((round / 2 * 5) % length);
    result
}

async fn real(host: &str, config: &Config) -> Result<()> {
    let port = number("XSFTP_SWEEP_PORT", 22)?;
    ensure!(port <= u16::MAX as usize, "invalid port");
    let user = std::env::args().nth(2).unwrap_or_else(|| "ubuntu".into());
    let secret = std::env::var("XSFTP_BENCH_PASSWORD").unwrap_or_default();
    let key = std::env::var("XSFTP_BENCH_KEY_PATH").ok();
    ensure!(
        key.is_some() || !secret.is_empty(),
        "password or key is required"
    );
    let fingerprint =
        std::env::var("XSFTP_BENCH_HOST_KEY").context("pinned host key is required")?;
    // Validate the optional borrowed fixture before creating remote scratch.
    let shared_seed = std::env::var("XSFTP_SWEEP_SEED_PATH").ok();
    if let Some(path) = &shared_seed {
        ensure!(
            path.starts_with("/tmp/")
                && path
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/.-_".contains(&b)),
            "invalid shared seed path"
        );
    }
    let control = ssh::connect(
        host,
        port as u16,
        &user,
        &secret,
        key.as_deref(),
        &fingerprint,
    )
    .await?;
    let root = ssh::exec(&control, "mktemp -d /tmp/xsftp-parameter-sweep.XXXXXXXX")
        .await?
        .trim()
        .to_owned();
    ensure!(
        root.starts_with("/tmp/xsftp-parameter-sweep.")
            && root
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/.-".contains(&b)),
        "unexpected scratch directory"
    );
    eprintln!(
        "{}",
        json!({"host":host,"port":port,"scratch":root,"bytes":config.data.len(),"sha256":config.hash})
    );
    // Optional read-only fixture, prepared locally by the private loopback lab.
    // It is never removed by this process. All normal remote runs own their seed.
    let outcome: Result<()> = async {
        if let Some(path) = &shared_seed {
            verify_remote(&control, path, &config.hash).await?;
        } else if config.directions.iter().any(|d| d == "download") {
            let mut session =
                Session::new(ssh::subsystem(&control).await?, Duration::from_secs(120)).await?;
            tokio::time::timeout(
                config.timeout,
                session.upload(
                    &format!("{root}/seed"),
                    &mut config.data.as_slice(),
                    &UploadOptions::default(),
                    &CancellationToken::new(),
                    |_| {},
                ),
            )
            .await??;
            session.close()?;
            verify_remote(&control, &format!("{root}/seed"), &config.hash).await?;
        }
        let ticks = std::process::Command::new("getconf")
            .arg("CLK_TCK")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().parse::<f64>().ok())
            .unwrap_or(100.0);
        let mut failures = 0;
        for round in 0..config.rounds {
            for direction in &config.directions {
                for (index, point) in ordered(&config.points, round).into_iter().enumerate() {
                    let path = if direction == "upload" {
                        format!("{root}/r{round}-{index}")
                    } else {
                        shared_seed
                            .clone()
                            .unwrap_or_else(|| format!("{root}/seed"))
                    };
                    let data_ssh = ssh::connect(
                        host,
                        port as u16,
                        &user,
                        &secret,
                        key.as_deref(),
                        &fingerprint,
                    )
                    .await?;
                    let trial = async {
                        let mut session = Session::new(
                            ssh::subsystem(&data_ssh).await?,
                            Duration::from_secs(120),
                        )
                        .await?;
                        let probe_path = format!("{root}/calibration");
                        let probe = session
                            .open_writer_with(
                                &probe_path,
                                WriteMode::CreateNew,
                                TransferOptions {
                                    packet_size: 4096,
                                    ..TransferOptions::default()
                                },
                            )
                            .await?;
                        let overhead = 4096 - probe.block_size();
                        probe.finish().await?;
                        session.remove(&probe_path).await?;
                        ensure!(
                            overhead < 1024,
                            "server limit prevented handle-overhead calibration"
                        );
                        let before = process_usage();
                        let mut record =
                            measure(&mut session, &path, config, point, direction, overhead)
                                .await?;
                        let after = process_usage();
                        record["client_cpu_seconds"] =
                            json!((after.0.saturating_sub(before.0)) as f64 / ticks);
                        record["client_rss_kib"] = json!(after.1);
                        record["server_packet_limit"] = json!(session.limits().packet_len);
                        record["server_write_limit"] = json!(session.limits().write_len);
                        session.close()?;
                        Ok::<_, anyhow::Error>(record)
                    };
                    let result = tokio::time::timeout(config.timeout, trial).await;
                    let _ = data_ssh
                        .disconnect(russh::Disconnect::ByApplication, "trial finished", "")
                        .await;
                    let mut record = match result {
                        Ok(Ok(record)) => record,
                        Ok(Err(error)) => {
                            failures += 1;
                            json!({"error":error.to_string()})
                        }
                        Err(_) => {
                            failures += 1;
                            json!({"error":"whole-trial time budget exceeded"})
                        }
                    };
                    annotate(&mut record, point, direction, config.data.len());
                    record["environment"] =
                        json!(std::env::var("XSFTP_SWEEP_LABEL").unwrap_or_else(|_| host.into()));
                    record["host"] = json!(host);
                    record["round"] = json!(round);
                    record["order"] = json!(index);
                    if record.get("error").is_none() {
                        let checked = if direction == "upload" {
                            verify_remote(&control, &path, &config.hash).await
                        } else {
                            Ok(())
                        };
                        record["content_verified"] = json!(checked.is_ok());
                        if let Err(error) = checked {
                            record["verification_error"] = json!(error.to_string());
                            failures += 1;
                        }
                    }
                    if direction == "upload" {
                        if let Err(error) = ssh::exec(&control, &format!("rm -f -- {path}")).await {
                            record["cleanup_error"] = json!(error.to_string());
                            failures += 1;
                        }
                    }
                    // Calibration may have been interrupted before its normal removal.
                    ssh::exec(&control, &format!("rm -f -- {root}/calibration")).await?;
                    println!("{record}");
                }
            }
        }
        ensure!(failures == 0, "{failures} failed trials/checks");
        Ok(())
    }
    .await;
    let cleaned = ssh::exec(
        &control,
        &format!("rm -f -- {root}/seed {root}/calibration && rmdir -- {root}"),
    )
    .await;
    eprintln!(
        "{}",
        json!({"host":host,"scratch":root,"scratch_cleaned":cleaned.is_ok()})
    );
    let _ = control
        .disconnect(russh::Disconnect::ByApplication, "sweep finished", "")
        .await;
    cleaned?;
    outcome
}

async fn verify_remote(
    ssh: &russh::client::Handle<ssh::VerifyKey>,
    path: &str,
    expected: &str,
) -> Result<()> {
    let output = ssh::exec(ssh, &format!("sha256sum -- {path}")).await?;
    ensure!(
        output.split_whitespace().next() == Some(expected),
        "remote SHA-256 mismatch"
    );
    Ok(())
}

async fn measure(
    session: &mut Session,
    path: &str,
    config: &Config,
    point: Point,
    direction: &str,
    overhead: usize,
) -> Result<Value> {
    let mut record = json!({});
    let budget = config.buffer_budget.unwrap_or(point.bytes);
    record["buffer_budget_bytes"] = json!(budget);
    let window = if config.adaptive {
        Window::Adaptive {
            initial: point.requests,
            min: if config.pinned { point.requests } else { 4 },
            max: if config.pinned { point.requests } else { 128 },
        }
    } else {
        Window::Fixed(point.requests)
    };
    record["mode"] = json!(format!("{window:?}"));
    let configured_threads = number("XSFTP_SWEEP_THREADS", 1)?;
    let current_thread = matches!(
        tokio::runtime::Handle::current().runtime_flavor(),
        tokio::runtime::RuntimeFlavor::CurrentThread
    );
    record["runtime_threads"] = json!(if current_thread {
        1
    } else if configured_threads == 0 {
        std::thread::available_parallelism()?.get()
    } else {
        configured_threads
    });
    let mut quarter = None;
    let mut three_quarters = None;
    let mut transfer_seconds = None;
    let started = Instant::now();
    let mut trace = Vec::new();
    let sample_step = number("XSFTP_SWEEP_SAMPLES_KIB", 0)?
        .checked_mul(1024)
        .context("sample step overflow")? as u64;
    let mut samples = Vec::new();
    let mut next_sample = sample_step;
    let mut last_window = 0;
    let mut trace_window = |progress: xsftp_sftp::Progress| {
        if progress.window != last_window {
            trace.push(json!({"seconds":started.elapsed().as_secs_f64(),"window":progress.window,"offset":progress.acknowledged}));
            last_window = progress.window;
        }
        if sample_step > 0 && progress.acknowledged >= next_sample {
            samples.push(json!({"seconds":started.elapsed().as_secs_f64(),"window":progress.window,"offset":progress.acknowledged}));
            next_sample = (progress.acknowledged / sample_step + 1) * sample_step;
        }
    };
    let mut mark = |offset: u64| {
        if quarter.is_none() && offset >= config.data.len() as u64 / 4 {
            quarter = Some((offset, started.elapsed().as_secs_f64()));
        }
        if three_quarters.is_none() && offset >= config.data.len() as u64 * 3 / 4 {
            three_quarters = Some((offset, started.elapsed().as_secs_f64()));
        }
    };
    if direction == "upload" {
        let mut latencies = Vec::new();
        let mut opened_seconds = None;
        let mut all_acked_seconds = None;
        let options = UploadOptions {
            window,
            packet_size: point.block + overhead,
            max_unacked_bytes: budget,
            ..UploadOptions::default()
        };
        let report = session
            .upload(
                path,
                &mut config.data.as_slice(),
                &options,
                &CancellationToken::new(),
                |sample| {
                    trace_window(sample.progress);
                    if opened_seconds.is_none() && sample.request_latency.is_none() {
                        opened_seconds = Some(started.elapsed().as_secs_f64());
                    }
                    if all_acked_seconds.is_none()
                        && sample.progress.acknowledged == config.data.len() as u64
                    {
                        all_acked_seconds = Some(started.elapsed().as_secs_f64());
                    }
                    mark(sample.progress.acknowledged);
                    if let Some(latency) = sample.request_latency {
                        latencies.push(latency.as_secs_f64() * 1000.0);
                    }
                },
            )
            .await?;
        let completed = started.elapsed().as_secs_f64();
        transfer_seconds = Some(completed);
        if let (Some(opened), Some(acked)) = (opened_seconds, all_acked_seconds) {
            record["open_seconds"] = json!(opened);
            record["data_ack_seconds"] = json!(acked - opened);
            record["data_ack_mib_per_second"] =
                json!(config.data.len() as f64 / 1048576.0 / (acked - opened));
            record["finalize_seconds"] = json!(completed - acked);
        }
        ensure!(
            report.block_size == point.block,
            "negotiated payload differs from experiment point: {} != {}",
            report.block_size,
            point.block
        );
        ensure!(
            report.peak_unacked_bytes <= budget as u64,
            "byte budget exceeded"
        );
        latencies.sort_by(f64::total_cmp);
        record["ack_mean_ms"] = json!(report.mean_request_latency.as_secs_f64() * 1000.0);
        record["ack_p95_ms"] = json!(latencies[latencies.len().saturating_sub(1) * 95 / 100]);
        record["requests"] = json!(report.requests);
        record["peak_requests"] = json!(report.peak_in_flight);
        record["peak_buffered_span"] = json!(report.peak_unacked_bytes);
        record["effective_payload_bytes"] = json!(report.block_size);
        record["final_window"] = json!(report.progress.window);
        record["window_changes"] = json!(report.window_changes);
    } else {
        let options = TransferOptions {
            window,
            packet_size: point.block + 13,
            max_buffered_bytes: budget,
        };
        let mut reader = session.open_reader_with(path, 0, options).await?;
        let mut hash = Sha256::new();
        let mut received = 0;
        let mut peak_span = 0;
        let pause_at = number("XSFTP_SWEEP_PAUSE_AT_MIB", 0)? as u64 * 1024 * 1024;
        let pause_ms = number("XSFTP_SWEEP_PAUSE_MS", 0)? as u64;
        ensure!(
            (pause_at == 0) == (pause_ms == 0),
            "pause offset and duration must be supplied together"
        );
        let mut paused = false;
        loop {
            let bytes = reader.read_chunk(1024 * 1024).await?;
            trace_window(reader.progress());
            peak_span = peak_span.max(reader.progress().unacked_bytes);
            if bytes.is_empty() {
                break;
            }
            received += bytes.len() as u64;
            hash.update(&bytes);
            mark(received);
            if pause_ms > 0 && !paused && received >= pause_at {
                let before = reader.progress();
                let at = started.elapsed().as_secs_f64();
                tokio::time::sleep(Duration::from_millis(pause_ms)).await;
                record["caller_pause"] = json!({"offset":received,"seconds":at,
                    "requested_ms":pause_ms,"window_before":before.window,
                    "window_after":reader.progress().window,
                    "live_after":reader.progress().in_flight});
                paused = true;
            }
        }
        ensure!(
            received == config.data.len() as u64 && format!("{:x}", hash.finalize()) == config.hash,
            "download SHA-256 mismatch"
        );
        record["peak_requests"] = json!(reader.peak_in_flight());
        record["sampled_peak_buffered_span"] = json!(peak_span);
        record["effective_payload_bytes"] = json!(point.block);
        record["final_window"] = json!(reader.progress().window);
    }
    let seconds = transfer_seconds.unwrap_or_else(|| started.elapsed().as_secs_f64());
    record["window_trace"] = json!(trace);
    record["position_samples"] = json!(samples);
    record["seconds"] = json!(seconds);
    record["mib_per_second"] = json!(config.data.len() as f64 / 1048576.0 / seconds);
    if let (Some((first, t0)), Some((last, t1))) = (quarter, three_quarters) {
        if t1 > t0 {
            record["middle_mib_per_second"] = json!((last - first) as f64 / 1048576.0 / (t1 - t0));
            record["middle_span_bytes"] = json!(last - first);
            record["middle_seconds"] = json!(t1 - t0);
        }
    }
    annotate(&mut record, point, direction, config.data.len());
    Ok(record)
}

fn annotate(record: &mut Value, point: Point, direction: &str, length: usize) {
    record["experiment"] = json!("equal_inflight_parameter_sweep");
    record["direction"] = json!(direction);
    record["bytes"] = json!(length);
    record["window_bytes"] = json!(point.bytes);
    record["block_bytes"] = json!(point.block);
    record["configured_requests"] = json!(point.requests);
}

fn process_usage() -> (u64, u64) {
    let ticks = std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|stat| {
            let (_, rest) = stat.rsplit_once(')')?;
            let fields: Vec<_> = rest.split_whitespace().collect();
            Some(fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?)
        })
        .unwrap_or(0);
    let rss = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("VmRSS:"))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|s| s.parse().ok())
        })
        .unwrap_or(0);
    (ticks, rss)
}
