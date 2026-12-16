#![cfg(windows)]

use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    time::Duration,
};

use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
};
use xsftp_core::{terminal::open_local, TermChannel, TermEvent, TermInput, TermRequest};

fn quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

fn request(directory: &Path, startup: String) -> TermRequest {
    TermRequest {
        rows: 24,
        cols: 120,
        work_dir: Some(directory.to_string_lossy().into_owned()),
        startup: Some(startup),
    }
}

async fn finish(
    mut events: tokio::sync::mpsc::UnboundedReceiver<TermEvent>,
) -> (String, Option<String>) {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut output = Vec::new();
        loop {
            match events
                .recv()
                .await
                .expect("terminal omitted its exit event")
            {
                TermEvent::Data(bytes) => output.extend(bytes),
                TermEvent::Closed(reason) => {
                    return (String::from_utf8_lossy(&output).into_owned(), reason);
                }
            }
        }
    })
    .await
    .expect("terminal did not close")
}

async fn read_pid(path: &Path) -> u32 {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(value) = tokio::fs::read_to_string(path).await {
                if let Ok(pid) = value.trim().parse() {
                    return pid;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("PowerShell did not write its PID")
}

fn process_handle(pid: u32) -> OwnedHandle {
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    assert!(!handle.is_null(), "{}", std::io::Error::last_os_error());
    unsafe { OwnedHandle::from_raw_handle(handle) }
}

async fn assert_exited(handle: OwnedHandle) {
    let result = tokio::task::spawn_blocking(move || unsafe {
        WaitForSingleObject(handle.as_raw_handle(), 10_000)
    })
    .await
    .unwrap();
    assert_eq!(result, WAIT_OBJECT_0, "terminal process survived closing");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conpty_preserves_directory_resizes_accepts_input_and_drains_final_output() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("文件 it's a directory");
    std::fs::create_dir(&directory).unwrap();
    let mut channel = open_local(request(
        &directory,
        "[Console]::WriteLine(('__READY'+'__'))\n".into(),
    ))
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut output = Vec::new();
        loop {
            match channel.events.recv().await.unwrap() {
                TermEvent::Data(bytes) => {
                    output.extend(bytes);
                    if String::from_utf8_lossy(&output).contains("__READY__") {
                        break;
                    }
                }
                TermEvent::Closed(reason) => panic!("shell exited before its prompt: {reason:?}"),
            }
        }
    })
    .await
    .expect("shell did not show its prompt");
    channel
        .input
        .send(TermInput::Resize {
            rows: 37,
            cols: 103,
        })
        .unwrap();
    let cwd = directory.join("cwd.txt");
    let dimensions = directory.join("size.txt");
    let command = format!(
        "[IO.File]::WriteAllText({}, (Get-Location).Path); [IO.File]::WriteAllText({}, ('{{0}} {{1}}' -f [Console]::WindowHeight, [Console]::WindowWidth)); 1..2048 | ForEach-Object {{ [Console]::WriteLine('drain-output') }}; [Console]::WriteLine(('__FINAL'+'__')); exit 0\r\n",
        quote(&cwd), quote(&dimensions),
    );
    channel
        .input
        .send(TermInput::Data(command.into_bytes()))
        .unwrap();
    let (output, reason) = finish(channel.events).await;
    assert_eq!(reason, None, "{output}");
    assert_eq!(
        std::fs::read_to_string(cwd).unwrap(),
        directory.to_string_lossy()
    );
    assert_eq!(std::fs::read_to_string(dimensions).unwrap(), "37 103");
    assert!(
        output.contains("__FINAL__"),
        "last output was lost: {output}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_either_channel_stops_the_shell_and_busy_foreground_child_during_a_large_paste() {
    for close_events in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let parent_pid = temp.path().join("parent.pid");
        let child_pid = temp.path().join("child.pid");
        let script = temp.path().join("busy child.ps1");
        let contents = format!(
            "[IO.File]::WriteAllText({}, $PID.ToString()); while ($true) {{ [Console]::WriteLine(('x' * 8192)); Start-Sleep -Milliseconds 1 }}",
            quote(&child_pid),
        );
        // Windows PowerShell 5 reads UTF-8 scripts reliably with a BOM.
        let mut bytes = vec![0xef, 0xbb, 0xbf];
        bytes.extend(contents.as_bytes());
        std::fs::write(&script, bytes).unwrap();
        let command = format!(
            "[IO.File]::WriteAllText({}, $PID.ToString()); & powershell.exe -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File {}\n",
            quote(&parent_pid), quote(&script),
        );
        let TermChannel { input, events } =
            open_local(request(temp.path(), command)).await.unwrap();
        let parent = process_handle(read_pid(&parent_pid).await);
        let child = process_handle(read_pid(&child_pid).await);
        input
            .send(TermInput::Data(vec![b'x'; 4 * 1024 * 1024]))
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        if close_events {
            drop(events);
            // Keep input alive to verify output closure alone cancels the task.
            assert_exited(parent).await;
            assert_exited(child).await;
            drop(input);
        } else {
            drop(input);
            let (_, reason) = finish(events).await;
            assert_eq!(reason, None);
            assert_exited(parent).await;
            assert_exited(child).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nonzero_exit_is_reported() {
    let temp = tempfile::tempdir().unwrap();
    let channel = open_local(request(temp.path(), "exit 17\n".into()))
        .await
        .unwrap();
    let (_, reason) = finish(channel.events).await;
    assert!(reason.is_some_and(|reason| reason.contains("17")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_directory_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let result = open_local(request(&temp.path().join("missing"), String::new())).await;
    assert!(result.is_err());
}
