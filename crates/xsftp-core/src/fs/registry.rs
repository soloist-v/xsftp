use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::db::Db;
use crate::error::{Error, Result};
use crate::fs::ftp::FtpFs;
use crate::fs::local::LocalFs;
use crate::fs::sftp::SftpLink;
use crate::fs::RemoteFs;
use crate::model::{Session, AUTH_PRIVATE_KEY, PROTOCOL_FTP, PROTOCOL_LOCAL, PROTOCOL_SFTP};
use crate::secrets::{Secrets, StoredSecret};

enum Live {
    Sftp(SftpLink),
    Ftp(Arc<FtpFs>),
}

#[derive(Clone)]
pub struct SessionRegistry {
    db: Db,
    secrets: Secrets,
    live: Arc<Mutex<HashMap<String, Live>>>,
    /// One lock per session, held while it is being connected, so two tasks that
    /// need the same session at once share one connection instead of opening
    /// two. A slow host never holds up connecting to another.
    connecting: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

impl SessionRegistry {
    pub fn new(db: Db, secrets: Secrets) -> Self {
        Self {
            db,
            secrets,
            live: Arc::new(Mutex::new(HashMap::new())),
            connecting: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn live_map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Live>> {
        self.live.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub async fn browse(&self, session: &Session) -> Result<Arc<dyn RemoteFs>> {
        if session.is_local() {
            return Ok(LocalFs::new());
        }
        if let Some(existing) = self.cached(session).await? {
            return Ok(existing);
        }
        self.connect(session, true).await
    }

    pub async fn exec_sftp(&self, session: &Session, command: &str) -> Result<()> {
        if session.protocol != PROTOCOL_SFTP {
            return Err(Error::message("remote extract requires an sftp session"));
        }
        self.ensure_sftp(session).await?.exec(command).await
    }

    /// An interactive shell on `session`, which must be an sftp (ssh) session.
    pub async fn open_terminal(
        &self,
        session: &Session,
        request: crate::terminal::TermRequest,
    ) -> Result<crate::terminal::TermChannel> {
        if session.protocol != PROTOCOL_SFTP {
            return Err(Error::message("a terminal needs an sftp (ssh) session"));
        }
        self.ensure_sftp(session)
            .await?
            .open_terminal(request)
            .await
    }

    pub async fn open_monitor(
        &self,
        session: &Session,
    ) -> Result<crate::monitor::MonitorConnection> {
        if session.protocol != PROTOCOL_SFTP {
            return Err(Error::MonitorUnsupported);
        }
        let link = self.ensure_sftp(session).await?;
        let host = session
            .host
            .as_deref()
            .ok_or_else(|| Error::message("sftp host is required"))?;
        let trusted = self
            .db
            .known_host(host, session.port.unwrap_or(22))
            .await?
            .map(|info| info.fingerprint);
        link.open_monitor(trusted).await
    }

    pub async fn transfer(&self, session: &Session) -> Result<Arc<dyn RemoteFs>> {
        if session.is_local() {
            return Ok(LocalFs::new());
        }
        match self.connect(session, false).await {
            Err(err) if err.is_connection_error() => self.connect(session, false).await,
            result => result,
        }
    }

    pub fn invalidate(&self, session_id: &str) {
        if let Some(live) = self.live_map().remove(session_id) {
            if let Live::Sftp(link) = live {
                link.invalidate();
            }
        }
    }

    pub async fn canonical_home(&self, session: &Session) -> Result<String> {
        if session.is_local() {
            return Ok(crate::paths::local_home());
        }
        self.read_browse(session, |fs| async move { fs.canonical_home().await })
            .await
    }

    /// Retry a read once on a fresh connection. File/permission errors are kept,
    /// and mutations are never replayed after an ambiguous network failure.
    pub(crate) async fn read_browse<T, F, Fut>(&self, session: &Session, mut read: F) -> Result<T>
    where
        F: FnMut(Arc<dyn RemoteFs>) -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let mut retried = false;
        loop {
            let fs = match self.browse(session).await {
                Err(err) if !retried && err.is_connection_error() => {
                    retried = true;
                    continue;
                }
                result => result?,
            };
            let result = if session.protocol == PROTOCOL_FTP {
                match tokio::time::timeout(Duration::from_secs(30), read(Arc::clone(&fs))).await {
                    Ok(result) => result,
                    Err(_) => Err(Error::Connection("FTP 服务器读取超时".into())),
                }
            } else {
                read(Arc::clone(&fs)).await
            };
            if result
                .as_ref()
                .err()
                .is_some_and(Error::is_connection_error)
            {
                self.invalidate_browse(&session.id, &fs);
                if !retried && !session.is_local() {
                    retried = true;
                    continue;
                }
            }
            return result;
        }
    }

    fn invalidate_browse(&self, id: &str, failed: &Arc<dyn RemoteFs>) {
        let mut live = self.live_map();
        let matches = match live.get(id) {
            Some(Live::Sftp(link)) => link.owns_browse(failed),
            Some(Live::Ftp(fs)) => Arc::ptr_eq(&(fs.clone() as Arc<dyn RemoteFs>), failed),
            None => false,
        };
        if matches {
            if let Some(Live::Sftp(link)) = live.remove(id) {
                link.invalidate();
            }
        }
    }

    fn invalidate_sftp(&self, id: &str, failed: &SftpLink) {
        let mut live = self.live_map();
        if matches!(live.get(id), Some(Live::Sftp(now)) if now.same_connection(failed)) {
            if let Some(Live::Sftp(link)) = live.remove(id) {
                link.invalidate();
            }
        }
    }

    async fn cached(&self, session: &Session) -> Result<Option<Arc<dyn RemoteFs>>> {
        let cached = match self.live_map().get(&session.id) {
            Some(Live::Sftp(link)) => link.cached_browse().map(|fs| fs as Arc<dyn RemoteFs>),
            Some(Live::Ftp(fs)) => Some(fs.clone() as Arc<dyn RemoteFs>),
            None => None,
        };
        Ok(cached)
    }

    async fn connect(&self, session: &Session, browse: bool) -> Result<Arc<dyn RemoteFs>> {
        match session.protocol.as_str() {
            PROTOCOL_SFTP => {
                let link = self.ensure_sftp(session).await?;
                let result: Result<Arc<dyn RemoteFs>> = if browse {
                    link.browse().await.map(|fs| fs as Arc<dyn RemoteFs>)
                } else {
                    link.lease()
                        .await
                        .map(|fs| Arc::new(fs) as Arc<dyn RemoteFs>)
                };
                if result
                    .as_ref()
                    .err()
                    .is_some_and(Error::is_connection_error)
                {
                    self.invalidate_sftp(&session.id, &link);
                }
                result
            }
            PROTOCOL_FTP => {
                if browse {
                    if let Some(Live::Ftp(fs)) = self.live_map().get(&session.id) {
                        return Ok(fs.clone());
                    }
                }
                let secret = self.password(session)?;
                let fs = Arc::new(
                    tokio::time::timeout(Duration::from_secs(45), FtpFs::connect(session, &secret))
                        .await
                        .map_err(|_| Error::Connection("FTP 连接超时".into()))??,
                );
                if browse {
                    self.live_map()
                        .insert(session.id.clone(), Live::Ftp(Arc::clone(&fs)));
                }
                Ok(fs)
            }
            PROTOCOL_LOCAL => Ok(LocalFs::new()),
            other => Err(Error::message(format!("unknown protocol {other}"))),
        }
    }

    async fn ensure_sftp(&self, session: &Session) -> Result<SftpLink> {
        if let Some(link) = self.cached_sftp(&session.id) {
            return Ok(link);
        }
        let gate = Arc::clone(
            self.connecting
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .entry(session.id.clone())
                .or_default(),
        );
        let _connecting = gate.lock().await;
        // Another task may have connected while this one waited for the lock.
        if let Some(link) = self.cached_sftp(&session.id) {
            return Ok(link);
        }
        let host = session
            .host
            .clone()
            .ok_or_else(|| Error::message("sftp host is required"))?;
        let port = session.port.unwrap_or(22);
        let username = session
            .username
            .clone()
            .ok_or_else(|| Error::message("sftp username is required"))?;
        let secret = self.password(session)?;
        let known = self.db.known_host(&host, port).await?;
        let key_path = if session.auth_kind == AUTH_PRIVATE_KEY {
            session.key_path.clone()
        } else {
            None
        };
        let link = SftpLink::connect(
            &host,
            port,
            &username,
            &secret,
            key_path.as_deref(),
            known.map(|info| info.fingerprint),
        )
        .await?;
        self.live_map()
            .insert(session.id.clone(), Live::Sftp(link.clone()));
        Ok(link)
    }

    fn cached_sftp(&self, id: &str) -> Option<SftpLink> {
        match self.live_map().get(id) {
            Some(Live::Sftp(link)) if link.is_connected() => Some(link.clone()),
            _ => None,
        }
    }

    fn password(&self, session: &Session) -> Result<String> {
        if session.auth_kind == crate::model::AUTH_NONE
            || (session.auth_kind == AUTH_PRIVATE_KEY && session.keyring_id.is_none() && session.secret_blob.is_none())
        {
            return Ok(String::new());
        }
        self.secrets.load(&StoredSecret {
            keyring_id: session.keyring_id.clone(),
            secret_blob: session.secret_blob.clone(),
        })
    }
}
