//! Real SSH/SFTP experiment. Password and pinned host key come from environment
//! variables, never command-line arguments or checked-in configuration.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use russh::client::{self, Handler};
use russh::keys::{HashAlg, PublicKeyOrCertificate};
use russh::ChannelMsg;
use russh_sftp::client::{Config, SftpSession};
use russh_sftp::protocol::OpenFlags;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use xsftp_sftp::{Session, UploadOptions, Window};

struct VerifyKey(String);

impl Handler for VerifyKey {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let public = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.clone(),
            PublicKeyOrCertificate::Certificate(certificate) => {
                certificate.public_key().clone().into()
            }
        };
        Ok(public.fingerprint(HashAlg::Sha256).to_string() == self.0)
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let host = std::env::args()
        .nth(1)
        .context("usage: upload_bench HOST [USER]")?;
    let user = std::env::args().nth(2).unwrap_or_else(|| "ubuntu".into());
    let password = std::env::var("XSFTP_BENCH_PASSWORD").context("set XSFTP_BENCH_PASSWORD")?;
    let fingerprint =
        std::env::var("XSFTP_BENCH_HOST_KEY").context("set XSFTP_BENCH_HOST_KEY to SHA256:...")?;
    let mib = std::env::var("XSFTP_BENCH_MIB")
        .unwrap_or_else(|_| "8".into())
        .parse::<usize>()?;
    let rounds = std::env::var("XSFTP_BENCH_ROUNDS")
        .unwrap_or_else(|_| "1".into())
        .parse::<usize>()?;
    ensure!(
        (1..=512).contains(&mib) && (1..=10).contains(&rounds),
        "expected 1..512 MiB and 1..10 rounds"
    );
    let selected = std::env::var("XSFTP_BENCH_MODES")
        .unwrap_or_else(|_| "upstream16,4,8,16,32,64,128,adaptive".into());
    let modes: Vec<&str> = selected.split(',').collect();
    for mode in &modes {
        ensure!(
            matches!(
                *mode,
                "upstream16" | "4" | "8" | "16" | "32" | "64" | "128" | "adaptive"
            ),
            "unknown mode {mode}"
        );
    }
    let mut random = 0x1234_5678_u64;
    let data: Vec<u8> = (0..mib * 1024 * 1024)
        .map(|_| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            random as u8
        })
        .collect();
    let expected = format!("{:x}", Sha256::digest(&data));
    let ssh = connect(&host, &user, &password, &fingerprint).await?;
    let directory = exec(&ssh, "mktemp -d /tmp/xsftp-sftp-bench.XXXXXXXX")
        .await?
        .trim()
        .to_string();
    ensure!(
        directory.starts_with("/tmp/xsftp-sftp-bench.")
            && directory
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/.-".contains(&byte)),
        "unexpected temporary directory"
    );
    eprintln!(
        "{}",
        json!({"host":host,"host_key":fingerprint,"temporary_directory":directory,"bytes":data.len(),"rounds":rounds})
    );
    let mut failures = 0;
    for round in 0..rounds {
        // Rotate order between rounds to reduce a persistent warmup/order bias.
        for index in 0..modes.len() {
            let mode = modes[(index + round * 3) % modes.len()];
            let path = format!("{directory}/round-{round}-{mode}.bin");
            // A saturated transfer must not delay verification or cleanup on
            // the control connection. Each trial also gets a fresh TCP state.
            let data_ssh = connect(&host, &user, &password, &fingerprint).await?;
            let result = tokio::time::timeout(
                Duration::from_secs(180),
                trial(&data_ssh, &path, &data, mode),
            )
            .await;
            let _ = data_ssh
                .disconnect(russh::Disconnect::ByApplication, "trial complete", "")
                .await;
            let mut record = match result {
                Ok(Ok(record)) => record,
                Ok(Err(error)) => {
                    failures += 1;
                    json!({"error":error.to_string()})
                }
                Err(_) => {
                    failures += 1;
                    json!({"error":"trial exceeded 180 seconds"})
                }
            };
            record["host"] = json!(host);
            record["round"] = json!(round);
            record["mode"] = json!(mode);
            if record.get("error").is_none() {
                match exec(&ssh, &format!("sha256sum -- {path}")).await {
                    Ok(output) => {
                        let actual = output.split_whitespace().next().unwrap_or("");
                        record["sha256"] = json!(actual);
                        record["content_verified"] = json!(actual == expected);
                        if actual != expected {
                            failures += 1;
                        }
                    }
                    Err(error) => {
                        record["verification_error"] = json!(error.to_string());
                        failures += 1;
                    }
                }
            }
            if let Err(error) = exec(&ssh, &format!("rm -f -- {path}")).await {
                record["cleanup_error"] = json!(error.to_string());
                failures += 1;
            }
            println!("{record}");
        }
    }
    exec(&ssh, &format!("rmdir -- {directory}"))
        .await
        .context("remove benchmark directory")?;
    ssh.disconnect(russh::Disconnect::ByApplication, "benchmark complete", "")
        .await?;
    ensure!(failures == 0, "{failures} failed trials or checks");
    Ok(())
}

async fn connect(
    host: &str,
    user: &str,
    password: &str,
    fingerprint: &str,
) -> Result<client::Handle<VerifyKey>> {
    let config = Arc::new(client::Config {
        nodelay: true,
        ..client::Config::default()
    });
    let mut ssh = tokio::time::timeout(
        Duration::from_secs(15),
        client::connect(config, (host, 22), VerifyKey(fingerprint.to_string())),
    )
    .await??;
    ensure!(
        matches!(
            ssh.authenticate_password(user, password).await?,
            client::AuthResult::Success
        ),
        "authentication failed"
    );
    Ok(ssh)
}

async fn subsystem(ssh: &client::Handle<VerifyKey>) -> Result<russh::ChannelStream<client::Msg>> {
    let channel = ssh.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    Ok(channel.into_stream())
}

async fn trial(
    ssh: &client::Handle<VerifyKey>,
    path: &str,
    data: &[u8],
    mode: &str,
) -> Result<Value> {
    let stream = subsystem(ssh).await?;
    if mode == "upstream16" {
        let session = SftpSession::new_with_config(
            stream,
            Config {
                max_concurrent_writes: 16,
                max_write_packet_len: 64 * 1024,
                request_timeout_secs: 120,
                ..Config::default()
            },
        )
        .await?;
        let started = Instant::now();
        let mut file = session
            .open_with_flags(
                path,
                OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
            )
            .await?;
        file.write_all(data).await?;
        file.close().await?;
        let length = session.metadata(path).await?.len();
        let seconds = started.elapsed().as_secs_f64();
        ensure!(length == data.len() as u64, "remote size mismatch");
        session.close().await?;
        return Ok(
            json!({"bytes":data.len(),"seconds":seconds,"mib_per_second":data.len() as f64/1048576.0/seconds,
            "configured_window":16,"configured_packet_bytes":64*1024}),
        );
    }
    let mut session = Session::new(stream, Duration::from_secs(120)).await?;
    let window = if mode == "adaptive" {
        Window::Adaptive {
            initial: 16,
            min: 4,
            max: 128,
        }
    } else {
        Window::Fixed(mode.parse()?)
    };
    let options = UploadOptions {
        window,
        ..UploadOptions::default()
    };
    let mut latencies = Vec::new();
    let mut windows = Vec::new();
    let mut previous_window = 0;
    let report = session.upload(path, &mut &data[..], &options, &CancellationToken::new(), |sample| {
        if let Some(latency) = sample.request_latency {
            latencies.push(latency.as_secs_f64() * 1000.0);
        }
        if sample.progress.window != previous_window {
            windows.push(json!({"seconds":sample.elapsed.as_secs_f64(),"window":sample.progress.window,
                "acknowledged":sample.progress.acknowledged}));
            previous_window = sample.progress.window;
        }
    }).await?;
    session.close()?;
    latencies.sort_by(f64::total_cmp);
    Ok(
        json!({"bytes":report.bytes,"seconds":report.elapsed.as_secs_f64(),
        "mib_per_second":report.bytes as f64/1048576.0/report.elapsed.as_secs_f64(),
        "configured_packet_bytes":options.packet_size,"block_bytes":report.block_size,"requests":report.requests,
        "server_packet_limit":session.limits().packet_len,"server_write_limit":session.limits().write_len,
        "ack_mean_ms":report.mean_request_latency.as_secs_f64()*1000.0,
        "ack_p95_ms":latencies[(latencies.len()*95/100).min(latencies.len()-1)],
        "peak_requests":report.peak_in_flight,"peak_unacked_bytes":report.peak_unacked_bytes,
        "final_window":report.progress.window,"window_trace":windows}),
    )
}

async fn exec(ssh: &client::Handle<VerifyKey>, command: &str) -> Result<String> {
    tokio::time::timeout(Duration::from_secs(20), exec_inner(ssh, command))
        .await
        .context("remote command timed out")?
}

async fn exec_inner(ssh: &client::Handle<VerifyKey>, command: &str) -> Result<String> {
    let channel = ssh.channel_open_session().await?;
    let mut channel = channel;
    channel.exec(true, command).await?;
    let mut output = Vec::new();
    let mut errors = Vec::new();
    let mut status = None;
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } => output.extend_from_slice(&data),
            ChannelMsg::ExtendedData { data, .. } => errors.extend_from_slice(&data),
            ChannelMsg::ExitStatus { exit_status } => status = Some(exit_status),
            ChannelMsg::Close => break,
            _ => {}
        }
        ensure!(
            output.len() + errors.len() < 64 * 1024,
            "unexpected command output size"
        );
    }
    if status != Some(0) {
        bail!(
            "remote command failed: {}",
            String::from_utf8_lossy(&errors)
        );
    }
    Ok(String::from_utf8(output)?)
}
