//! Access keys. A secret is derived from the store's root key and the access key, so the index
//! holds no secret: reading the database gives nobody access.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::hmac;
use ring::rand::{SecureRandom as _, SystemRandom};

use crate::StoreError;

/// Where the root key comes from when it is not in the store's folder.
pub const ROOT_KEY_ENV: &str = "BLOK_OBJECTS_ROOT_KEY";

/// The key every secret is derived from. Changing it changes every secret.
#[derive(Clone)]
pub struct RootKey(hmac::Key);

impl std::fmt::Debug for RootKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RootKey(..)")
    }
}

impl RootKey {
    /// At least 32 characters.
    pub fn new(text: &str) -> Result<Self, StoreError> {
        let text = text.trim();
        if text.len() < 32 {
            return Err(StoreError::Replica(format!(
                "the root key ({ROOT_KEY_ENV}) needs at least 32 characters"
            )));
        }
        Ok(Self(hmac::Key::new(hmac::HMAC_SHA256, text.as_bytes())))
    }

    /// From the environment, else from `<data>/root.key`, which is made on first use.
    pub fn load(data: &Path) -> Result<Self, StoreError> {
        if let Ok(text) = std::env::var(ROOT_KEY_ENV) {
            return Self::new(&text);
        }
        let path = data.join("root.key");
        match fs::read_to_string(&path) {
            Ok(text) => Self::new(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(data)?;
                let text = random(32)?;
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&path)?;
                file.write_all(text.as_bytes())?;
                file.sync_all()?;
                fs::File::open(data)?.sync_all()?;
                Self::new(&text)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// The secret of `access_key`.
    pub fn secret(&self, access_key: &str) -> String {
        let text = format!("blok-objects/secret/v1/{access_key}");
        URL_SAFE_NO_PAD.encode(hmac::sign(&self.0, text.as_bytes()))
    }
}

/// `bytes` random bytes as URL-safe text.
pub fn random(bytes: usize) -> Result<String, StoreError> {
    let mut raw = vec![0; bytes];
    SystemRandom::new()
        .fill(&mut raw)
        .map_err(|_| StoreError::Replica("no random numbers".to_owned()))?;
    Ok(URL_SAFE_NO_PAD.encode(raw))
}

/// A new access key: `BLOK` and 16 letters or digits.
pub fn new_access_key() -> Result<String, StoreError> {
    const LETTERS: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut raw = [0; 16];
    SystemRandom::new()
        .fill(&mut raw)
        .map_err(|_| StoreError::Replica("no random numbers".to_owned()))?;
    let tail: String = raw
        .iter()
        .map(|b| char::from(LETTERS[usize::from(b & 31)]))
        .collect();
    Ok(format!("BLOK{tail}"))
}
