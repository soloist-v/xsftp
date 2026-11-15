use russh_sftp::client::error::Error as ProtocolError;
use russh_sftp::protocol::StatusCode;

use crate::{Error, FileAttributes, Reader, Session, TransferOptions, WriteMode, Writer};

#[derive(Debug)]
pub struct DirEntry {
    pub name: String,
    pub metadata: FileAttributes,
}

impl Session {
    pub async fn open_reader(&self, path: &str, start: u64) -> Result<Reader, Error> {
        self.open_reader_with(path, start, TransferOptions::default())
            .await
    }

    pub async fn open_reader_with(
        &self,
        path: &str,
        start: u64,
        options: TransferOptions,
    ) -> Result<Reader, Error> {
        Reader::open(self, path, start, None, options).await
    }

    pub async fn open_writer(&self, path: &str, mode: WriteMode) -> Result<Writer, Error> {
        self.open_writer_with(path, mode, TransferOptions::default())
            .await
    }

    pub async fn open_writer_with(
        &self,
        path: &str,
        mode: WriteMode,
        options: TransferOptions,
    ) -> Result<Writer, Error> {
        Writer::open(self, path, mode, options).await
    }

    pub async fn read_at(&self, path: &str, offset: u64, length: usize) -> Result<Vec<u8>, Error> {
        if length == 0 {
            return Ok(Vec::new());
        }
        let mut reader =
            Reader::open(self, path, offset, Some(length), TransferOptions::default()).await?;
        let mut bytes = Vec::with_capacity(length.min(1024 * 1024));
        while bytes.len() < length {
            let chunk = reader.read_chunk(length - bytes.len()).await?;
            if chunk.is_empty() {
                break;
            }
            bytes.extend_from_slice(&chunk);
        }
        reader.finish().await?;
        Ok(bytes)
    }

    pub async fn write_at(&self, path: &str, offset: u64, data: &[u8]) -> Result<(), Error> {
        let mut writer = self.open_writer(path, WriteMode::At(offset)).await?;
        writer.write(data).await?;
        writer.finish().await?;
        Ok(())
    }

    pub async fn reset_file(&self, path: &str) -> Result<(), Error> {
        self.open_writer(path, WriteMode::Truncate)
            .await?
            .finish()
            .await?;
        Ok(())
    }

    pub async fn metadata(&self, path: &str) -> Result<FileAttributes, Error> {
        self.ensure_live()?;
        Ok(self.raw.stat(path).await.map_err(|err| self.protocol_error(err))?.attrs)
    }

    pub async fn symlink_metadata(&self, path: &str) -> Result<FileAttributes, Error> {
        self.ensure_live()?;
        Ok(self.raw.lstat(path).await.map_err(|err| self.protocol_error(err))?.attrs)
    }

    pub async fn canonicalize(&self, path: &str) -> Result<String, Error> {
        self.ensure_live()?;
        self.raw
            .realpath(path)
            .await.map_err(|err| self.protocol_error(err))?
            .files
            .into_iter()
            .next()
            .map(|file| file.filename)
            .ok_or(Error::InvalidRead)
    }

    pub async fn read_dir(&self, path: &str) -> Result<Vec<DirEntry>, Error> {
        let mut guard = self.file_guard()?;
        guard.handle = self.raw.opendir(path).await?.handle;
        let mut entries = Vec::new();
        loop {
            match self.raw.readdir(&guard.handle).await {
                Ok(names) => {
                    // Some servers signal end of directory with an empty NAME.
                    if names.files.is_empty() {
                        break;
                    }
                    entries.extend(
                        names
                            .files
                            .into_iter()
                            .filter(|file| file.filename != "." && file.filename != "..")
                            .map(|file| DirEntry {
                                name: file.filename,
                                metadata: file.attrs,
                            }),
                    );
                }
                Err(ProtocolError::Status(status)) if status.status_code == StatusCode::Eof => {
                    break
                }
                Err(error) => return Err(error.into()),
            }
        }
        guard.close().await?;
        Ok(entries)
    }

    pub async fn set_metadata(&self, path: &str, attrs: FileAttributes) -> Result<(), Error> {
        self.ensure_live()?;
        self.raw.setstat(path, attrs).await?;
        Ok(())
    }

    pub async fn create_dir(&self, path: &str) -> Result<(), Error> {
        self.ensure_live()?;
        self.raw.mkdir(path, FileAttributes::empty()).await?;
        Ok(())
    }

    pub async fn rename(&self, from: &str, to: &str) -> Result<(), Error> {
        self.ensure_live()?;
        self.raw.rename(from, to).await?;
        Ok(())
    }

    pub fn supports_atomic_replace(&self) -> bool {
        self.atomic_replace
    }

    /// POSIX rename replaces the destination in one server-side operation.
    /// Keep ordinary v3 RENAME separate: it must refuse an existing path.
    pub async fn replace_file(&self, from: &str, to: &str) -> Result<(), Error> {
        self.ensure_live()?;
        if !self.atomic_replace {
            return Err(Error::AtomicReplaceUnsupported);
        }
        let mut data = Vec::new();
        for path in [from, to] {
            data.extend_from_slice(&(path.len() as u32).to_be_bytes());
            data.extend_from_slice(path.as_bytes());
        }
        match self.raw.extended("posix-rename@openssh.com", data).await? {
            russh_sftp::protocol::Packet::Status(status) if status.status_code == StatusCode::Ok => Ok(()),
            russh_sftp::protocol::Packet::Status(status) => Err(ProtocolError::Status(status).into()),
            _ => Err(ProtocolError::UnexpectedPacket.into()),
        }
    }

    pub async fn remove_file(&self, path: &str) -> Result<(), Error> {
        self.remove(path).await
    }

    pub async fn remove_dir(&self, path: &str) -> Result<(), Error> {
        self.ensure_live()?;
        self.raw.rmdir(path).await?;
        Ok(())
    }
}
