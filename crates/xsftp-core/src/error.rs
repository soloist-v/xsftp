use std::fmt;

use crate::model::HostKeyInfo;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database: {0}")]
    Db(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("host key is not trusted for {0}")]
    HostKeyUntrusted(HostKeyInfo),
    #[error("authentication failed")]
    Auth,
    #[error("连接已失效: {0}")]
    Connection(String),
    #[error("状态监控当前仅支持 Linux SSH/SFTP 会话")]
    MonitorUnsupported,
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Message(String),
}

impl Error {
    pub fn message(text: impl Into<String>) -> Self {
        Self::Message(text.into())
    }

    /// True for "the path does not exist", however the backend reported it.
    pub fn is_not_found(&self) -> bool {
        match self {
            Self::NotFound(_) => true,
            Self::Io(err) => err.kind() == std::io::ErrorKind::NotFound,
            _ => false,
        }
    }

    pub fn host_key(&self) -> Option<&HostKeyInfo> {
        match self {
            Self::HostKeyUntrusted(info) => Some(info),
            _ => None,
        }
    }

    pub fn is_connection_error(&self) -> bool {
        matches!(self, Self::Connection(_)) || matches!(self, Self::Io(err) if matches!(err.kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::UnexpectedEof |
            std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::NotConnected |
            std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::ConnectionReset |
            std::io::ErrorKind::ConnectionRefused))
    }
}

impl From<diesel::result::Error> for Error {
    fn from(value: diesel::result::Error) -> Self {
        match value {
            diesel::result::Error::NotFound => Self::NotFound("record".into()),
            other => Self::Db(other.to_string()),
        }
    }
}

impl From<diesel_migrations::MigrationError> for Error {
    fn from(value: diesel_migrations::MigrationError) -> Self {
        Self::Db(value.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub fn io_not_found(err: std::io::Error, path: &str) -> Error {
    if err.kind() == std::io::ErrorKind::NotFound {
        Error::NotFound(path.to_string())
    } else {
        Error::Io(err)
    }
}

impl fmt::Display for HostKeyInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{} {}", self.host, self.port, self.fingerprint)
    }
}
