//! SSH setup for manual experiments; never accepts an unpinned host key.
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use russh::client::{self, Handler};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::ChannelMsg;

pub struct VerifyKey(pub String);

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

pub async fn connect(
    host: &str,
    port: u16,
    user: &str,
    secret: &str,
    key_path: Option<&str>,
    fingerprint: &str,
) -> Result<client::Handle<VerifyKey>> {
    let mut config = client::Config {
        nodelay: true,
        ..client::Config::default()
    };
    if let Ok(value) = std::env::var("XSFTP_BENCH_SSH_WINDOW_KIB") {
        let kib = value.parse::<u32>()?;
        ensure!(
            (64..=64 * 1024).contains(&kib),
            "SSH window must be 64 KiB..64 MiB"
        );
        config.window_size = kib * 1024;
    }
    let config = Arc::new(config);
    let mut ssh = tokio::time::timeout(
        Duration::from_secs(20),
        client::connect(config, (host, port), VerifyKey(fingerprint.into())),
    )
    .await??;
    let auth = if let Some(path) = key_path {
        let key = russh::keys::load_secret_key(path, (!secret.is_empty()).then_some(secret))?;
        ssh.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), None))
            .await?
    } else {
        ssh.authenticate_password(user, secret).await?
    };
    ensure!(
        matches!(auth, client::AuthResult::Success),
        "authentication failed"
    );
    Ok(ssh)
}

pub async fn subsystem(
    ssh: &client::Handle<VerifyKey>,
) -> Result<russh::ChannelStream<client::Msg>> {
    let channel = ssh.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    Ok(channel.into_stream())
}

pub async fn exec(ssh: &client::Handle<VerifyKey>, command: &str) -> Result<String> {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut channel = ssh.channel_open_session().await?;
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
    })
    .await
    .context("remote command timeout")?
}
