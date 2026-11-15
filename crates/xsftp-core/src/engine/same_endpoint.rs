//! Same-machine operations keep one task. SSH copies run on the server; a
//! directory merge walks entries inside this worker to preserve conflict choices.
use super::*;
use crate::terminal::shell_quote;

const SERVER_TOOLS: &str = "command -v cp >/dev/null 2>&1 && command -v mv >/dev/null 2>&1 && cp --help >/dev/null 2>&1 && mv --help >/dev/null 2>&1";

pub(super) async fn server_tools(
    registry: &SessionRegistry,
    session: &Session,
    cancel: &CancellationToken,
) -> Result<bool> {
    match ops::cancellable(cancel, registry.exec_sftp(session, SERVER_TOOLS)).await {
        Ok(()) => Ok(true),
        Err(Error::Cancelled) => Err(Error::Cancelled),
        Err(err) if err.is_connection_error() => Err(err),
        Err(_) => Ok(false), // SFTP-only accounts and missing server utilities.
    }
}

fn copy_command(from: &str, to: &str, directory: bool) -> Result<String> {
    if from.contains('\0') || to.contains('\0') {
        return Err(Error::message("文件路径包含无效字符"));
    }
    let flags = if directory { "-a" } else { "-p" };
    Ok(format!(
        "cp {flags} -- {} {}",
        shell_quote(from),
        shell_quote(to)
    ))
}

pub(super) async fn confirm_move(fs: &dyn RemoteFs, source: &str) -> Result<()> {
    match fs.is_symlink(source).await {
        Err(err) if err.is_not_found() => return Ok(()),
        Err(err) => return Err(err),
        Ok(true) => return Err(Error::message("源链接尚未移动，目标可能已存在")),
        Ok(false) => {}
    }
    match fs.stat(source).await {
        Err(err) if err.is_not_found() => Ok(()),
        Err(err) => Err(err),
        Ok(_) => Err(Error::message("源文件尚未完整移动，目标可能已存在")),
    }
}

pub(super) async fn server_copy(
    registry: &SessionRegistry,
    session: &Session,
    fs: &dyn RemoteFs,
    from: &str,
    to: &str,
    directory: bool,
    overwrite: bool,
    cancel: &CancellationToken,
) -> Result<()> {
    let resolved;
    let to = if overwrite && !directory {
        resolved = fs.canonicalize(to).await?;
        resolved.as_str()
    } else {
        to
    };
    let parent =
        paths::parent(PROTOCOL_SFTP, to).ok_or_else(|| Error::message("无法确定目标父目录"))?;
    let stage = paths::join(
        PROTOCOL_SFTP,
        &parent,
        &format!(".xsftp-copy-{}.part", uuid::Uuid::new_v4()),
    );
    let command = copy_command(from, &stage, directory)?;
    let result = async {
        ops::cancellable(cancel, registry.exec_sftp(session, &command)).await?;
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if overwrite && fs.supports_atomic_replace() {
            fs.replace_file(&stage, to).await
        } else if overwrite {
            let command = format!("mv -fT -- {} {}", shell_quote(&stage), shell_quote(to));
            ops::cancellable(cancel, registry.exec_sftp(session, &command)).await
        } else {
            fs.rename_noreplace(&stage, to).await
        }
    }
    .await;
    if result.is_err() {
        let cleanup = async {
            let fresh = registry.transfer(session).await?;
            crate::fs::remove_tree(fresh.as_ref(), &stage, directory).await
        };
        let _ = tokio::time::timeout(Duration::from_secs(3), cleanup).await;
    }
    result
}

impl Inner {
    pub(super) async fn same_endpoint_tree(
        &self,
        task: &mut TaskRecord,
        session: &Session,
        cancel: &CancellationToken,
    ) -> Result<Stop> {
        let fs = self.registry.transfer(session).await?;
        let mut tree = Tree {
            inner: self,
            root: task.clone(),
            session,
            fs,
            cancel,
            moving: task.op == OP_MOVE,
            server: None,
            bytes: 0,
            known: true,
        };
        self.db.set_task_progress(&task.id, 0, 0, None).await?;
        let complete = tree
            .entry(task.source_path.clone(), task.dest_path.clone(), true, true)
            .await?;
        self.db
            .set_task_progress(
                &task.id,
                tree.bytes,
                tree.bytes,
                if complete && tree.known {
                    Some(tree.bytes)
                } else {
                    None
                },
            )
            .await?;
        Ok(if complete { Stop::Done } else { Stop::Skipped })
    }
}

struct Tree<'a> {
    inner: &'a Inner,
    root: TaskRecord,
    session: &'a Session,
    fs: Arc<dyn RemoteFs>,
    cancel: &'a CancellationToken,
    moving: bool,
    server: Option<bool>,
    bytes: u64,
    known: bool,
}

impl Tree<'_> {
    async fn server_available(&mut self) -> Result<bool> {
        if self.session.protocol != PROTOCOL_SFTP {
            return Ok(false);
        }
        if let Some(available) = self.server {
            return Ok(available);
        }
        let available = server_tools(&self.inner.registry, self.session, self.cancel).await?;
        self.server = Some(available);
        Ok(available)
    }

    async fn progress(&mut self, size: Option<u64>) -> Result<()> {
        if let Some(size) = size {
            self.bytes += size;
        } else {
            self.known = false;
        }
        self.inner
            .db
            .set_task_progress(&self.root.id, self.bytes, self.bytes, None)
            .await
    }

    async fn entry(
        &mut self,
        from: String,
        to: String,
        directory: bool,
        root: bool,
    ) -> Result<bool> {
        if self.cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        let mut entry = self.root.clone();
        entry.source_path = from;
        entry.dest_path = to;
        entry.is_dir = directory;
        let link = self.fs.is_symlink(&entry.source_path).await?;
        let directory = directory && !link;
        entry.is_dir = directory;
        if !link {
            self.inner
                .check_transfer_alias(&entry, &self.fs, &self.session.protocol)
                .await?;
        } else if entry.source_path == entry.dest_path {
            return Err(Error::message("源和目标是同一文件"));
        }
        let source_size = if link {
            None
        } else {
            self.fs.stat(&entry.source_path).await?.size
        };
        let target = self
            .inner
            .settle_entry(
                &mut entry,
                &self.fs,
                &self.session.protocol,
                directory,
                EXISTS_TITLE,
                self.cancel,
                root,
            )
            .await?;
        if matches!(target, Target::Skip) {
            return Ok(false);
        }
        let merging = matches!(target, Target::Merge);
        let replacing = matches!(target, Target::Replace);
        if self.moving && !merging {
            let renamed = if replacing && self.fs.supports_atomic_replace() {
                self.fs
                    .replace_file(&entry.source_path, &entry.dest_path)
                    .await
            } else {
                self.fs.rename(&entry.source_path, &entry.dest_path).await
            };
            match renamed {
                Ok(()) => {
                    self.progress(source_size).await?;
                    return Ok(true);
                }
                Err(err) if err.is_connection_error() => return Err(err),
                Err(_) => {} // Cross-filesystem moves copy in place on the server.
            }
        }
        if !merging && self.server_available().await? {
            if self.moving {
                let flags = if replacing { "-fT" } else { "-nT" };
                let command = format!(
                    "mv {flags} -- {} {}",
                    shell_quote(&entry.source_path),
                    shell_quote(&entry.dest_path)
                );
                ops::cancellable(
                    self.cancel,
                    self.inner.registry.exec_sftp(self.session, &command),
                )
                .await?;
                confirm_move(self.fs.as_ref(), &entry.source_path).await?;
            } else {
                server_copy(
                    &self.inner.registry,
                    self.session,
                    self.fs.as_ref(),
                    &entry.source_path,
                    &entry.dest_path,
                    directory,
                    replacing,
                    self.cancel,
                )
                .await?;
            }
            self.progress(source_size).await?;
            return Ok(true);
        }
        if directory {
            if !merging {
                self.fs.mkdir(&entry.dest_path).await?;
            }
            let children = self.fs.list(&entry.source_path).await?;
            let mut ordered = Vec::with_capacity(children.len());
            for child in children {
                let link = self.moving && self.fs.is_symlink(&child.path).await?;
                ordered.push((!link, child));
            }
            // Move links while their source targets still exist. Following a
            // link after its sibling directory moved would see a dangling path.
            ordered.sort_by_key(|(ordinary, _)| *ordinary);
            let mut complete = true;
            for (_, child) in ordered {
                let dest = paths::join(&self.session.protocol, &entry.dest_path, &child.name);
                complete &= Box::pin(self.entry(child.path, dest, child.is_dir, false)).await?;
            }
            if self.moving && complete {
                self.fs.remove_dir(&entry.source_path).await?;
            }
            Ok(complete)
        } else {
            self.copy_file(&entry, replacing).await?;
            if self.moving {
                self.fs.remove_file(&entry.source_path).await?;
            }
            self.progress(source_size).await?;
            Ok(true)
        }
    }

    async fn copy_file(&mut self, entry: &TaskRecord, replacing: bool) -> Result<()> {
        let replacement = if replacing {
            match Replacement::create(self.fs.as_ref(), &entry.dest_path).await {
                Err(Error::Io(err)) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                    self.fs = self.inner.registry.transfer(self.session).await?;
                    None
                }
                result => result?,
            }
        } else {
            None
        };
        let path = replacement
            .as_ref()
            .map_or(entry.dest_path.as_str(), |r| r.staging_path.as_str());
        let result = async {
            self.fs.reset_file(path).await?;
            let count = if self.fs.supports_streaming() {
                let mut reader =
                    ops::cancellable(self.cancel, self.fs.open_source(&entry.source_path, 0))
                        .await?;
                let sink = ops::cancellable(self.cancel, self.fs.open_sink(path, 0)).await?;
                relay(
                    reader.as_mut(),
                    sink,
                    0,
                    &AtomicU64::new(0),
                    &AtomicU64::new(0),
                    self.cancel,
                )
                .await?
            } else {
                let mut offset = 0;
                loop {
                    let chunk = ops::cancellable(
                        self.cancel,
                        self.fs
                            .read_at(&entry.source_path, offset, crate::cache::CHUNK),
                    )
                    .await?;
                    if chunk.is_empty() {
                        break;
                    }
                    ops::cancellable(self.cancel, self.fs.write_at(path, offset, &chunk)).await?;
                    offset += chunk.len() as u64;
                }
                offset
            };
            if self
                .fs
                .stat(&entry.source_path)
                .await?
                .size
                .is_some_and(|size| size != count)
                || self.fs.stat(path).await?.size != Some(count)
            {
                return Err(Error::message("复制后文件大小不匹配，源文件已保留"));
            }
            if let Some(replacement) = &replacement {
                replacement
                    .commit(self.fs.as_ref(), count, self.cancel)
                    .await?;
            }
            Ok(())
        }
        .await;
        if result.is_err() {
            if let Some(replacement) = &replacement {
                let cleanup = async {
                    let fresh = self.inner.registry.transfer(self.session).await?;
                    fresh.remove_file(&replacement.staging_path).await
                };
                let _ = tokio::time::timeout(Duration::from_secs(3), cleanup).await;
            }
        }
        result
    }
}
