//! Session list order and the local session's home directory.

use std::sync::Arc;

use xsftp_core::{Core, MoveDirection, NewSession, AUTH_PASSWORD, LOCAL_SESSION_ID, PROTOCOL_SFTP};

async fn core() -> (Arc<Core>, tempfile::TempDir) {
    let guard = tempfile::tempdir().expect("tempdir");
    let core = Core::start(guard.path().join("data")).await.expect("core");
    (core, guard)
}

fn remote(name: &str) -> NewSession {
    NewSession {
        name: name.into(),
        protocol: PROTOCOL_SFTP.into(),
        host: Some("127.0.0.1".into()),
        port: Some(22),
        username: Some("me".into()),
        auth_kind: AUTH_PASSWORD.into(),
        key_path: None,
        secret: None,
        ftp_passive: true,
        ftp_explicit_tls: false,
        home_dir: "~".into(),
    }
}

async fn names(core: &Core) -> Vec<String> {
    core.sessions().await.expect("sessions").into_iter().map(|session| session.name).collect()
}

async fn add(core: &Core, name: &str) -> String {
    core.save_session(None, remote(name)).await.expect("save")
}

#[tokio::test]
async fn new_sessions_go_to_the_end_after_the_local_session() {
    let (core, _guard) = core().await;
    add(&core, "zeta").await;
    add(&core, "alpha").await;
    add(&core, "mid").await;
    assert_eq!(names(&core).await, ["本地", "zeta", "alpha", "mid"]);
    assert_eq!(core.sessions().await.expect("sessions")[0].id, LOCAL_SESSION_ID);
}

#[tokio::test]
async fn sessions_move_up_and_down_and_the_order_is_kept() {
    let (core, _guard) = core().await;
    let a = add(&core, "a").await;
    let b = add(&core, "b").await;
    let c = add(&core, "c").await;

    core.move_session(&c, MoveDirection::Up).await.expect("move");
    assert_eq!(names(&core).await, ["本地", "a", "c", "b"]);
    core.move_session(&a, MoveDirection::Down).await.expect("move");
    assert_eq!(names(&core).await, ["本地", "c", "a", "b"]);

    // Edits and a restart-like reload do not disturb the order.
    core.save_session(Some(b.clone()), remote("b2")).await.expect("rename");
    assert_eq!(names(&core).await, ["本地", "c", "a", "b2"]);
}

#[tokio::test]
async fn the_local_session_stays_first_and_edges_do_nothing() {
    let (core, _guard) = core().await;
    let a = add(&core, "a").await;
    let b = add(&core, "b").await;

    core.move_session(&a, MoveDirection::Up).await.expect("no-op below local");
    core.move_session(&b, MoveDirection::Down).await.expect("no-op at the end");
    core.move_session(LOCAL_SESSION_ID, MoveDirection::Down).await.expect("local never moves");
    core.move_session("missing", MoveDirection::Up).await.expect("unknown id");
    assert_eq!(names(&core).await, ["本地", "a", "b"]);
}

#[tokio::test]
async fn deleting_a_session_leaves_the_rest_in_order() {
    let (core, _guard) = core().await;
    add(&core, "a").await;
    let b = add(&core, "b").await;
    add(&core, "c").await;
    core.delete_session(&b).await.expect("delete");
    assert_eq!(names(&core).await, ["本地", "a", "c"]);
    add(&core, "d").await;
    assert_eq!(names(&core).await, ["本地", "a", "c", "d"]);
}

#[tokio::test]
async fn the_local_home_can_be_changed_to_an_existing_directory() {
    let (core, guard) = core().await;
    let target = guard.path().join("projects");
    std::fs::create_dir_all(target.join("inner")).expect("mkdir");
    let text = target.to_string_lossy().into_owned();

    assert_eq!(core.set_local_home(&format!("  {text}  ")).await.expect("set"), text);
    let local = core.sessions().await.expect("sessions").remove(0);
    assert_eq!(local.id, LOCAL_SESSION_ID);
    assert_eq!(local.home_dir, text);
    assert_eq!(core.resolve_home(LOCAL_SESSION_ID, &local.home_dir).await.expect("resolve"), text);

    // New windows start in the configured directory.
    let window = core.create_window().await.expect("window");
    assert_eq!(window.tabs[0].path.as_deref(), Some(text.as_str()));

    // `~` goes back to the user's home directory.
    assert_eq!(core.set_local_home("").await.expect("reset"), "~");
    assert_eq!(core.sessions().await.expect("sessions")[0].home_dir, "~");
}

#[tokio::test]
async fn a_bad_local_home_is_rejected_and_the_old_one_is_kept() {
    let (core, guard) = core().await;
    let file = guard.path().join("file.txt");
    std::fs::write(&file, "x").expect("write");

    let missing = guard.path().join("missing");
    for bad in [missing.to_string_lossy().into_owned(), file.to_string_lossy().into_owned(), "relative/dir".into()] {
        assert!(core.set_local_home(&bad).await.is_err(), "{bad} should be refused");
    }
    assert_eq!(core.sessions().await.expect("sessions")[0].home_dir, "~");
}

#[tokio::test]
async fn non_ssh_terminals_are_rejected_before_resolving_a_network_home() {
    let (core, _guard) = core().await;
    let ftp = NewSession { protocol: xsftp_core::PROTOCOL_FTP.into(), ..remote("ftp") };
    let ftp_id = core.save_session(None, ftp).await.expect("save ftp");
    for id in [LOCAL_SESSION_ID, ftp_id.as_str()] {
        let request = xsftp_core::TermRequest { rows: 24, cols: 80, work_dir: Some("~/projects".into()), startup: None };
        let err = core.open_terminal(id, request).await.err().expect("unsupported terminal");
        assert_eq!(err.to_string(), "a terminal needs an sftp (ssh) session");
    }
}

#[tokio::test]
async fn non_ssh_monitors_are_rejected_before_connecting() {
    let (core, _guard) = core().await;
    let ftp = core.save_session(None, NewSession { protocol: xsftp_core::PROTOCOL_FTP.into(), ..remote("ftp-monitor") }).await.unwrap();
    for id in [LOCAL_SESSION_ID, ftp.as_str()] {
        assert!(matches!(core.open_monitor(id).await, Err(xsftp_core::Error::MonitorUnsupported)));
    }
}
