#![cfg(unix)]

use std::{
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

use xsftp_core::{Core, TermChannel, TermEvent, TermInput, TermRequest, LOCAL_SESSION_ID};

async fn finish(mut channel: TermChannel) -> (String, Option<String>) {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut output = Vec::new();
        loop {
            match channel
                .events
                .recv()
                .await
                .expect("terminal closed without exit event")
            {
                TermEvent::Data(bytes) => output.extend(bytes),
                TermEvent::Closed(reason) => {
                    return (String::from_utf8_lossy(&output).into_owned(), reason);
                }
            }
        }
    })
    .await
    .expect("terminal did not finish")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_session_has_a_real_terminal_in_the_requested_directory_and_resizes() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("文件 it's a directory");
    std::fs::create_dir(&directory).unwrap();
    let core = Core::start(temp.path().join("data")).await.unwrap();
    let mut channel = core
        .open_terminal(
            LOCAL_SESSION_ID,
            TermRequest {
                rows: 24,
                cols: 80,
                work_dir: Some(directory.to_string_lossy().into_owned()),
                startup: Some("printf '\\n__READY__\\n'\n".into()),
            },
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut output = Vec::new();
        loop {
            match channel.events.recv().await.unwrap() {
                TermEvent::Data(bytes) => {
                    output.extend(bytes);
                    if String::from_utf8_lossy(&output).contains("\r\n__READY__\r\n") {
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
    channel
        .input
        .send(TermInput::Data(
            b"printf '\n__CWD__'; pwd; printf '__SIZE__'; stty size; printf '__TTY__'; if test -t 0; then printf yes; fi; printf '\n__FINAL__\n'; exit\r".to_vec(),
        ))
        .unwrap();
    let (output, reason) = finish(channel).await;
    assert_eq!(reason, None, "{output}");
    assert!(
        output.contains(&format!("__CWD__{}", directory.display())),
        "{output}"
    );
    assert!(output.contains("__SIZE__37 103"), "{output}");
    assert!(output.contains("__TTY__yes"), "{output}");
    assert!(output.contains("\r\n__FINAL__\r\n"), "{output}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_startup_command_runs_after_the_prompt_and_preserves_the_last_output() {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start(temp.path().join("data")).await.unwrap();
    let channel = core
        .open_terminal(
            LOCAL_SESSION_ID,
            TermRequest {
                rows: 24,
                cols: 80,
                work_dir: Some("~".into()),
                startup: Some(
                    "printf '\n__HOME__'; pwd; i=0; while test $i -lt 2048; do printf 'output-line\n'; i=$((i+1)); done; printf '\n__LAST_BYTES__\n'; exit\n".into(),
                ),
            },
        )
        .await
        .unwrap();
    let (output, reason) = finish(channel).await;
    assert_eq!(reason, None, "{output}");
    assert!(output.contains(&format!("__HOME__{}", xsftp_core::paths::local_home())));
    assert!(output.contains("\r\n__LAST_BYTES__\r\n"));
    assert!(output.matches("output-line\r\n").count() >= 2048);
}

async fn wait_for_pid(path: &Path) -> String {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(pid) = std::fs::read_to_string(path) {
                if pid.trim().parse::<u32>().is_ok() {
                    return pid.trim().to_owned();
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("shell did not start its foreground process")
}

fn process_running(pid: &str) -> bool {
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        if status
            .rsplit_once(") ")
            .is_some_and(|(_, fields)| fields.starts_with('Z'))
        {
            return false;
        }
    }
    Command::new("kill")
        .args(["-0", pid])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_local_terminal_input_stops_its_shell_and_foreground_job() {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start(temp.path().join("data")).await.unwrap();
    let channel = core
        .open_terminal(
            LOCAL_SESSION_ID,
            TermRequest {
                rows: 24,
                cols: 80,
                work_dir: Some(temp.path().to_string_lossy().into_owned()),
                startup: Some(
                    concat!(r#"printf '%s' $$ > shell.pid; sh -c 'printf "%s" $$ > job.pid; exec sleep 300'"#, "\n").into(),
                ),
            },
        )
        .await
        .unwrap();
    let shell = wait_for_pid(&temp.path().join("shell.pid")).await;
    let job = wait_for_pid(&temp.path().join("job.pid")).await;
    assert!(process_running(&shell));
    assert!(process_running(&job));
    let TermChannel { input, mut events } = channel;
    drop(input);
    tokio::time::timeout(Duration::from_secs(3), async {
        while !matches!(events.recv().await, Some(TermEvent::Closed(_)) | None) {}
    })
    .await
    .expect("terminal did not close");
    assert!(!process_running(&shell), "local shell survived tab closure");
    tokio::time::timeout(Duration::from_secs(2), async {
        while process_running(&job) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("foreground job survived tab closure");
}

#[tokio::test]
async fn opening_a_local_terminal_in_a_missing_directory_reports_an_error() {
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start(temp.path().join("data")).await.unwrap();
    let result = core
        .open_terminal(
            LOCAL_SESSION_ID,
            TermRequest {
                rows: 24,
                cols: 80,
                work_dir: Some(temp.path().join("missing").to_string_lossy().into_owned()),
                startup: None,
            },
        )
        .await;
    assert!(result.is_err());
}
