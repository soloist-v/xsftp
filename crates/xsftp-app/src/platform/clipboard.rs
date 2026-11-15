//! Native clipboard operations run in order on one worker, keeping its owner
//! alive on Linux and leaving the UI responsive while another app supplies data.

use std::path::PathBuf;
use std::sync::{mpsc, OnceLock};

use tokio::sync::oneshot;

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
    }
}
