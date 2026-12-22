//! Durable file writes: a temporary file in the same folder, `fsync`, `rename`, `fsync` the folder.

use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _, chown, fchown};
use std::path::Path;

use crate::{AgentError, Result};

/// Writes `bytes` to `path` so a reader sees the old file or the new one, never a part.
/// `mode` sets the permissions from creation on (`0o600` for anything secret).
pub fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    write_owned(path, bytes, mode, None)
}

/// A user and its group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner {
    pub uid: u32,
    pub gid: u32,
}

impl Owner {
    /// The user `name` of this machine.
    pub fn named(name: &str) -> Result<Self> {
        let user = nix::unistd::User::from_name(name).map_err(std::io::Error::from)?;
        let user = user.ok_or_else(|| AgentError::Invalid(format!("no user {name:?} here")))?;
        Ok(Self {
            uid: user.uid.as_raw(),
            gid: user.gid.as_raw(),
        })
    }
}

/// [`write_atomic`] with the file given to `owner` before it takes its name.
pub fn write_owned(path: &Path, bytes: &[u8], mode: u32, owner: Option<Owner>) -> Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)?;
    let name = path
        .file_name()
        .map_or_else(|| "file".to_owned(), |n| n.to_string_lossy().into_owned());
    let tmp = dir.join(format!(".{name}.tmp.{}", std::process::id()));
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)?;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        if let Some(owner) = owner {
            fchown(&file, Some(owner.uid), Some(owner.gid))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    if let Ok(d) = File::open(dir) {
        d.sync_all()?;
    }
    Ok(())
}

/// [`write_atomic`] with `0o600`.
pub fn write_secret(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic(path, bytes, 0o600)
}

/// Creates `dir` for files `owner` reads: it can look inside (`0o750`), never add, rename or replace a
/// file, so nothing it does there changes what this process writes. Without an owner, only created.
pub fn shared_dir(dir: &Path, owner: Option<Owner>) -> Result<()> {
    fs::create_dir_all(dir)?;
    if let Some(owner) = owner {
        chown(dir, None, Some(owner.gid))?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o750))?;
    }
    Ok(())
}

/// Creates `dir` (and parents) with `0o700`.
pub fn private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}
