use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::{
    terminal::{StartupGate, TermChannel, TermEvent, TermInput, TermRequest},
    Result,
};

pub(crate) async fn open(request: TermRequest) -> Result<TermChannel> {
    let (master, slave) = pty_process::open().map_err(std::io::Error::other)?;
    master
        .resize(pty_process::Size::new(
            request.rows.max(1),
            request.cols.max(1),
        ))
        .map_err(std::io::Error::other)?;
    let shell = std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/sh".into());
    let mut command = pty_process::Command::new(shell)
        .arg("-i")
        .env("TERM", "xterm-256color")
        .env("COLORTERM", "truecolor")
        .kill_on_drop(true);
    if let Some(path) = &request.work_dir {
        command = command.current_dir(path);
    }
    let mut child = command.spawn(slave).map_err(std::io::Error::other)?;
    let (mut reader, mut writer) = master.into_split();
    let (input_tx, mut input_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::unbounded_channel();

    tokio::spawn(async move {
        let mut gate = StartupGate::new(request.startup, Instant::now());
        let mut buffer = [0; 8192];
        let pump = async {
            loop {
                let due = gate.due();
                tokio::select! {
                    result = child.wait() => {
                        break (result.err().map(|error| error.to_string()), true);
                    }
                    output = reader.read(&mut buffer) => match output {
                        Ok(0) => break (None, true),
                        Ok(count) => {
                            gate.output_seen(Instant::now());
                            if events_tx.send(TermEvent::Data(buffer[..count].to_vec())).is_err() {
                                break (None, false);
                            }
                        }
                        // Linux reports the last slave closing as EIO instead of EOF.
                        Err(error) if error.raw_os_error() == Some(5) => break (None, true),
                        Err(error) => break (Some(error.to_string()), false),
                    },
                    input = input_rx.recv() => {
                        let result = match input {
                            None => break (None, false),
                            Some(TermInput::Data(bytes)) => writer.write_all(&bytes).await,
                            Some(TermInput::Resize { rows, cols }) => {
                                writer.resize(pty_process::Size::new(rows.max(1), cols.max(1)))
                                    .map_err(std::io::Error::other)
                            }
                        };
                        if let Err(error) = result {
                            break (Some(error.to_string()), false);
                        }
                    }
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due.unwrap_or_else(Instant::now))), if due.is_some() => {
                        if let Some(text) = gate.take() {
                            if let Err(error) = writer.write_all(text.as_bytes()).await {
                                break (Some(error.to_string()), false);
                            }
                        }
                    }
                }
            }
        };
        let (mut reason, exited) = tokio::select! {
            _ = events_tx.closed() => (None, false),
            outcome = pump => outcome,
        };

        if exited {
            // The shell can exit before its last PTY bytes have been read.
            let _ = tokio::time::timeout(Duration::from_secs(1), async {
                while let Ok(count) = reader.read(&mut buffer).await {
                    if count == 0
                        || events_tx
                            .send(TermEvent::Data(buffer[..count].to_vec()))
                            .is_err()
                    {
                        break;
                    }
                }
            })
            .await;
        }
        // Closing the master hangs up the foreground job as well as the shell.
        drop(reader);
        drop(writer);
        let status = if exited {
            tokio::time::timeout(Duration::from_secs(1), child.wait())
                .await
                .ok()
                .and_then(std::result::Result::ok)
        } else {
            None
        };
        if let Some(status) = status {
            if !status.success() && reason.is_none() {
                reason = Some(format!("本地终端已退出（{status}）"));
            }
        } else {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        let _ = events_tx.send(TermEvent::Closed(reason));
    });
    Ok(TermChannel {
        input: input_tx,
        events: events_rx,
    })
}
