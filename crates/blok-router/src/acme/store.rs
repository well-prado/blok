//! The on-disk certificate store: the ACME account key and every issued certificate, each
//! written to a temporary file, fsynced, renamed over the old one and its directory fsynced
//! before it is used, so a `kill -9` at any moment leaves either the old file or the new one
//! whole and a restart serves from disk. Keys are readable by their owner only (`0600`, the
//! directories `0700`).

use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::acme::AcmeError;
use crate::tls::CertEntry;

const ACCOUNT_KEY: &str = "account.key.pem";
const CERTS: &str = "certs";
const SUFFIX: &str = ".json";

/// One issued certificate as stored: its hostnames, the PEM chain (leaf first) and the PEM key.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCert {
    /// The hostnames of the order, as configured.
    pub names: Vec<String>,
    /// The PEM chain the CA returned, leaf first.
    pub chain_pem: String,
    /// The certificate's PEM private key (PKCS#8).
    pub key_pem: String,
}

impl std::fmt::Debug for StoredCert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredCert")
            .field("names", &self.names)
            .finish_non_exhaustive()
    }
}

impl StoredCert {
    /// The entry for the SNI table.
    pub fn entry(&self) -> CertEntry {
        CertEntry {
            hosts: self.names.clone(),
            chain_pem: self.chain_pem.clone().into_bytes(),
            key_pem: self.key_pem.clone().into_bytes(),
        }
    }
}

/// A store directory: `account.key.pem` and `certs/<first hostname>.json`, one file per
/// certificate so its chain and key change together.
#[derive(Debug, Clone)]
pub struct CertStore {
    dir: PathBuf,
}

fn io_error(path: &Path, err: &std::io::Error) -> AcmeError {
    AcmeError::Store(format!("{}: {err}", path.display()))
}

impl CertStore {
    /// Opens (creating it, `0700`) the store at `dir`.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, AcmeError> {
        let store = Self { dir: dir.into() };
        let certs = store.dir.join(CERTS);
        fs::create_dir_all(&certs).map_err(|err| io_error(&certs, &err))?;
        private_dir(&store.dir)?;
        private_dir(&certs)?;
        Ok(store)
    }

    /// The store's directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The account key (PEM), if one was saved.
    pub fn load_account_key(&self) -> Result<Option<String>, AcmeError> {
        read_optional(&self.dir.join(ACCOUNT_KEY))
    }

    /// Saves the account key (PEM) durably.
    pub fn save_account_key(&self, pem: &str) -> Result<(), AcmeError> {
        write_atomic(&self.dir.join(ACCOUNT_KEY), pem.as_bytes())
    }

    /// Every stored certificate. A file that does not parse is skipped with a warning (a
    /// leftover temporary file never ends in `.json`).
    pub fn load_all(&self) -> Result<Vec<StoredCert>, AcmeError> {
        let dir = self.dir.join(CERTS);
        let entries = fs::read_dir(&dir).map_err(|err| io_error(&dir, &err))?;
        let mut certs = Vec::new();
        for entry in entries {
            let path = entry.map_err(|err| io_error(&dir, &err))?.path();
            if !path.to_string_lossy().ends_with(SUFFIX) {
                continue;
            }
            let bytes = fs::read(&path).map_err(|err| io_error(&path, &err))?;
            match serde_json::from_slice::<StoredCert>(&bytes) {
                Ok(cert) => certs.push(cert),
                Err(err) => {
                    tracing::warn!(path = %path.display(), error = %err, "unreadable certificate skipped");
                }
            }
        }
        certs.sort_by(|a, b| a.names.cmp(&b.names));
        Ok(certs)
    }

    /// Saves `cert` durably, replacing the one stored for the same first hostname.
    pub fn save(&self, cert: &StoredCert) -> Result<(), AcmeError> {
        let json =
            serde_json::to_vec_pretty(cert).map_err(|err| AcmeError::Store(err.to_string()))?;
        write_atomic(&self.cert_path(&cert.names)?, &json)
    }

    fn cert_path(&self, names: &[String]) -> Result<PathBuf, AcmeError> {
        let first = names
            .first()
            .ok_or_else(|| AcmeError::Config("a certificate needs a hostname".to_owned()))?;
        let file: String = first
            .chars()
            .map(|c| match c {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' => c.to_ascii_lowercase(),
                _ => '_',
            })
            .collect();
        Ok(self.dir.join(CERTS).join(format!("{file}{SUFFIX}")))
    }
}

fn read_optional(path: &Path) -> Result<Option<String>, AcmeError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io_error(path, &err)),
    }
}

/// Writes `bytes` to `path` so that a crash leaves either the old file or the new one: a
/// private temporary file beside it, fsynced, renamed over `path`, then the directory fsynced.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), AcmeError> {
    let dir = path
        .parent()
        .ok_or_else(|| AcmeError::Store(format!("{} has no directory", path.display())))?;
    let tmp = path.with_extension("tmp");
    let mut file = private_file(&tmp)?;
    file.write_all(bytes).map_err(|err| io_error(&tmp, &err))?;
    file.sync_all().map_err(|err| io_error(&tmp, &err))?;
    drop(file);
    fs::rename(&tmp, path).map_err(|err| io_error(path, &err))?;
    sync_dir(dir)
}

#[cfg(unix)]
fn private_file(path: &Path) -> Result<File, AcmeError> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .map_err(|err| io_error(path, &err))?;
    // A temporary file left by an older umask or a crash keeps its mode: set it again.
    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|err| io_error(path, &err))?;
    Ok(file)
}

#[cfg(not(unix))]
fn private_file(path: &Path) -> Result<File, AcmeError> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|err| io_error(path, &err))
}

#[cfg(unix)]
fn private_dir(dir: &Path) -> Result<(), AcmeError> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(|err| io_error(dir, &err))
}

#[cfg(not(unix))]
fn private_dir(_dir: &Path) -> Result<(), AcmeError> {
    Ok(())
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> Result<(), AcmeError> {
    File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(|err| io_error(dir, &err))
}

#[cfg(not(unix))]
fn sync_dir(_dir: &Path) -> Result<(), AcmeError> {
    Ok(())
}
