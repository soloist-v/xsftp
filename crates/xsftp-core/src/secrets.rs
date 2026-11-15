use std::fs;
use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use rand::Rng;

use crate::error::{Error, Result};

const SERVICE: &str = "xsftp";

#[derive(Clone, Debug)]
pub struct StoredSecret {
    pub keyring_id: Option<String>,
    pub secret_blob: Option<String>,
}

#[derive(Clone)]
pub struct Secrets {
    master_path: PathBuf,
    prefer_keyring: bool,
}

impl Secrets {
    pub fn open(data_dir: &Path) -> Result<Self> {
        fs::create_dir_all(data_dir)?;
        Ok(Self {
            master_path: data_dir.join("master.key"),
            prefer_keyring: std::env::var_os("XSFTP_NO_KEYRING").is_none(),
        })
    }

    pub fn file_only(data_dir: &Path) -> Result<Self> {
        let mut secrets = Self::open(data_dir)?;
        secrets.prefer_keyring = false;
        Ok(secrets)
    }

    pub fn store(&self, session_id: &str, secret: &str) -> Result<StoredSecret> {
        if self.prefer_keyring {
            match keyring::Entry::new(SERVICE, session_id) {
                Ok(entry) => match entry.set_password(secret) {
                    Ok(()) => {
                        return Ok(StoredSecret {
                            keyring_id: Some(format!("keyring:{session_id}")),
                            secret_blob: None,
                        });
                    }
                    Err(err) => {
                        tracing::warn!("keyring store failed, using encrypted file: {err}");
                    }
                },
                Err(err) => {
                    tracing::warn!("keyring unavailable, using encrypted file: {err}");
                }
            }
        }
        let blob = self.encrypt(secret.as_bytes())?;
        Ok(StoredSecret {
            keyring_id: Some(format!("file:{session_id}")),
            secret_blob: Some(blob),
        })
    }

    pub fn load(&self, stored: &StoredSecret) -> Result<String> {
        if let Some(id) = stored.keyring_id.as_deref() {
            if let Some(session_id) = id.strip_prefix("keyring:") {
                let entry = keyring::Entry::new(SERVICE, session_id)
                    .map_err(|err| Error::message(err.to_string()))?;
                return entry.get_password().map_err(|_| {
                    Error::message("没有找到已保存的密码，请在编辑会话时重新填写一次")
                });
            }
        }
        let blob = stored
            .secret_blob
            .as_deref()
            .ok_or_else(|| Error::message("missing secret"))?;
        let bytes = self.decrypt(blob)?;
        String::from_utf8(bytes).map_err(|err| Error::message(err.to_string()))
    }

    pub fn delete(&self, stored: &StoredSecret) -> Result<()> {
        if let Some(id) = stored.keyring_id.as_deref() {
            if let Some(session_id) = id.strip_prefix("keyring:") {
                if let Ok(entry) = keyring::Entry::new(SERVICE, session_id) {
                    let _ = entry.delete_credential();
                }
            }
        }
        Ok(())
    }

    fn encrypt(&self, plaintext: &[u8]) -> Result<String> {
        let cipher = Aes256Gcm::new_from_slice(&self.master_key()?)
            .map_err(|err| Error::message(err.to_string()))?;
        let mut nonce_bytes = [0u8; 12];
        rand::rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::try_from(nonce_bytes.as_slice())
            .map_err(|_| Error::message("invalid nonce"))?;
        let mut cipher_text = cipher
            .encrypt(&nonce, plaintext)
            .map_err(|err| Error::message(err.to_string()))?;
        let mut packed = nonce_bytes.to_vec();
        packed.append(&mut cipher_text);
        Ok(B64.encode(packed))
    }

    fn decrypt(&self, blob: &str) -> Result<Vec<u8>> {
        let packed = B64
            .decode(blob)
            .map_err(|err| Error::message(err.to_string()))?;
        if packed.len() < 12 {
            return Err(Error::message("secret blob is truncated"));
        }
        let (nonce_bytes, cipher_text) = packed.split_at(12);
        let cipher = Aes256Gcm::new_from_slice(&self.master_key()?)
            .map_err(|err| Error::message(err.to_string()))?;
        let nonce = Nonce::try_from(nonce_bytes).map_err(|_| Error::message("invalid nonce"))?;
        cipher
            .decrypt(&nonce, cipher_text)
            .map_err(|err| Error::message(err.to_string()))
    }

    fn master_key(&self) -> Result<[u8; 32]> {
        if self.master_path.exists() {
            let bytes = fs::read(&self.master_path)?;
            let mut key = [0u8; 32];
            if bytes.len() != 32 {
                return Err(Error::message("master key has the wrong length"));
            }
            key.copy_from_slice(&bytes);
            return Ok(key);
        }
        let mut key = [0u8; 32];
        rand::rng().fill_bytes(&mut key);
        fs::write(&self.master_path, key)?;
        restrict_private(&self.master_path)?;
        Ok(key)
    }
}

fn restrict_private(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_secret_roundtrip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let secrets = Secrets::file_only(dir.path()).expect("secrets");
        let stored = secrets.store("s1", "p@ss word").expect("store");
        assert!(stored.secret_blob.is_some());
        let loaded = secrets.load(&stored).expect("load");
        assert_eq!(loaded, "p@ss word");
    }
}
