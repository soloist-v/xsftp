//! Controlled SFTPv3 peer used only by experiments and tests. A serialized byte
//! service plus a delayed response models bandwidth and request latency. This
//! deliberately does not claim to model TCP, SSH encryption, or real disks.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::Instant;
use xsftp_sftp::protocol::{
    Attrs, Data, ExtendedReply, File, FileAttributes, Handle, Name, OpenFlags, Packet, StatusCode,
    Version,
};
use xsftp_sftp::Session;

#[derive(Clone, Copy)]
pub struct Network {
    pub latency: Duration,
    pub bytes_per_second: u64,
}

#[derive(Clone)]
pub struct PeerConfig {
    pub network: Network,
    /// Serialized service cost per READ/WRITE, independent of payload length.
    /// Zero preserves the original byte-service-only experiment.
    pub request_overhead: Duration,
    pub change: Option<(u64, Network)>,
    /// Additional byte-position changes for closed-loop step/recovery tests.
    pub phases: Vec<(u64, Network)>,
    pub first_ack_delay: Duration,
    pub fail_offset: Option<u64>,
    pub disconnect_offset: Option<u64>,
    pub write_limit: usize,
    pub read_reply_limit: Option<usize>,
    pub packet_limit: u64,
    pub advertise_limits: bool,
    pub advertise_posix_rename: bool,
}

impl Default for PeerConfig {
    fn default() -> Self {
        Self {
            network: Network {
                latency: Duration::from_millis(50),
                bytes_per_second: 32 * 1024 * 1024,
            },
            request_overhead: Duration::ZERO,
            change: None,
            phases: Vec::new(),
            first_ack_delay: Duration::ZERO,
            fail_offset: None,
            disconnect_offset: None,
            write_limit: 128 * 1024,
            read_reply_limit: None,
            packet_limit: 256 * 1024,
            advertise_limits: true,
            advertise_posix_rename: true,
        }
    }
}

#[derive(Default)]
pub struct State {
    pub files: Mutex<HashMap<String, Vec<u8>>>,
    /// Models an executable that Linux refuses to open for writing (ETXTBSY).
    pub busy: Mutex<HashSet<String>>,
    pub deny_create: AtomicBool,
    pub fail_replace: AtomicBool,
    pub read_requests: AtomicUsize,
    pub write_requests: AtomicUsize,
    pub deny_rename: Mutex<HashSet<String>>,
    pub max_received_packet: AtomicUsize,
    pub dirs: Mutex<HashSet<String>>,
}

pub struct Fixture {
    pub session: Session,
    pub state: Arc<State>,
    peer: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.peer.abort();
    }
}

pub async fn fixture(config: PeerConfig) -> Fixture {
    fixture_with_state(config, Arc::new(State::default())).await
}

pub async fn fixture_with_state(config: PeerConfig, state: Arc<State>) -> Fixture {
    let (client, server) = tokio::io::duplex(1024 * 1024);
    let peer_state = Arc::clone(&state);
    let peer = tokio::spawn(serve(server, config, peer_state));
    let session = Session::new(client, Duration::from_secs(5)).await.unwrap();
    Fixture {
        session,
        state,
        peer,
    }
}

pub async fn serve<S>(stream: S, config: PeerConfig, state: Arc<State>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut read, mut write) = tokio::io::split(stream);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Packet>();
    let writer = tokio::spawn(async move {
        while let Some(packet) = rx.recv().await {
            let bytes: Bytes = packet.try_into().unwrap();
            if write.write_all(&bytes).await.is_err() {
                break;
            }
        }
    });
    let mut replies = tokio::task::JoinSet::new();
    let mut handles = HashMap::<String, String>::new();
    let mut next_handle = 0;
    let mut listed = HashSet::new();
    let mut received_bytes = 0;
    let mut service_until = Instant::now();
    loop {
        while replies.try_join_next().is_some() {}
        let Ok(length) = read.read_u32().await else {
            break;
        };
        if length > 256 * 1024 {
            break;
        }
        let mut bytes = vec![0; length as usize];
        if read.read_exact(&mut bytes).await.is_err() {
            break;
        }
        state
            .max_received_packet
            .fetch_max(length as usize + 4, Ordering::SeqCst);
        let packet = Packet::try_from(&mut Bytes::from(bytes)).unwrap();
        let response = match packet {
            Packet::Init(_) => {
                let mut extensions = HashMap::new();
                if config.advertise_limits {
                    extensions.insert("limits@openssh.com".into(), "1".into());
                }
                if config.advertise_posix_rename {
                    extensions.insert("posix-rename@openssh.com".into(), "1".into());
                }
                Packet::Version(Version {
                    version: 3,
                    extensions,
                })
            }
            Packet::Extended(request) if request.request == "limits@openssh.com" => {
                let data = [
                    config.packet_limit,
                    128 * 1024,
                    config.write_limit as u64,
                    128,
                ]
                .into_iter()
                .flat_map(u64::to_be_bytes)
                .collect();
                Packet::ExtendedReply(ExtendedReply {
                    id: request.id,
                    data,
                })
            }
            Packet::Open(request) => {
                let mut files = state.files.lock().unwrap();
                if !files.contains_key(&request.filename)
                    && state.deny_create.load(Ordering::SeqCst)
                {
                    Packet::error(request.id, StatusCode::PermissionDenied)
                } else if (request.pflags.contains(OpenFlags::WRITE)
                    && state.busy.lock().unwrap().contains(&request.filename))
                    || (files.contains_key(&request.filename)
                        && request.pflags.contains(OpenFlags::EXCLUDE))
                {
                    Packet::error(request.id, StatusCode::Failure)
                } else if !files.contains_key(&request.filename)
                    && !request.pflags.contains(OpenFlags::CREATE)
                {
                    Packet::error(request.id, StatusCode::NoSuchFile)
                } else {
                    files.entry(request.filename.clone()).or_default();
                    if request.pflags.contains(OpenFlags::TRUNCATE) {
                        files.get_mut(&request.filename).unwrap().clear();
                    }
                    next_handle += 1;
                    let handle = next_handle.to_string();
                    handles.insert(handle.clone(), request.filename);
                    Packet::Handle(Handle {
                        id: request.id,
                        handle,
                    })
                }
            }
            Packet::Write(request) => {
                state.write_requests.fetch_add(1, Ordering::SeqCst);
                if config.disconnect_offset == Some(request.offset) {
                    break;
                }
                let path = handles.get(&request.handle).unwrap();
                let status = if config.fail_offset == Some(request.offset) {
                    StatusCode::PermissionDenied
                } else if request.data.len() > config.write_limit {
                    StatusCode::Failure
                } else {
                    let mut files = state.files.lock().unwrap();
                    let file = files.get_mut(path).unwrap();
                    let offset = request.offset as usize;
                    file.resize(file.len().max(offset + request.data.len()), 0);
                    file[offset..offset + request.data.len()].copy_from_slice(&request.data);
                    StatusCode::Ok
                };
                let network = config
                    .phases
                    .iter()
                    .rev()
                    .find(|(at, _)| received_bytes >= *at)
                    .map(|(_, network)| *network)
                    .or_else(|| {
                        config
                            .change
                            .filter(|(at, _)| received_bytes >= *at)
                            .map(|(_, network)| network)
                    })
                    .unwrap_or(config.network);
                received_bytes += request.data.len() as u64;
                service_until = service_until.max(Instant::now())
                    + config.request_overhead
                    + Duration::from_secs_f64(
                        request.data.len() as f64 / network.bytes_per_second as f64,
                    );
                let when = service_until
                    + network.latency
                    + if request.offset == 0 {
                        config.first_ack_delay
                    } else {
                        Duration::ZERO
                    };
                let tx = tx.clone();
                replies.spawn(async move {
                    tokio::time::sleep_until(when).await;
                    let _ = tx.send(Packet::error(request.id, status));
                });
                continue;
            }
            Packet::Read(request) => {
                state.read_requests.fetch_add(1, Ordering::SeqCst);
                if config.disconnect_offset == Some(request.offset) {
                    break;
                }
                let path = handles.get(&request.handle).unwrap();
                let files = state.files.lock().unwrap();
                let file = files.get(path).unwrap();
                let offset = request.offset as usize;
                let length =
                    (request.len as usize).min(config.read_reply_limit.unwrap_or(usize::MAX));
                let response = if config.fail_offset == Some(request.offset) {
                    Packet::error(request.id, StatusCode::PermissionDenied)
                } else if offset >= file.len() {
                    Packet::error(request.id, StatusCode::Eof)
                } else {
                    Packet::Data(Data {
                        id: request.id,
                        data: file[offset..file.len().min(offset + length)].to_vec(),
                    })
                };
                let network = config
                    .phases
                    .iter()
                    .rev()
                    .find(|(at, _)| received_bytes >= *at)
                    .map(|(_, network)| *network)
                    .or_else(|| {
                        config
                            .change
                            .filter(|(at, _)| received_bytes >= *at)
                            .map(|(_, network)| network)
                    })
                    .unwrap_or(config.network);
                received_bytes += length as u64;
                service_until = service_until.max(Instant::now())
                    + config.request_overhead
                    + Duration::from_secs_f64(length as f64 / network.bytes_per_second as f64);
                let when = service_until
                    + network.latency
                    + if request.offset == 0 {
                        config.first_ack_delay
                    } else {
                        Duration::ZERO
                    };
                let tx = tx.clone();
                replies.spawn(async move {
                    tokio::time::sleep_until(when).await;
                    let _ = tx.send(response);
                });
                continue;
            }
            Packet::Fstat(request) => {
                let path = handles.get(&request.handle).unwrap();
                let size = state.files.lock().unwrap()[path].len() as u64;
                Packet::Attrs(Attrs {
                    id: request.id,
                    attrs: FileAttributes {
                        size: Some(size),
                        ..FileAttributes::empty()
                    },
                })
            }
            Packet::FSetStat(request) => {
                let path = handles.get(&request.handle).unwrap();
                if let Some(size) = request.attrs.size {
                    state
                        .files
                        .lock()
                        .unwrap()
                        .get_mut(path)
                        .unwrap()
                        .resize(size as usize, 0);
                }
                Packet::error(request.id, StatusCode::Ok)
            }
            Packet::Stat(xsftp_sftp::protocol::Stat { id, path })
            | Packet::Lstat(xsftp_sftp::protocol::Lstat { id, path }) => {
                let files = state.files.lock().unwrap();
                if let Some(file) = files.get(&path) {
                    Packet::Attrs(Attrs {
                        id,
                        attrs: FileAttributes {
                            size: Some(file.len() as u64),
                            permissions: Some(0o100644),
                            ..FileAttributes::empty()
                        },
                    })
                } else if state.dirs.lock().unwrap().contains(&path) {
                    Packet::Attrs(Attrs {
                        id,
                        attrs: FileAttributes {
                            size: Some(0),
                            permissions: Some(0o40755),
                            ..FileAttributes::empty()
                        },
                    })
                } else {
                    Packet::error(id, StatusCode::NoSuchFile)
                }
            }
            Packet::RealPath(request) => {
                let path = if request.path == "." {
                    "/".to_string()
                } else {
                    request.path
                };
                Packet::Name(Name {
                    id: request.id,
                    files: vec![File::dummy(path)],
                })
            }
            Packet::MkDir(request) => {
                state.dirs.lock().unwrap().insert(request.path);
                Packet::error(request.id, StatusCode::Ok)
            }
            Packet::OpenDir(request) => {
                if !state.dirs.lock().unwrap().contains(&request.path) {
                    Packet::error(request.id, StatusCode::NoSuchFile)
                } else {
                    next_handle += 1;
                    let handle = next_handle.to_string();
                    handles.insert(handle.clone(), request.path);
                    Packet::Handle(Handle {
                        id: request.id,
                        handle,
                    })
                }
            }
            Packet::ReadDir(request) => {
                if !listed.insert(request.handle.clone()) {
                    Packet::error(request.id, StatusCode::Eof)
                } else {
                    let path = handles.get(&request.handle).unwrap();
                    let prefix = format!("{}/", path.trim_end_matches('/'));
                    let mut files: Vec<_> = state
                        .files
                        .lock()
                        .unwrap()
                        .iter()
                        .filter_map(|(name, bytes)| {
                            let relative = name.strip_prefix(&prefix)?;
                            if relative.contains('/') {
                                return None;
                            }
                            Some(File::new(
                                relative,
                                FileAttributes {
                                    size: Some(bytes.len() as u64),
                                    permissions: Some(0o100644),
                                    ..FileAttributes::empty()
                                },
                            ))
                        })
                        .collect();
                    files.extend(state.dirs.lock().unwrap().iter().filter_map(|name| {
                        let relative = name.strip_prefix(&prefix)?;
                        if relative.is_empty() || relative.contains('/') { return None; }
                        Some(File::new(relative, FileAttributes {
                            permissions: Some(0o40755), ..FileAttributes::empty()
                        }))
                    }));
                    Packet::Name(Name {
                        id: request.id,
                        files,
                    })
                }
            }
            Packet::Rename(request) => {
                let mut files = state.files.lock().unwrap();
                if state.deny_rename.lock().unwrap().contains(&request.oldpath) || files.contains_key(&request.newpath) {
                    Packet::error(request.id, StatusCode::Failure)
                } else if let Some(bytes) = files.remove(&request.oldpath) {
                    files.insert(request.newpath, bytes);
                    Packet::error(request.id, StatusCode::Ok)
                } else if state.dirs.lock().unwrap().contains(&request.oldpath) {
                    let prefix = format!("{}/", request.oldpath.trim_end_matches('/'));
                    let moved: Vec<_> = files.keys().filter(|path| path.starts_with(&prefix)).cloned().collect();
                    for path in moved {
                        let bytes = files.remove(&path).unwrap();
                        files.insert(format!("{}{}", request.newpath, &path[request.oldpath.len()..]), bytes);
                    }
                    let mut dirs = state.dirs.lock().unwrap();
                    let moved: Vec<_> = dirs.iter().filter(|path| **path == request.oldpath || path.starts_with(&prefix)).cloned().collect();
                    for path in moved {
                        dirs.remove(&path);
                        dirs.insert(format!("{}{}", request.newpath, &path[request.oldpath.len()..]));
                    }
                    Packet::error(request.id, StatusCode::Ok)
                } else {
                    Packet::error(request.id, StatusCode::NoSuchFile)
                }
            }
            Packet::Extended(request)
                if request.request == "posix-rename@openssh.com"
                    && config.advertise_posix_rename =>
            {
                let mut bytes = request.data.as_slice();
                let mut path = || {
                    let len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
                    let value = std::str::from_utf8(&bytes[4..4 + len]).unwrap().to_string();
                    bytes = &bytes[4 + len..];
                    value
                };
                let from = path();
                let to = path();
                let mut files = state.files.lock().unwrap();
                if state.fail_replace.load(Ordering::SeqCst) || state.deny_rename.lock().unwrap().contains(&from) {
                    Packet::error(request.id, StatusCode::PermissionDenied)
                } else if let Some(data) = files.remove(&from) {
                    files.insert(to.clone(), data);
                    state.busy.lock().unwrap().remove(&to);
                    Packet::error(request.id, StatusCode::Ok)
                } else {
                    Packet::error(request.id, StatusCode::NoSuchFile)
                }
            }
            Packet::RmDir(request) => {
                state.dirs.lock().unwrap().remove(&request.path);
                Packet::error(request.id, StatusCode::Ok)
            }
            Packet::SetStat(request) => {
                if let Some(size) = request.attrs.size {
                    if let Some(file) = state.files.lock().unwrap().get_mut(&request.path) {
                        file.resize(size as usize, 0);
                    }
                }
                Packet::error(request.id, StatusCode::Ok)
            }
            Packet::Close(request) => {
                handles.remove(&request.handle);
                Packet::error(request.id, StatusCode::Ok)
            }
            Packet::Remove(request) => {
                state.files.lock().unwrap().remove(&request.filename);
                Packet::error(request.id, StatusCode::Ok)
            }
            packet => Packet::error(packet.get_request_id(), StatusCode::OpUnsupported),
        };
        if tx.send(response).is_err() {
            break;
        }
    }
    replies.abort_all();
    writer.abort();
}

pub fn payload(length: usize) -> Vec<u8> {
    let mut state = 0x1234_5678_u64;
    (0..length)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}
