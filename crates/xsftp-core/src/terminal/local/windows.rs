use std::{
    collections::VecDeque,
    io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    process::Command,
    time::{Duration, Instant},
};

use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
use windows_sys::Win32::{
    Foundation::{WAIT_FAILED, WAIT_OBJECT_0},
    System::Threading::{
        GetExitCodeProcess, OpenProcess, WaitForSingleObject, INFINITE,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    },
};

use crate::{
    terminal::{StartupGate, TermChannel, TermEvent, TermInput, TermRequest},
    Error, Result,
};

struct ShellGuard(conpty::Process);

impl Drop for ShellGuard {
    fn drop(&mut self) {
        if self.0.is_alive() {
            let _ = self.0.exit(1);
        }
    }
}

// Drop the duplicate pipe handles before the console if opening is cancelled.
struct OpenedShell {
    reader: File,
    writer: File,
    wait_handle: OwnedHandle,
    shell: ShellGuard,
}

fn size(rows: u16, cols: u16) -> (i16, i16) {
    (
        cols.clamp(1, i16::MAX as u16) as i16,
        rows.clamp(1, i16::MAX as u16) as i16,
    )
}

pub(crate) async fn open(request: TermRequest) -> Result<TermChannel> {
    let startup = request.startup.clone();
    let OpenedShell {
        mut reader,
        mut writer,
        wait_handle,
        mut shell,
    } = tokio::task::spawn_blocking(move || {
        let mut command = Command::new("powershell.exe");
        command.args(["-NoLogo", "-NoExit"]);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        if let Some(path) = &request.work_dir {
            command.current_dir(path);
        }
        let mut options = conpty::ProcessOptions::default();
        options.set_console_size(Some(size(request.rows, request.cols)));
        let mut shell = ShellGuard(options.spawn(command).map_err(io::Error::from)?);
        let reader = File::from_std(shell.0.output().map_err(io::Error::from)?.into());
        let writer = File::from_std(shell.0.input().map_err(io::Error::from)?.into());
        // Acquire the wait handle while the console still owns the process.
        let wait_handle = process_handle(shell.0.pid())?;
        Ok::<_, Error>(OpenedShell {
            reader,
            writer,
            wait_handle,
            shell,
        })
    })
    .await
    .map_err(io::Error::other)??;
    let (input_tx, mut input_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let mut wait = tokio::task::spawn_blocking(move || wait_for_exit(wait_handle));

    tokio::spawn(async move {
        let mut gate = StartupGate::new(startup, Instant::now());
        let mut pending = PendingInput::default();
        let mut buffer = [0; 8192];
        let mut waited = false;
        let pump = async {
            loop {
                let due = gate.due();
                tokio::select! {
                    status = &mut wait => {
                        waited = true;
                        exit_status(status.map_err(io::Error::other)??)?;
                        break;
                    }
                    output = reader.read(&mut buffer) => match output {
                        Ok(0) => break,
                        Ok(count) => {
                            gate.output_seen(Instant::now());
                            if events_tx.send(TermEvent::Data(buffer[..count].to_vec())).is_err() {
                                break;
                            }
                        }
                        Err(error) if pipe_closed(&error) => break,
                        Err(error) => return Err(error.into()),
                    },
                    input = input_rx.recv() => match input {
                        Some(TermInput::Data(bytes)) => pending.push(normalize_input(&bytes)),
                        Some(TermInput::Resize { rows, cols }) => {
                            let (cols, rows) = size(rows, cols);
                            shell.0.resize(cols, rows).map_err(io::Error::from)?;
                        }
                        None => break,
                    },
                    written = pending.write_next(&mut writer), if pending.has_work() => written?,
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(due.unwrap_or_else(Instant::now))), if due.is_some() => {
                        if let Some(text) = gate.take() {
                            pending.push(text.into_bytes());
                        }
                    }
                }
            }
            Ok(())
        };
        let mut reason: Result<()> = tokio::select! {
            _ = events_tx.closed() => Ok(()),
            outcome = pump => outcome,
        };

        drop(writer);
        // ClosePseudoConsole can wait for output to be consumed on older Windows.
        // Close it on the blocking pool while this task keeps draining the pipe.
        let close = tokio::task::spawn_blocking(move || {
            let killed = shell.0.is_alive();
            drop(shell);
            killed
        });
        let drained = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match reader.read(&mut buffer).await {
                    Ok(0) => return Ok(()),
                    Ok(count) => {
                        // Continue draining even after the UI has gone away.
                        let _ = events_tx.send(TermEvent::Data(buffer[..count].to_vec()));
                    }
                    Err(error) if pipe_closed(&error) => return Ok(()),
                    Err(error) => return Err(error),
                }
            }
        })
        .await;
        if let Ok(Err(error)) = drained {
            if reason.is_ok() {
                reason = Err(error.into());
            }
        }
        drop(reader);
        let killed = match close.await {
            Ok(killed) => killed,
            Err(error) => {
                if reason.is_ok() {
                    reason = Err(io::Error::other(error).into());
                }
                true
            }
        };
        if !waited {
            let status = wait
                .await
                .map_err(io::Error::other)
                .and_then(|status| status);
            let status = status.map_err(Error::from).and_then(|code| {
                if killed {
                    Ok(())
                } else {
                    exit_status(code)
                }
            });
            if reason.is_ok() {
                reason = status;
            }
        }
        let _ = events_tx.send(TermEvent::Closed(
            reason.err().map(|error| error.to_string()),
        ));
    });
    Ok(TermChannel {
        input: input_tx,
        events: events_rx,
    })
}

// A pending write must not stop output reads: the child may be blocked on a full
// output pipe while a large paste fills its input pipe. write() and flush() are
// cancellation safe, so every select iteration can keep serving both sides.
#[derive(Default)]
struct PendingInput {
    chunks: VecDeque<Vec<u8>>,
    offset: usize,
    dirty: bool,
}

impl PendingInput {
    fn push(&mut self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            self.chunks.push_back(bytes);
        }
    }

    fn has_work(&self) -> bool {
        !self.chunks.is_empty() || self.dirty
    }

    async fn write_next(&mut self, writer: &mut File) -> io::Result<()> {
        if let Some(bytes) = self.chunks.front() {
            let count = writer.write(&bytes[self.offset..]).await?;
            if count == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            self.offset += count;
            self.dirty = true;
            if self.offset == bytes.len() {
                self.chunks.pop_front();
                self.offset = 0;
            }
        } else {
            // Tokio files buffer writes; flushing delivers even a single key.
            writer.flush().await?;
            self.dirty = false;
        }
        Ok(())
    }
}

fn process_handle(pid: u32) -> io::Result<OwnedHandle> {
    let handle = unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            0,
            pid,
        )
    };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // OpenProcess returned a new owned handle, released after waiting.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

fn wait_for_exit(handle: OwnedHandle) -> io::Result<u32> {
    let result = unsafe { WaitForSingleObject(handle.as_raw_handle(), INFINITE) };
    if result == WAIT_FAILED {
        return Err(io::Error::last_os_error());
    }
    if result != WAIT_OBJECT_0 {
        return Err(io::Error::other(format!(
            "等待本地终端退出失败（{result}）"
        )));
    }
    let mut code = 0;
    if unsafe { GetExitCodeProcess(handle.as_raw_handle(), &mut code) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(code)
}

fn exit_status(code: u32) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(Error::message(format!("本地终端已退出（{code}）")))
    }
}

fn pipe_closed(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::BrokenPipe || matches!(error.raw_os_error(), Some(232 | 233))
}

fn normalize_input(data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(data.len());
    let mut previous = None;
    for &byte in data {
        if byte != b'\n' || previous != Some(b'\r') {
            bytes.push(if byte == b'\n' { b'\r' } else { byte });
        }
        previous = Some(byte);
    }
    bytes
}
