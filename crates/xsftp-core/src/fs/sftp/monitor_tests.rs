//! A loopback SSH server exercises the actual command channel and cancellation.
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use russh::server::{self, Server as _, Session};
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;

use super::*;

#[derive(Default)]
struct State {
    active: AtomicUsize,
    mode: AtomicU8,
    commands: AtomicUsize,
}
struct Server(Arc<State>);
struct Client(Arc<State>);

impl server::Server for Server {
    type Handler = Client;
    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Client {
        self.0.active.fetch_add(1, Ordering::SeqCst);
        Client(Arc::clone(&self.0))
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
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
        _: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> std::result::Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }
    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> std::result::Result<(), Self::Error> {
        assert_eq!(name, "sftp");
        session.channel_success(channel)?;
        Ok(())
    }
    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> std::result::Result<(), Self::Error> {
        // The only SFTP request used here is INIT; answer with VERSION 3.
        assert_eq!(data, &[0, 0, 0, 5, 1, 0, 0, 0, 3]);
        session.data(channel, vec![0, 0, 0, 5, 2, 0, 0, 0, 3])?;
        Ok(())
    }
    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> std::result::Result<(), Self::Error> {
        session.channel_success(channel)?;
        self.0.commands.fetch_add(1, Ordering::SeqCst);
        let mode = self.0.mode.load(Ordering::SeqCst);
        if mode == 1 {
            return Ok(());
        } // Hung sampling channel, connection stays alive.
        if mode == 2 {
            session.data(channel, vec![b'x'; 270_000])?;
        } else if mode == 3 {
            session.extended_data(channel, 1, b"permission denied".to_vec())?;
        } else if mode == 5 {
            session.data(channel, b"__XSFTP_UNSUPPORTED__\n".to_vec())?;
        } else {
            let command = std::str::from_utf8(data).unwrap();
            assert!(
                command == crate::monitor::command(true)
                    || command == crate::monitor::command(false)
            );
            let output = std::process::Command::new("sh")
                .arg("-c")
                .arg(command)
                .output()
                .unwrap();
            assert!(output.status.success());
            session.data(channel, output.stdout)?;
        }
        if mode != 4 {
            session.exit_status_request(channel, if mode == 3 { 1 } else { 0 })?;
        }
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }
}

struct Fixture {
    link: SftpLink,
    state: Arc<State>,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn fixture() -> Fixture {
    let key =
        russh::keys::PrivateKey::random(&mut rand::rng(), russh::keys::Algorithm::Ed25519).unwrap();
    let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    let config = Arc::new(server::Config {
        keys: vec![key],
        auth_rejection_time: Duration::ZERO,
        ..Default::default()
    });
    let socket = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let state = Arc::new(State::default());
    let server_state = Arc::clone(&state);
    let server = tokio::spawn(async move {
        Server(server_state)
            .run_on_socket(config, &socket)
            .await
            .unwrap();
    });
    let link = SftpLink::connect(
        "127.0.0.1",
        port,
        "monitor-test",
        "test",
        None,
        Some(fingerprint),
    )
    .await
    .unwrap();
    Fixture {
        link,
        state,
        server,
    }
}

async fn until(mut ready: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("SSH fixture did not settle");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn samples_over_a_dedicated_authenticated_ssh_connection() {
    let mut fx = fixture().await;
    let trusted = fx.link.inner.credentials.trusted_fingerprint.clone();
    Arc::get_mut(&mut fx.link.inner)
        .unwrap()
        .credentials
        .trusted_fingerprint = Some("old key".into());
    let monitor = fx.link.open_monitor(trusted).await.unwrap();
    assert_eq!(fx.state.active.load(Ordering::SeqCst), 2);
    let mut sampler = crate::monitor::Sampler::default();
    let first = sampler.update(monitor.sample(true).await.unwrap());
    assert!(first.memory.unwrap().total > 0);
    assert!(first.logical_cpus > 0);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let second = sampler.update(monitor.sample(false).await.unwrap());
    assert_eq!(first.system, second.system);
    assert!(second.uptime_seconds > first.uptime_seconds);
    drop(monitor);
    until(|| fx.state.active.load(Ordering::SeqCst) == 1).await;
    assert!(!fx.link.inner.browse_requests.is_closed());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hung_monitor_does_not_block_browsing_and_cancelling_closes_only_its_connection() {
    let fx = fixture().await;
    fx.state.mode.store(1, Ordering::SeqCst);
    let monitor = fx
        .link
        .open_monitor(fx.link.inner.credentials.trusted_fingerprint.clone())
        .await
        .unwrap();
    let sampling = tokio::spawn(async move { monitor.sample(true).await });
    until(|| fx.state.commands.load(Ordering::SeqCst) > 0).await;
    let browser = tokio::time::timeout(Duration::from_secs(2), fx.link.open())
        .await
        .unwrap()
        .unwrap();
    sampling.abort();
    let _ = sampling.await;
    until(|| fx.state.active.load(Ordering::SeqCst) == 1).await;
    assert!(!fx.link.inner.browse_requests.is_closed());
    drop(browser);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn command_errors_missing_exit_status_and_oversized_output_are_not_valid_samples() {
    let fx = fixture().await;
    for mode in [2, 3, 4, 5] {
        fx.state.mode.store(mode, Ordering::SeqCst);
        let monitor = fx
            .link
            .open_monitor(fx.link.inner.credentials.trusted_fingerprint.clone())
            .await
            .unwrap();
        let result = monitor.sample(true).await;
        assert!(result.is_err(), "mode {mode}");
        if mode == 5 {
            assert!(matches!(result, Err(Error::MonitorUnsupported)));
        }
        drop(monitor);
        until(|| fx.state.active.load(Ordering::SeqCst) == 1).await;
    }
}
