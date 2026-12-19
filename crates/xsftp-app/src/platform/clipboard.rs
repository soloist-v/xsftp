//! Native clipboard operations run in order on one worker, keeping its owner
//! alive on Linux and leaving the UI responsive while another app supplies data.

use std::path::PathBuf;
use std::sync::{mpsc, OnceLock};

use tokio::sync::oneshot;
use xsftp_core::{Secrets, Session, StoredSecret};

use crate::i18n::tr;

#[derive(Debug, PartialEq, Eq)]
pub enum Contents {
    Files(Vec<PathBuf>),
    Internal,
    Empty,
}

pub type Request<T> = oneshot::Receiver<Result<T, String>>;

enum Command {
    Read(oneshot::Sender<Result<Contents, String>>),
    #[cfg(any(test, all(feature = "legacy", not(feature = "native"))))]
    ReadText(oneshot::Sender<Result<String, String>>),
    Write { text: String, internal: bool, reply: oneshot::Sender<Result<(), String>> },
    WritePassword { secrets: Secrets, stored: StoredSecret, reply: oneshot::Sender<Result<(), String>> },
}

fn set_password(native: &mut arboard::Clipboard, password: String) -> Result<(), arboard::Error> {
    let set = native.set();
    #[cfg(windows)]
    let set = arboard::SetExtWindows::exclude_from_monitoring(set);
    #[cfg(target_os = "linux")]
    let set = arboard::SetExtLinux::exclude_from_history(set);
    #[cfg(target_os = "macos")]
    let set = arboard::SetExtApple::exclude_from_history(set);
    set.text(password)
}

fn sender() -> &'static mpsc::Sender<Command> {
    static SENDER: OnceLock<mpsc::Sender<Command>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new().name("xsftp-clipboard".into()).spawn(move || {
            let mut clipboard = None;
            let mut internal_text = None;
            for command in rx {
                let native = match clipboard.as_mut() {
                    Some(native) => Ok(native),
                    None => arboard::Clipboard::new().map(|native| clipboard.insert(native)),
                };
                match command {
                    #[cfg(any(test, all(feature = "legacy", not(feature = "native"))))]
                    Command::ReadText(reply) => {
                        let result = native.and_then(|native| match native.get_text() {
                            Err(arboard::Error::ContentNotAvailable) => Ok(String::new()),
                            result => result,
                        }).map_err(|error| format!("无法读取系统剪贴板：{error}"));
                        let _ = reply.send(result);
                    }
                    Command::Read(reply) => {
                        let result = native.and_then(|native| {
                            match native.get().file_list() {
                                Ok(paths) if !paths.is_empty() => return Ok(Contents::Files(paths)),
                                Ok(_) | Err(arboard::Error::ContentNotAvailable) => {},
                                Err(error) => return Err(error),
                            }
                            match native.get_text() {
                                Ok(text) if internal_text.as_ref() == Some(&text) => Ok(Contents::Internal),
                                Ok(_) | Err(arboard::Error::ContentNotAvailable) => Ok(Contents::Empty),
                                Err(error) => Err(error),
                            }
                        }).map_err(|error| format!("无法读取系统剪贴板：{error}"));
                        let _ = reply.send(result);
                    }
                    Command::Write { text, internal, reply } => {
                        internal_text = None;
                        let result = native.and_then(|native| native.set_text(&text))
                            .map_err(|error| format!("无法写入系统剪贴板：{error}"));
                        if result.is_ok() && internal { internal_text = Some(text); }
                        let _ = reply.send(result);
                    }
                    Command::WritePassword { secrets, stored, reply } => {
                        let result = secrets.load(&stored).ok()
                            .filter(|password| !password.is_empty())
                            .ok_or_else(|| tr("Could not read the saved password").to_owned())
                            .and_then(|password| native.and_then(|native| set_password(native, password))
                                .map_err(|error| format!("无法写入系统剪贴板：{error}")));
                        if result.is_ok() { internal_text = None; }
                        let _ = reply.send(result);
                    }
                }
            }
        }).expect("start clipboard worker");
        tx
    })
}

// Enqueue immediately, before the caller spawns/awaits a task. A paste issued
// right after copy must observe that copy, even if async tasks are polled later.
pub fn read() -> Request<Contents> {
    let (tx, rx) = oneshot::channel();
    let _ = sender().send(Command::Read(tx));
    rx
}

#[cfg(any(test, all(feature = "legacy", not(feature = "native"))))]
pub fn read_text() -> Request<String> {
    let (tx, rx) = oneshot::channel();
    let _ = sender().send(Command::ReadText(tx));
    rx
}

pub fn write_text(text: String) -> Request<()> {
    write(text, false)
}

// Load on the clipboard worker so keyring access stays off the UI thread
// and a slow lookup cannot overwrite a later copy.
pub fn write_password(secrets: &Secrets, session: &Session) -> Request<()> {
    let (tx, rx) = oneshot::channel();
    if session.has_saved_password() {
        let stored = StoredSecret {
            keyring_id: session.keyring_id.clone(),
            secret_blob: session.secret_blob.clone(),
        };
        let _ = sender().send(Command::WritePassword { secrets: secrets.clone(), stored, reply: tx });
    } else {
        let _ = tx.send(Err(tr("Could not read the saved password").into()));
    }
    rx
}

pub fn claim_internal(text: String) -> Request<()> {
    write(text, true)
}

fn write(text: String, internal: bool) -> Request<()> {
    let (tx, rx) = oneshot::channel();
    let _ = sender().send(Command::Write { text, internal, reply: tx });
    rx
}

pub async fn receive<T>(request: Request<T>) -> Result<T, String> {
    request.await.map_err(|_| "系统剪贴板服务已停止".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an isolated desktop clipboard (run under Xvfb)"]
    fn external_files_and_text_replace_internal_file_copies() {
        let runtime = crate::runtime::runtime();
        let mut other = arboard::Clipboard::new().unwrap();
        let paths = vec![std::env::temp_dir().join("clipboard file 中文.txt")];
        std::fs::write(&paths[0], b"clipboard fixture").unwrap();
        other.set().file_list(&paths).unwrap();
        assert_eq!(runtime.block_on(receive(read())).unwrap(), Contents::Files(paths.clone()));

        let copied = claim_internal("/remote/report.txt".into());
        let pasted = read();
        runtime.block_on(receive(copied)).unwrap();
        assert_eq!(runtime.block_on(receive(pasted)).unwrap(), Contents::Internal);

        other.set_text("external text").unwrap();
        assert_eq!(runtime.block_on(receive(read_text())).unwrap(), "external text");
        assert_eq!(runtime.block_on(receive(read())).unwrap(), Contents::Empty);
        other.set().file_list(&paths).unwrap();
        assert_eq!(runtime.block_on(receive(read())).unwrap(), Contents::Files(paths.clone()));
        runtime.block_on(receive(write_text("/路径/with spaces/报告.txt".into()))).unwrap();
        assert_eq!(other.get_text().unwrap(), "/路径/with spaces/报告.txt");
        assert_eq!(runtime.block_on(receive(read_text())).unwrap(), "/路径/with spaces/报告.txt");
        assert_eq!(runtime.block_on(receive(read())).unwrap(), Contents::Empty);
        std::fs::remove_file(&paths[0]).unwrap();

        // Exercise passwords in the same test so two tests never race on the clipboard.
        check_password_copy(&mut other);
    }

    fn check_password_copy(other: &mut arboard::Clipboard) {
        let runtime = crate::runtime::runtime();
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let secrets = Secrets::file_only(&dir).unwrap();
        let password = "  fixture 密码  ";
        let stored = secrets.store("ssh", password).unwrap();
        let mut session = Session {
            id: "ssh".into(),
            name: "test".into(),
            protocol: xsftp_core::PROTOCOL_SFTP.into(),
            host: Some("box.example".into()),
            port: None,
            username: Some("user".into()),
            auth_kind: xsftp_core::AUTH_PASSWORD.into(),
            key_path: None,
            keyring_id: stored.keyring_id,
            secret_blob: stored.secret_blob,
            ftp_passive: true,
            ftp_explicit_tls: false,
            home_dir: "~".into(),
        };
        runtime.block_on(receive(claim_internal(password.into()))).unwrap();
        runtime.block_on(receive(write_password(&secrets, &session))).unwrap();
        assert_eq!(other.get_text().unwrap(), password);
        assert_eq!(runtime.block_on(receive(read())).unwrap(), Contents::Empty);

        let first = write_password(&secrets, &session);
        let second = write_text(session.host_port().unwrap());
        runtime.block_on(receive(first)).unwrap();
        runtime.block_on(receive(second)).unwrap();
        assert_eq!(other.get_text().unwrap(), "box.example:22");

        session.auth_kind = xsftp_core::AUTH_PRIVATE_KEY.into();
        assert!(runtime.block_on(receive(write_password(&secrets, &session))).is_err());
        assert_eq!(other.get_text().unwrap(), "box.example:22");
        session.auth_kind = xsftp_core::AUTH_PASSWORD.into();
        session.secret_blob = Some("invalid".into());
        assert!(runtime.block_on(receive(write_password(&secrets, &session))).is_err());
        assert_eq!(other.get_text().unwrap(), "box.example:22");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
