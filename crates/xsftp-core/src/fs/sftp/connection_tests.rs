//! Exercise reconnects and overwrite tasks through real loopback SSH connections.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::server::{self, Server as _, Session as ServerSession};
use russh::{Channel, ChannelId, Disconnect, Pty};
use tokio::net::TcpListener;

use super::*;
use crate::{
    ClipItem, ClipOp, Core, NewSession, Reply, Session, AUTH_PASSWORD, TASK_CANCELLED,
    TASK_COMPLETED, TASK_PAUSED,
};

use super::test_wire as wire;

#[derive(Default)]
struct State {
    files: Arc<wire::State>,
    connections: Mutex<Vec<server::Handle>>,
    commands: Mutex<Vec<String>>,
    sftp_channels: AtomicUsize,
    deny_commands: AtomicBool,
    copy_commands: AtomicUsize,
    move_commands: AtomicUsize,
}

fn seed_tree(fx: &Fixture, source: &str) {
    fx.state.files.dirs.lock().unwrap().extend([
        source.into(),
        format!("{source}/sub"),
        "/home/test/dest".into(),
    ]);
    fx.state
        .files
        .files
        .lock()
        .unwrap()
        .insert(format!("{source}/a.txt"), b"new a".to_vec());
    fx.state
        .files
        .files
        .lock()
        .unwrap()
        .insert(format!("{source}/sub/中文.txt"), b"new b".to_vec());
}

async fn queue_same_machine(fx: &Fixture, path: &str, directory: bool, moving: bool) -> String {
    let item = ClipItem {
        session_id: "test".into(),
        path: path.into(),
        name: paths::file_name(PROTOCOL_SFTP, path),
        is_dir: directory,
        size: None,
    };
    fx.core
        .transfer(
            if moving { ClipOp::Cut } else { ClipOp::Copy },
            &[item],
            "test",
            "/home/test/dest",
        )
        .await
        .unwrap();
    let tasks = fx.core.db.list_tasks().await.unwrap();
    assert_eq!(tasks.len(), 1);
    tasks[0].id.clone()
}

async fn settle_same_machine(fx: &Fixture, id: &str, reply: Reply) -> String {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Some(prompt) = fx.core.prompt() {
                fx.core.answer(&prompt.task_id, reply, false);
            }
            let task = fx.core.db.task(id).await.unwrap();
            assert_ne!(task.status, crate::TASK_FAILED, "{task:?}");
            if matches!(task.status.as_str(), TASK_COMPLETED | crate::TASK_SKIPPED) {
                break task.status;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expanded_transfers_only_invalidate_the_listings_that_change() {
    for moving in [false, true] {
        let fx = fixture().await;
        let core = &fx.core;
        let local = core.db.session(crate::LOCAL_SESSION_ID).await.unwrap();
        let folder = fx.dir.path().join("photos");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("one.jpg"), b"new").unwrap();
        // Hold the child at a conflict so we can inspect the parent separately.
        fx.state
            .files
            .files
            .lock()
            .unwrap()
            .insert("/home/test/photos/one.jpg".into(), b"old".to_vec());
        let local_watch =
            |path: &std::path::Path| core.engine.watch_directory(&local, &path.to_string_lossy());
        let remote_watch = |path: &str| core.engine.watch_directory(&fx.session, path);
        let source = local_watch(fx.dir.path());
        let source_inside = local_watch(&folder);
        let destination = remote_watch("/home/test/");
        let unrelated = remote_watch("/home");
        let generation = core.browse_generation();
        let item = ClipItem {
            session_id: local.id.clone(),
            path: folder.to_string_lossy().into_owned(),
            name: "photos".into(),
            is_dir: true,
            size: None,
        };
        let op = if moving { ClipOp::Cut } else { ClipOp::Copy };
        core.transfer(op, &[item], "test", "/home/test")
            .await
            .unwrap();
        let prompt = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(prompt) = core.prompt() {
                    break prompt;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(destination.has_changed());
        assert!(!source.has_changed());
        assert!(!source_inside.has_changed());
        let parent = remote_watch("/home/test");
        let inside = remote_watch("/home/test/photos");
        core.answer(&prompt.task_id, Reply::Overwrite, false);
        wait_status(&fx, &prompt.task_id, TASK_COMPLETED).await;
        if moving {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !source.has_changed() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
        }
        assert!(inside.has_changed());
        assert!(!parent.has_changed());
        assert!(!unrelated.has_changed());
        assert_eq!(source.has_changed(), moving);
        assert_eq!(source_inside.has_changed(), moving);
        assert_eq!(folder.exists(), !moving);
        assert_eq!(core.browse_generation(), generation);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_machine_directory_copies_and_moves_use_one_task_and_no_client_file_data() {
    for moving in [false, true] {
        let fx = fixture().await;
        let source = "/home/test/source q' $(ignored)";
        seed_tree(&fx, source);
        let id = queue_same_machine(&fx, source, true, moving).await;
        assert_eq!(
            settle_same_machine(&fx, &id, Reply::Overwrite).await,
            TASK_COMPLETED
        );
        let target = format!(
            "/home/test/dest/{}",
            paths::file_name(PROTOCOL_SFTP, source)
        );
        assert_eq!(
            fx.state.files.files.lock().unwrap()[&format!("{target}/sub/中文.txt")],
            b"new b"
        );
        assert_eq!(
            fx.state.files.dirs.lock().unwrap().contains(source),
            !moving
        );
        assert_eq!(fx.state.files.read_requests.load(Ordering::SeqCst), 0);
        assert_eq!(fx.state.files.write_requests.load(Ordering::SeqCst), 0);
        let tasks = fx.core.db.list_tasks().await.unwrap();
        assert_eq!(tasks.len(), 1);
        assert!(tasks[0].parent_id.is_none());
        if !moving {
            assert_eq!(fx.state.copy_commands.load(Ordering::SeqCst), 1);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn directory_merges_keep_conflict_choices_and_do_not_create_child_tasks() {
    for reply in [Reply::Skip, Reply::Rename, Reply::Overwrite] {
        let fx = fixture().await;
        seed_tree(&fx, "/home/test/source");
        fx.state
            .files
            .dirs
            .lock()
            .unwrap()
            .insert("/home/test/dest/source".into());
        fx.state
            .files
            .files
            .lock()
            .unwrap()
            .insert("/home/test/dest/source/a.txt".into(), b"old a".to_vec());
        let id = queue_same_machine(&fx, "/home/test/source", true, true).await;
        let status = settle_same_machine(&fx, &id, reply).await;
        assert_eq!(
            status,
            if reply == Reply::Skip {
                crate::TASK_SKIPPED
            } else {
                TASK_COMPLETED
            }
        );
        assert_eq!(
            fx.state.files.files.lock().unwrap()["/home/test/dest/source/sub/中文.txt"],
            b"new b"
        );
        assert_eq!(
            fx.state
                .files
                .dirs
                .lock()
                .unwrap()
                .contains("/home/test/source"),
            reply == Reply::Skip
        );
        let tasks = fx.core.db.list_tasks().await.unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].dest_path, "/home/test/dest/source");
        assert_eq!(fx.state.files.read_requests.load(Ordering::SeqCst), 0);
        assert_eq!(fx.state.files.write_requests.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sftp_only_accounts_keep_the_compatible_copy_inside_one_directory_task() {
    let fx = fixture().await;
    seed_tree(&fx, "/home/test/source");
    fx.state.deny_commands.store(true, Ordering::SeqCst);
    let id = queue_same_machine(&fx, "/home/test/source", true, false).await;
    assert_eq!(
        settle_same_machine(&fx, &id, Reply::Overwrite).await,
        TASK_COMPLETED
    );
    assert_eq!(
        fx.state.files.files.lock().unwrap()["/home/test/dest/source/sub/中文.txt"],
        b"new b"
    );
    assert_eq!(fx.core.db.list_tasks().await.unwrap().len(), 1);
    assert!(fx.state.files.read_requests.load(Ordering::SeqCst) > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_machine_file_copies_and_cross_filesystem_moves_stay_on_the_server() {
    for moving in [false, true] {
        let fx = fixture().await;
        fx.state
            .files
            .dirs
            .lock()
            .unwrap()
            .insert("/home/test/dest".into());
        fx.state
            .files
            .files
            .lock()
            .unwrap()
            .insert(TARGET.into(), b"server bytes".to_vec());
        if moving {
            fx.state
                .files
                .deny_rename
                .lock()
                .unwrap()
                .insert(TARGET.into());
        }
        let id = queue_same_machine(&fx, TARGET, false, moving).await;
        assert_eq!(
            settle_same_machine(&fx, &id, Reply::Overwrite).await,
            TASK_COMPLETED
        );
        assert_eq!(
            fx.state.files.files.lock().unwrap()["/home/test/dest/fastdesk-server"],
            b"server bytes"
        );
        assert_eq!(
            fx.state.files.files.lock().unwrap().contains_key(TARGET),
            !moving
        );
        assert_eq!(fx.state.files.read_requests.load(Ordering::SeqCst), 0);
        assert_eq!(fx.state.files.write_requests.load(Ordering::SeqCst), 0);
        assert_eq!(
            if moving {
                fx.state.move_commands.load(Ordering::SeqCst)
            } else {
                fx.state.copy_commands.load(Ordering::SeqCst)
            },
            1
        );
    }
}

struct Server(Arc<State>);
struct Client {
    state: Arc<State>,
    channels: HashMap<ChannelId, Channel<server::Msg>>,
}

impl server::Server for Server {
    type Handler = Client;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Client {
        Client {
            state: Arc::clone(&self.0),
            channels: HashMap::new(),
        }
    }
}

impl server::Handler for Client {
    type Error = russh::Error;

    async fn auth_password(
        &mut self,
        _: &str,
        _: &str,
    ) -> std::result::Result<server::Auth, Self::Error> {
        Ok(server::Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        session: &mut ServerSession,
    ) -> std::result::Result<(), Self::Error> {
        self.state
            .connections
            .lock()
            .unwrap()
            .push(session.handle());
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut ServerSession,
    ) -> std::result::Result<(), Self::Error> {
        assert_eq!(name, "sftp");
        self.state.sftp_channels.fetch_add(1, Ordering::SeqCst);
        session.channel_success(channel)?;
        let channel = self.channels.remove(&channel).unwrap();
        let state = Arc::clone(&self.state.files);
        tokio::spawn(wire::serve(
            channel.into_stream(),
            wire::PeerConfig {
                network: wire::Network {
                    latency: Duration::from_millis(5),
                    bytes_per_second: 8 * 1024 * 1024,
                },
                ..Default::default()
            },
            state,
        ));
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _: &str,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut ServerSession,
    ) -> std::result::Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut ServerSession,
    ) -> std::result::Result<(), Self::Error> {
        self.state
            .commands
            .lock()
            .unwrap()
            .push(String::from_utf8(data.to_vec()).unwrap());
        session.channel_success(channel)?;
        let command = std::str::from_utf8(data).unwrap();
        if command.starts_with("command -v cp ") {
            session.exit_status_request(
                channel,
                if self.state.deny_commands.load(Ordering::SeqCst) {
                    126
                } else {
                    0
                },
            )?;
            session.eof(channel)?;
            session.close(channel)?;
            return Ok(());
        }
        if command.starts_with("cp ") || command.starts_with("mv ") {
            // Let a real POSIX shell parse the production quoting, while file
            // operations themselves stay in the SFTP peer's private map.
            let parsed = std::process::Command::new("sh")
                .args(["-c", &format!("set -- {command}; printf '%s\\0' \"$@\"")])
                .output()
                .unwrap();
            assert!(parsed.status.success());
            let words: Vec<_> = parsed
                .stdout
                .split(|b| *b == 0)
                .filter(|s| !s.is_empty())
                .map(|s| String::from_utf8(s.to_vec()).unwrap())
                .collect();
            assert_eq!(words.len(), 5);
            assert_eq!(words[2], "--");
            let from = &words[3];
            let to = &words[4];
            let moving = words[0] == "mv";
            if moving {
                self.state.move_commands.fetch_add(1, Ordering::SeqCst);
            } else {
                self.state.copy_commands.fetch_add(1, Ordering::SeqCst);
            }
            let mut files = self.state.files.files.lock().unwrap();
            let mut dirs = self.state.files.dirs.lock().unwrap();
            let exists = files.contains_key(from) || dirs.contains(from);
            if let Some(bytes) = files.get(from).cloned() {
                files.insert(to.clone(), bytes);
                if moving {
                    files.remove(from);
                }
            } else if dirs.contains(from) {
                let prefix = format!("{}/", from.trim_end_matches('/'));
                let children: Vec<_> = files
                    .iter()
                    .filter(|(p, _)| p.starts_with(&prefix))
                    .map(|(p, bytes)| (p.clone(), bytes.clone()))
                    .collect();
                for (path, bytes) in children {
                    files.insert(format!("{to}{}", &path[from.len()..]), bytes);
                    if moving {
                        files.remove(&path);
                    }
                }
                let children: Vec<_> = dirs
                    .iter()
                    .filter(|p| **p == *from || p.starts_with(&prefix))
                    .cloned()
                    .collect();
                for path in children {
                    dirs.insert(format!("{to}{}", &path[from.len()..]));
                    if moving {
                        dirs.remove(&path);
                    }
                }
            }
            session.exit_status_request(channel, if exists { 0 } else { 1 })?;
            session.eof(channel)?;
            session.close(channel)?;
            return Ok(());
        }
        session.data(channel, b"terminal-ready\r\n".to_vec())?;
        Ok(())
    }
}

struct Fixture {
    core: Arc<Core>,
    session: Session,
    state: Arc<State>,
    server: tokio::task::JoinHandle<()>,
    proxy: tokio::task::JoinHandle<()>,
    cuts: Arc<Mutex<Vec<CancellationToken>>>,
    dir: tempfile::TempDir,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
        self.proxy.abort();
    }
}

async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::start(dir.path().join("data")).await.unwrap();
    let key =
        russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
    let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    let config = Arc::new(server::Config {
        keys: vec![key],
        auth_rejection_time: Duration::ZERO,
        ..Default::default()
    });
    let socket = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let backend_port = socket.local_addr().unwrap().port();
    let state = Arc::new(State::default());
    let server_state = Arc::clone(&state);
    let server = tokio::spawn(async move {
        Server(server_state)
            .run_on_socket(config, &socket)
            .await
            .unwrap();
    });
    // Keep old TCP sockets open while discarding their traffic, as a lost Wi-Fi
    // route can do. Connections accepted after the cut still reach the server.
    let proxy_socket = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = proxy_socket.local_addr().unwrap().port();
    let cuts = Arc::new(Mutex::new(Vec::<CancellationToken>::new()));
    let proxy_cuts = Arc::clone(&cuts);
    let proxy = tokio::spawn(async move {
        loop {
            let (mut client, _) = proxy_socket.accept().await.unwrap();
            let mut server = tokio::net::TcpStream::connect(("127.0.0.1", backend_port))
                .await
                .unwrap();
            let cut = CancellationToken::new();
            proxy_cuts.lock().unwrap().push(cut.clone());
            tokio::spawn(async move {
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut client, &mut server) => {},
                    _ = cut.cancelled() => {
                        std::future::pending::<()>().await;
                        drop((client, server));
                    }
                }
            });
        }
    });
    state
        .files
        .dirs
        .lock()
        .unwrap()
        .extend(["/".into(), "/home/test".into()]);
    let secret = crate::Secrets::file_only(&core.data_dir)
        .unwrap()
        .store("test", "test")
        .unwrap();
    core.db
        .insert_session(
            "test",
            &NewSession {
                name: "test".into(),
                protocol: PROTOCOL_SFTP.into(),
                host: Some("127.0.0.1".into()),
                port: Some(port),
                username: Some("test".into()),
                auth_kind: AUTH_PASSWORD.into(),
                key_path: None,
                secret: None,
                ftp_passive: true,
                ftp_explicit_tls: false,
                home_dir: "~".into(),
            },
            Some((secret.keyring_id, secret.secret_blob)),
        )
        .await
        .unwrap();
    core.trust_host(&HostKeyInfo {
        host: "127.0.0.1".into(),
        port,
        fingerprint,
        key_type: "ssh-ed25519".into(),
        public_key: String::new(),
    })
    .await
    .unwrap();
    let session = core.db.session("test").await.unwrap();
    Fixture {
        core,
        session,
        state,
        server,
        proxy,
        cuts,
        dir,
    }
}

impl Fixture {
    fn cut_existing_connections(&self) {
        for cut in self.cuts.lock().unwrap().iter() {
            cut.cancel();
        }
    }

    async fn disconnect_existing_connections(&self) {
        let connections = self.state.connections.lock().unwrap().clone();
        for connection in connections {
            let _ = connection
                .disconnect(
                    Disconnect::ByApplication,
                    "network switched".into(),
                    "en".into(),
                )
                .await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refresh_recovers_when_old_tcp_connections_remain_open_but_never_reply() {
    let fx = fixture().await;
    fx.state
        .files
        .files
        .lock()
        .unwrap()
        .insert("/home/test/visible".into(), b"data".to_vec());
    assert_eq!(
        fx.core.list_dir("test", "/home/test").await.unwrap().len(),
        1
    );
    fx.cut_existing_connections();
    let list = tokio::time::timeout(
        Duration::from_secs(20),
        fx.core.list_dir("test", "/home/test"),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(list[0].name, "visible");
    assert_eq!(
        fx.core.resolve_home("test", "~/work").await.unwrap(),
        "/work"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_channel_open_and_home_lookup_do_not_poison_subsequent_refreshes() {
    let fx = fixture().await;
    fx.state
        .files
        .files
        .lock()
        .unwrap()
        .insert(TARGET.into(), b"data".to_vec());
    let fs = fx.core.registry.browse(&fx.session).await.unwrap();
    let reader = fs.open_source(TARGET, 0).await.unwrap();
    drop(reader); // Retire the cached SFTP channel, so the next call must open one.
    fx.disconnect_existing_connections().await;
    let home = tokio::time::timeout(Duration::from_secs(5), fx.core.resolve_home("test", "~"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(home, "/");
    assert_eq!(
        fx.core.list_dir("test", "/home/test").await.unwrap()[0].name,
        "fastdesk-server"
    );
    fx.disconnect_existing_connections().await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), fx.core.stat("test", TARGET))
            .await
            .unwrap()
            .unwrap()
            .size,
        Some(4)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_failure_cannot_invalidate_the_connection_that_a_new_refresh_opened() {
    let fx = fixture().await;
    fx.core.list_dir("test", "/home/test").await.unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let core = Arc::clone(&fx.core);
    let session = fx.session.clone();
    let started = Arc::clone(&entered);
    let resume = Arc::clone(&release);
    let old = tokio::spawn(async move {
        let mut first = true;
        core.registry
            .read_browse(&session, move |fs| {
                let fail = std::mem::take(&mut first);
                let started = Arc::clone(&started);
                let resume = Arc::clone(&resume);
                async move {
                    if fail {
                        started.notify_one();
                        resume.notified().await;
                        Err(Error::Connection(
                            "late failure from the old network".into(),
                        ))
                    } else {
                        fs.list("/home/test").await
                    }
                }
            })
            .await
    });
    entered.notified().await;
    fx.core.registry.invalidate("test");
    fx.core.list_dir("test", "/home/test").await.unwrap();
    let channels = fx.state.sftp_channels.load(Ordering::SeqCst);
    release.notify_one();
    old.await.unwrap().unwrap();
    assert_eq!(fx.state.sftp_channels.load(Ordering::SeqCst), channels);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unresponsive_idle_pool_is_discarded_once_and_old_leases_cannot_return_to_it() {
    let fx = fixture().await;
    fx.state
        .files
        .files
        .lock()
        .unwrap()
        .insert(TARGET.into(), b"data".to_vec());
    let old = fx.core.registry.transfer(&fx.session).await.unwrap();
    let idle = fx.core.registry.transfer(&fx.session).await.unwrap();
    old.stat(TARGET).await.unwrap();
    idle.stat(TARGET).await.unwrap();
    drop(idle);
    fx.cut_existing_connections();
    let fresh = tokio::time::timeout(
        Duration::from_secs(7),
        fx.core.registry.transfer(&fx.session),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(fresh.stat(TARGET).await.unwrap().size, Some(4));
    drop(fresh);
    drop(old);
    let channels = fx.state.sftp_channels.load(Ordering::SeqCst);
    let again = tokio::time::timeout(
        Duration::from_secs(2),
        fx.core.registry.transfer(&fx.session),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(again.stat(TARGET).await.unwrap().size, Some(4));
    assert_eq!(fx.state.sftp_channels.load(Ordering::SeqCst), channels);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_file_does_not_reconnect_a_healthy_session() {
    let fx = fixture().await;
    fx.core.list_dir("test", "/home/test").await.unwrap();
    let channels = fx.state.sftp_channels.load(Ordering::SeqCst);
    assert!(fx
        .core
        .stat("test", "/missing")
        .await
        .unwrap_err()
        .is_not_found());
    fx.core.list_dir("test", "/home/test").await.unwrap();
    assert_eq!(fx.state.sftp_channels.load(Ordering::SeqCst), channels);
}

async fn terminal(core: &Core, dir: &str) -> TermChannel {
    let mut channel = tokio::time::timeout(
        Duration::from_secs(5),
        core.open_terminal(
            "test",
            TermRequest {
                rows: 24,
                cols: 80,
                work_dir: Some(dir.into()),
                startup: None,
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        matches!(tokio::time::timeout(Duration::from_secs(3), channel.events.recv()).await.unwrap(),
        Some(TermEvent::Data(data)) if data == b"terminal-ready\r\n")
    );
    channel
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_terminal_can_reconnect_from_home_with_a_dead_cached_sftp_connection() {
    let fx = fixture().await;
    let fs = fx.core.registry.browse(&fx.session).await.unwrap();
    fs.canonicalize(".").await.unwrap();
    let mut old = terminal(&fx.core, "~").await;
    let connections = fx.state.connections.lock().unwrap().clone();
    for connection in connections {
        let _ = connection
            .disconnect(
                Disconnect::ByApplication,
                "network switched".into(),
                "en".into(),
            )
            .await;
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        while !matches!(old.events.recv().await, Some(TermEvent::Closed(_)) | None) {}
    })
    .await
    .unwrap();
    assert!(fs.canonicalize(".").await.is_err());
    let count = fx.state.sftp_channels.load(Ordering::SeqCst);
    for dir in ["~", "~/fastdesk", "/home/test/fastdesk"] {
        let _new = terminal(&fx.core, dir).await;
    }
    assert_eq!(
        fx.state.sftp_channels.load(Ordering::SeqCst),
        count,
        "reconnect must not query the dead SFTP channel"
    );
    let commands = fx.state.commands.lock().unwrap();
    assert!(commands.iter().any(|s| s.contains("\"$HOME\"/'fastdesk'")));
}

const TARGET: &str = "/home/test/fastdesk-server";

async fn queue_overwrite(fx: &Fixture, bytes: &[u8], busy: bool) -> String {
    fx.state
        .files
        .files
        .lock()
        .unwrap()
        .insert(TARGET.into(), b"old executable".to_vec());
    if busy {
        fx.state.files.busy.lock().unwrap().insert(TARGET.into());
    }
    let source = fx.dir.path().join("fastdesk-server");
    tokio::fs::write(&source, bytes).await.unwrap();
    fx.core
        .import_local_paths(&[source], "test", "/home/test")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(prompt) = fx.core.prompt() {
                let id = prompt.task_id.clone();
                fx.core.answer(&id, Reply::Overwrite, false);
                break id;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}

async fn wait_status(fx: &Fixture, id: &str, status: &str) {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let task = fx.core.db.task(id).await.unwrap();
            if task.status == status {
                break;
            }
            assert_ne!(task.status, crate::TASK_FAILED, "{:?}", task);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_executable_is_replaced_after_upload_including_an_empty_file() {
    for bytes in [wire::payload(200_029), Vec::new()] {
        let fx = fixture().await;
        let fs = fx.core.registry.transfer(&fx.session).await.unwrap();
        fx.state
            .files
            .files
            .lock()
            .unwrap()
            .insert(TARGET.into(), b"old executable".to_vec());
        fx.state.files.busy.lock().unwrap().insert(TARGET.into());
        assert!(
            fs.reset_file(TARGET).await.is_err(),
            "reproduce the original direct-write failure"
        );
        let id = queue_overwrite(&fx, &bytes, true).await;
        wait_status(&fx, &id, TASK_COMPLETED).await;
        assert_eq!(fx.state.files.files.lock().unwrap()[TARGET], bytes);
        assert_eq!(
            tokio::fs::read(fx.dir.path().join("fastdesk-server"))
                .await
                .unwrap(),
            bytes
        );
        assert!(!fx
            .state
            .files
            .files
            .lock()
            .unwrap()
            .keys()
            .any(|path| path.ends_with(".part")));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pausing_resumes_the_staged_copy_and_cancelling_keeps_the_original() {
    for cancel in [false, true] {
        let fx = fixture().await;
        let bytes = wire::payload(8 * 1024 * 1024 + 17);
        let id = queue_overwrite(&fx, &bytes, true).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let task = fx.core.db.task(&id).await.unwrap();
                if task.written_bytes > 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        fx.core.engine.pause(&id);
        wait_status(&fx, &id, TASK_PAUSED).await;
        assert_eq!(
            fx.state.files.files.lock().unwrap()[TARGET],
            b"old executable"
        );
        if cancel {
            fx.core.engine.cancel(&id).await.unwrap();
            wait_status(&fx, &id, TASK_CANCELLED).await;
            assert_eq!(
                fx.state.files.files.lock().unwrap()[TARGET],
                b"old executable"
            );
        } else {
            fx.core.engine.retry(&id).await.unwrap();
            wait_status(&fx, &id, TASK_COMPLETED).await;
            assert_eq!(fx.state.files.files.lock().unwrap()[TARGET], bytes);
        }
        assert!(!fx
            .state
            .files
            .files
            .lock()
            .unwrap()
            .keys()
            .any(|path| path.ends_with(".part")));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_writable_file_in_a_directory_without_create_permission_can_still_be_overwritten() {
    let fx = fixture().await;
    fx.state.files.deny_create.store(true, Ordering::SeqCst);
    let bytes = b"replacement using the existing writable inode";
    let id = queue_overwrite(&fx, bytes, false).await;
    wait_status(&fx, &id, TASK_COMPLETED).await;
    assert_eq!(fx.state.files.files.lock().unwrap()[TARGET], bytes);
    assert!(fx.core.db.task(&id).await.unwrap().payload.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_commit_keeps_the_original_and_retry_uses_the_persisted_staging_file() {
    let fx = fixture().await;
    fx.state.files.fail_replace.store(true, Ordering::SeqCst);
    let bytes = wire::payload(500_017);
    let id = queue_overwrite(&fx, &bytes, true).await;
    wait_status(&fx, &id, crate::TASK_FAILED).await;
    assert_eq!(
        fx.state.files.files.lock().unwrap()[TARGET],
        b"old executable"
    );
    assert!(fx
        .state
        .files
        .files
        .lock()
        .unwrap()
        .keys()
        .any(|path| path.ends_with(".part")));
    assert!(fx
        .core
        .db
        .task(&id)
        .await
        .unwrap()
        .error
        .unwrap()
        .contains("临时文件保留"));
    fx.state.files.fail_replace.store(false, Ordering::SeqCst);
    fx.core.engine.retry(&id).await.unwrap();
    wait_status(&fx, &id, TASK_COMPLETED).await;
    assert_eq!(fx.state.files.files.lock().unwrap()[TARGET], bytes);
    assert!(!fx
        .state
        .files
        .files
        .lock()
        .unwrap()
        .keys()
        .any(|path| path.ends_with(".part")));
    assert!(
        fx.core.prompt().is_none(),
        "retry must retain the earlier overwrite authorization"
    );
}
