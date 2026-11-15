//! Run the application's SFTP paths against explicitly pinned test servers.
//! XSFTP_INTEGRATION_PASSWORD=... cargo run -p xsftp-core --example sftp_integration
//! -- HOST=SHA256:... HOST=SHA256:... [HOST=SHA256:...]
//! Uses a temporary application database and private remote scratch directories.

use std::error::Error;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;
use xsftp_core::fs::{remove_tree, RemoteFs};
use xsftp_core::{
    task_is_finished, ClipItem, ClipOp, Core, HostKeyInfo, NewSession, Secrets, Session,
    AUTH_PASSWORD, PROTOCOL_SFTP, TASK_COMPLETED, TASK_FAILED, TASK_SKIPPED,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct Remote {
    session: Session,
    fs: Arc<dyn RemoteFs>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let pins: Vec<_> = std::env::args().skip(1).collect();
    if pins.len() < 2 {
        return Err("provide at least two HOST=SHA256:... arguments".into());
    }
    let password = std::env::var("XSFTP_INTEGRATION_PASSWORD")?;
    let user = std::env::var("XSFTP_INTEGRATION_USER").unwrap_or_else(|_| "ubuntu".into());
    let temporary = tempfile::tempdir()?;
    let core = Core::start(temporary.path().join("app")).await?;
    // Force encrypted temporary storage without modifying the process environment
    // or the user's desktop keyring. Core can load these encrypted credentials.
    let secrets = Secrets::file_only(&core.data_dir)?;
    let root = format!("/tmp/xsftp-adaptive-integration-{}", uuid::Uuid::new_v4());
    let mut remotes = Vec::new();
    let started = Instant::now();
    let outcome: Result<()> = async {
        for pin in pins {
            let (host, fingerprint) = pin.split_once('=').ok_or("expected HOST=SHA256:...")?;
            if !fingerprint.starts_with("SHA256:") {
                return Err("a pinned SHA256 host fingerprint is required".into());
            }
            let id = uuid::Uuid::new_v4().to_string();
            let stored = secrets.store(&id, &password)?;
            core.db
                .insert_session(
                    &id,
                    &NewSession {
                        name: format!("integration-{host}"),
                        protocol: PROTOCOL_SFTP.into(),
                        host: Some(host.into()),
                        port: Some(22),
                        username: Some(user.clone()),
                        auth_kind: AUTH_PASSWORD.into(),
                        key_path: None,
                        secret: None,
                        ftp_passive: true,
                        ftp_explicit_tls: false,
                        home_dir: root.clone(),
                    },
                    Some((stored.keyring_id, stored.secret_blob)),
                )
                .await?;
            core.trust_host(&HostKeyInfo {
                host: host.into(),
                port: 22,
                fingerprint: fingerprint.into(),
                key_type: "pinned fingerprint".into(),
                public_key: String::new(),
            })
            .await?;
            let session = core.db.session(&id).await?;
            let fs = core.registry.transfer(&session).await?;
            fs.mkdir(&root).await?;
            eprintln!("scratch {host}:{root}");
            remotes.push(Remote { session, fs });
        }

        let payload: Vec<_> = (0..128 * 1024 + 19)
            .map(|i| ((i * 31 + i / 257) % 251) as u8)
            .collect();
        let local = temporary.path().join("payload.bin");
        tokio::fs::write(&local, &payload).await?;
        core.import_local_paths(&[local], &remotes[0].session.id, &root)
            .await?;
        wait_tasks(&core).await?;
        verify(&core, &remotes[0], &format!("{root}/payload.bin"), &payload).await?;
        passed("local_upload_and_open_download");

        for pair in remotes.windows(2) {
            let source = &pair[0];
            let target = &pair[1];
            let item = ClipItem {
                session_id: source.session.id.clone(),
                path: format!("{root}/payload.bin"),
                name: "payload.bin".into(),
                is_dir: false,
                size: Some(payload.len() as u64),
            };
            core.transfer(ClipOp::Copy, &[item], &target.session.id, &root)
                .await?;
            wait_tasks(&core).await?;
            verify(&core, target, &format!("{root}/payload.bin"), &payload).await?;
            passed(&format!(
                "relay_{}_to_{}",
                source.session.endpoint(),
                target.session.endpoint()
            ));
        }

        let first = &remotes[0];
        for name in ["copy", "move"] {
            core.mkdir(&first.session.id, &root, name).await?;
        }
        let mut item = ClipItem {
            session_id: first.session.id.clone(),
            path: format!("{root}/payload.bin"),
            name: "payload.bin".into(),
            is_dir: false,
            size: Some(payload.len() as u64),
        };
        core.transfer(
            ClipOp::Copy,
            &[item.clone()],
            &first.session.id,
            &format!("{root}/copy"),
        )
        .await?;
        wait_tasks(&core).await?;
        verify(&core, first, &format!("{root}/copy/payload.bin"), &payload).await?;
        item.path = format!("{root}/copy/payload.bin");
        core.transfer(
            ClipOp::Cut,
            &[item.clone()],
            &first.session.id,
            &format!("{root}/move"),
        )
        .await?;
        wait_tasks(&core).await?;
        if first.fs.stat(&item.path).await.is_ok() {
            return Err("move kept source".into());
        }
        verify(&core, first, &format!("{root}/move/payload.bin"), &payload).await?;
        passed("same_server_copy_and_rename_move");

        let last = remotes.last().unwrap();
        core.create_file(&last.session.id, &root, "editor.txt")
            .await?;
        let text_path = format!("{root}/editor.txt");
        let text = "adaptive SFTP\n编辑器保存和读取\n";
        core.save_text(&last.session.id, &text_path, text).await?;
        wait_tasks(&core).await?;
        let loaded = core
            .read_text(
                &last.session.id,
                &text_path,
                &AtomicU64::new(0),
                &AtomicU64::new(0),
                &CancellationToken::new(),
            )
            .await?;
        if loaded != text {
            return Err("editor content differs".into());
        }
        last.fs.write_at(&text_path, 0, b"ADAPTIVE").await?;
        if last.fs.read_at(&text_path, 0, 8).await? != b"ADAPTIVE" {
            return Err("range content differs".into());
        }
        core.rename(&last.session.id, &text_path, "renamed.txt")
            .await?;
        if !core
            .list_dir(&last.session.id, &root)
            .await?
            .iter()
            .any(|entry| entry.name == "renamed.txt")
        {
            return Err("renamed file absent from listing".into());
        }
        passed("editor_create_save_read_range_access_and_metadata");

        let tree = temporary.path().join("tree");
        tokio::fs::create_dir_all(tree.join("nested/empty")).await?;
        tokio::fs::write(tree.join("nested/file.txt"), b"nested payload").await?;
        tokio::fs::write(tree.join("empty.txt"), b"").await?;
        core.import_local_paths(&[tree], &last.session.id, &root)
            .await?;
        wait_tasks(&core).await?;
        verify(
            &core,
            last,
            &format!("{root}/tree/nested/file.txt"),
            b"nested payload",
        )
        .await?;
        if !last
            .fs
            .stat(&format!("{root}/tree/nested/empty"))
            .await?
            .is_dir
        {
            return Err("empty directory missing".into());
        }
        if last.fs.stat(&format!("{root}/tree/empty.txt")).await?.size != Some(0) {
            return Err("empty file differs".into());
        }
        passed("directory_tasks_and_empty_files");
        Ok(())
    }
    .await;

    // Stop any failed run's remaining workers before deleting only our own tree.
    if outcome.is_err() {
        for task in core.db.list_tasks().await? {
            if !task_is_finished(&task.status) {
                core.cancel_task(&task.id).await?;
            }
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let mut cleanup_error = None;
    for remote in &remotes {
        // A cancelled data channel is deliberately retired; acquire a fresh one.
        let cleanup = async {
            let fs = core.registry.transfer(&remote.session).await?;
            remove_tree(fs.as_ref(), &root, true).await
        }
        .await;
        match cleanup {
            Ok(()) => eprintln!("cleaned {}:{root}", remote.session.endpoint()),
            Err(error) => {
                eprintln!(
                    "cleanup failed {}:{root}: {error}",
                    remote.session.endpoint()
                );
                cleanup_error = Some(error);
            }
        }
        core.registry.invalidate(&remote.session.id);
    }
    outcome?;
    if let Some(error) = cleanup_error {
        return Err(error.into());
    }
    println!(
        "{}",
        serde_json::json!({ "case": "application_sftp_integration", "passed": true, "servers": remotes.len(), "elapsed_seconds": started.elapsed().as_secs_f64(), "scratch_cleaned": true })
    );
    Ok(())
}

async fn wait_tasks(core: &Core) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(180), async {
        loop {
            let tasks = core.db.list_tasks().await?;
            for task in &tasks {
                if matches!(task.status.as_str(), TASK_FAILED | TASK_SKIPPED) {
                    return Err(
                        format!("task {}: {} {:?}", task.id, task.status, task.error).into(),
                    );
                }
            }
            if !tasks.is_empty() && tasks.iter().all(|task| task.status == TASK_COMPLETED) {
                return Ok(());
            }
            if core.prompt().is_some() {
                return Err("unexpected task prompt".into());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?
}

async fn verify(core: &Core, remote: &Remote, path: &str, expected: &[u8]) -> Result<()> {
    let temporary = tempfile::NamedTempFile::new()?;
    core.download_open(
        &remote.session.id,
        path,
        temporary.path(),
        &AtomicU64::new(0),
        &AtomicU64::new(0),
        &CancellationToken::new(),
    )
    .await?;
    if tokio::fs::read(temporary.path()).await? != expected {
        return Err(format!("content differs: {path}").into());
    }
    Ok(())
}

fn passed(case: &str) {
    println!("{}", serde_json::json!({ "case": case, "passed": true }));
}
