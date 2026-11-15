//! Against a private loopback OpenSSH server: ROOT PORT USER HOST_FINGERPRINT
//! ROOT/client is an unencrypted test key. ROOT/files/source must contain sub/a.
//! ROOT/move-destination can point to a scratch directory on another filesystem.
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use xsftp_core::{
    ClipItem, ClipOp, Core, HostKeyInfo, NewSession, Reply, Secrets, Session, AUTH_PRIVATE_KEY,
    PROTOCOL_SFTP, TASK_COMPLETED, TASK_FAILED, TASK_SKIPPED,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

async fn transfer(
    core: &Core,
    session: &Session,
    from: &Path,
    to: &Path,
    directory: bool,
    moving: bool,
) -> Result<()> {
    let before = core.db.list_tasks().await?.len();
    core.transfer(
        if moving { ClipOp::Cut } else { ClipOp::Copy },
        &[ClipItem {
            session_id: session.id.clone(),
            path: from.to_string_lossy().into_owned(),
            name: from.file_name().unwrap().to_string_lossy().into_owned(),
            is_dir: directory,
            size: None,
        }],
        &session.id,
        &to.to_string_lossy(),
    )
    .await?;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(prompt) = core.prompt() {
                core.answer(&prompt.task_id, Reply::Overwrite, true);
            }
            let tasks = core.db.list_tasks().await.unwrap();
            assert_eq!(tasks.len(), before + 1, "directory must remain one task");
            assert!(tasks.iter().all(|task| task.parent_id.is_none()));
            assert!(
                !tasks
                    .iter()
                    .any(|task| matches!(task.status.as_str(), TASK_FAILED | TASK_SKIPPED)),
                "{tasks:?}"
            );
            if tasks.iter().all(|task| task.status == TASK_COMPLETED) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let root = Path::new(&args[0]);
    let port: u16 = args[1].parse()?;
    let core = Core::start(root.join("app")).await?;
    let secret = Secrets::file_only(&core.data_dir)?.store("test", "")?;
    core.db
        .insert_session(
            "test",
            &NewSession {
                name: "loopback".into(),
                protocol: PROTOCOL_SFTP.into(),
                host: Some("127.0.0.1".into()),
                port: Some(port),
                username: Some(args[2].clone()),
                auth_kind: AUTH_PRIVATE_KEY.into(),
                key_path: Some(root.join("client").to_string_lossy().into_owned()),
                secret: None,
                ftp_passive: true,
                ftp_explicit_tls: false,
                home_dir: "~".into(),
            },
            Some((secret.keyring_id, secret.secret_blob)),
        )
        .await?;
    core.trust_host(&HostKeyInfo {
        host: "127.0.0.1".into(),
        port,
        fingerprint: args[3].clone(),
        key_type: "ssh-ed25519".into(),
        public_key: String::new(),
    })
    .await?;
    let session = core.db.session("test").await?;
    let files = root.join("files");
    transfer(
        &core,
        &session,
        &files.join("source"),
        &files.join("dest"),
        true,
        false,
    )
    .await?;
    assert_eq!(
        tokio::fs::read(files.join("dest/source/sub/a")).await?,
        b"server-side bytes"
    );
    assert!(files.join("dest/source/link").is_symlink());
    println!("PASS directory copy: one task, preserve symlinks");
    transfer(
        &core,
        &session,
        &files.join("source/sub/a"),
        &files.join("dest"),
        false,
        false,
    )
    .await?;
    assert_eq!(
        tokio::fs::read(files.join("dest/a")).await?,
        b"server-side bytes"
    );
    println!("PASS file copy on the server");
    transfer(
        &core,
        &session,
        &files.join("source"),
        &files.join("dest"),
        true,
        false,
    )
    .await?;
    println!("PASS directory merge and overwrite: still one task");
    transfer(
        &core,
        &session,
        &files.join("source"),
        &files.join("dest"),
        true,
        true,
    )
    .await?;
    assert!(!files.join("source").exists());
    assert!(files.join("dest/source/link").is_symlink());
    println!("PASS merged move preserves links and completes in one task");
    transfer(
        &core,
        &session,
        &files.join("dest/source"),
        &root.join("move-destination"),
        true,
        true,
    )
    .await?;
    assert!(!files.join("dest/source").exists());
    assert_eq!(
        tokio::fs::read(root.join("move-destination/source/sub/a")).await?,
        b"server-side bytes"
    );
    println!("PASS directory move across filesystems: one task");

    let ready = root.join("ready");
    let forbidden = root.join("cancelled-command-must-not-finish");
    let command = format!(
        "touch -- {}; sleep 2; touch -- {}",
        xsftp_core::terminal::shell_quote(&ready.to_string_lossy()),
        xsftp_core::terminal::shell_quote(&forbidden.to_string_lossy())
    );
    let worker_core = Arc::clone(&core);
    let worker_session = session.clone();
    let worker = tokio::spawn(async move {
        worker_core
            .registry
            .exec_sftp(&worker_session, &command)
            .await
    });
    let browse = core.registry.browse(&session).await?;
    tokio::time::timeout(Duration::from_secs(5), async {
        while browse.stat(&ready.to_string_lossy()).await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    worker.abort();
    let _ = worker.await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(
        !forbidden.exists(),
        "cancellation must terminate the remote process group"
    );
    println!("PASS cancellation stops the remote command");
    Ok(())
}
