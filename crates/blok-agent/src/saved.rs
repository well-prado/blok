//! What a host needs to start its apps while the control plane is away: the environment of each
//! instance and the certificates of the edge, sealed in the data folder. `/run` holds the readable
//! copies and a reboot empties it.
//!
//! systemd does the sealing (`systemd-creds`): with a key only root on this host can read, and with
//! its TPM too when it has one. Without a TPM that key is on the same disk, so a copy of the whole
//! disk opens them; a copy of this folder alone does not.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::AsyncWriteExt as _;

use crate::fsutil::{private_dir, write_secret};
use crate::{AgentError, Result, note};

/// Turns bytes into a form only this host opens. `name` is sealed in: what was sealed under one name
/// does not open under another.
#[async_trait]
pub trait Seal: Send + Sync {
    async fn seal(&self, name: &str, plain: &[u8]) -> Result<Vec<u8>>;
    async fn open(&self, name: &str, sealed: &[u8]) -> Result<Vec<u8>>;
}

/// [`Seal`] with `systemd-creds`; the plain text goes through pipes only.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemdCreds;

#[async_trait]
impl Seal for SystemdCreds {
    async fn seal(&self, name: &str, plain: &[u8]) -> Result<Vec<u8>> {
        creds(&["encrypt", "--with-key=auto"], name, plain).await
    }
    async fn open(&self, name: &str, sealed: &[u8]) -> Result<Vec<u8>> {
        creds(&["decrypt"], name, sealed).await
    }
}

async fn creds(args: &[&str], name: &str, input: &[u8]) -> Result<Vec<u8>> {
    let what = format!("systemd-creds {}", args.join(" "));
    let failed = |e: std::io::Error| AgentError::Runtime(format!("{what}: {e}"));
    let mut child = tokio::process::Command::new("systemd-creds")
        .args(args)
        .arg(format!("--name={name}"))
        .args(["-", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(failed)?;
    let stdin = child.stdin.take();
    // Written while its output is read: neither pipe fills up and blocks the other.
    let write = async {
        if let Some(mut pipe) = stdin {
            // A refusal closes the pipe early; its exit code and stderr say why.
            let _ = pipe.write_all(input).await;
        }
    };
    let ((), out) = tokio::join!(write, child.wait_with_output());
    let out = out.map_err(failed)?;
    if out.status.success() {
        return Ok(out.stdout);
    }
    let why = String::from_utf8_lossy(&out.stderr);
    Err(AgentError::Runtime(format!("{what}: {}", why.trim())))
}

/// The sealed copies, one file per name.
pub struct Saved {
    dir: PathBuf,
    seal: Arc<dyn Seal>,
}

impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Saved")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

/// The name of an instance's environment, at the version the config asks for.
pub fn env_name(instance: &str, version: u64) -> String {
    format!("env.{instance}.{version}")
}

/// The name of a certificate, at the version the config asks for.
pub fn cert_name(cert: &str, version: u64) -> String {
    format!("cert.{cert}.{version}")
}

impl Saved {
    pub fn new(dir: impl Into<PathBuf>, seal: Arc<dyn Seal>) -> Self {
        Self {
            dir: dir.into(),
            seal,
        }
    }

    /// `fetched` when the control plane gave it, and a sealed copy of it is kept. When the control
    /// plane could not answer, the copy kept under the same `name`. A refusal stays a refusal.
    pub async fn or_saved<T>(&self, name: &str, fetched: Result<T>) -> Result<T>
    where
        T: Serialize + DeserializeOwned + Send + Sync,
    {
        match fetched {
            Ok(value) => {
                if let Err(e) = self.keep(name, &value).await {
                    note(&format!("{name} is not kept for a restart: {e}"));
                }
                Ok(value)
            }
            Err(AgentError::Unreachable(why)) => match self.load(name).await {
                Ok(value) => {
                    note(&format!("{name}: using the copy kept on this host ({why})"));
                    Ok(value)
                }
                Err(e) => Err(AgentError::Unreachable(format!(
                    "{why}; no copy on this host: {e}"
                ))),
            },
            Err(e) => Err(e),
        }
    }

    async fn keep<T: Serialize + Sync>(&self, name: &str, value: &T) -> Result<()> {
        let sealed = self.seal.seal(name, &serde_json::to_vec(value)?).await?;
        private_dir(&self.dir)?;
        write_secret(&self.dir.join(name), &sealed)
    }

    async fn load<T: DeserializeOwned>(&self, name: &str) -> Result<T> {
        let sealed = std::fs::read(self.dir.join(name))?;
        Ok(serde_json::from_slice(
            &self.seal.open(name, &sealed).await?,
        )?)
    }

    /// Removes every copy not named in `wanted`.
    pub fn retain(&self, wanted: &BTreeSet<String>) -> Result<()> {
        let entries = match std::fs::read_dir(&self.dir) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            if !wanted.contains(entry.file_name().to_string_lossy().as_ref()) {
                std::fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}
