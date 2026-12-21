//! The `HostConfig` ledger: two copies, each written to a temporary file, `fsync`ed and renamed over
//! the old one. Loading takes the newest copy whose checksum holds, so a torn or lost write of one
//! copy costs nothing. A generation lower than the ledger's is refused and the old one keeps serving.
//! The config carries no secrets by construction (env and cert keys are fetched separately).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use blok_cloud_core::types::HostConfig;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::fsutil::write_atomic;
use crate::{AgentError, Result};

const COPIES: [&str; 2] = ["host-config.a.json", "host-config.b.json"];

#[derive(Debug, Serialize, Deserialize)]
struct Envelope {
    generation: u64,
    sha256: String,
    /// The config as JSON text; `sha256` is over these bytes.
    config: String,
}

/// What [`Ledger::store`] did with an offered config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stored {
    /// A newer generation, now durable.
    Newer,
    /// The generation the ledger already holds, with the same content: nothing written.
    Same,
}

/// The two-copy ledger in one folder.
#[derive(Debug)]
pub struct Ledger {
    paths: [PathBuf; 2],
    current: Mutex<Option<HostConfig>>,
}

impl Ledger {
    /// Opens (or creates) the ledger in `dir` and loads the newest valid copy.
    pub fn open(dir: &Path) -> Result<Self> {
        crate::fsutil::private_dir(dir)?;
        let paths = COPIES.map(|name| dir.join(name));
        let current = paths
            .iter()
            .filter_map(|p| load_copy(p))
            .max_by_key(|c| c.generation);
        Ok(Self {
            paths,
            current: Mutex::new(current),
        })
    }

    /// The config the ledger holds.
    pub fn current(&self) -> Option<HostConfig> {
        self.lock().clone()
    }

    /// The generation the ledger holds (0 when empty).
    pub fn generation(&self) -> u64 {
        self.lock().as_ref().map_or(0, |c| c.generation)
    }

    /// Makes `config` durable when its generation is newer than the ledger's. A lower generation,
    /// or the same one with other content, is refused and the ledger keeps the one it has.
    pub fn store(&self, config: &HostConfig) -> Result<Stored> {
        let mut current = self.lock();
        if let Some(held) = current.as_ref() {
            blok_cloud_core::generation::accept(held.generation, config.generation).map_err(
                |e| AgentError::Stale {
                    offered: e.incoming,
                    current: e.ledger,
                },
            )?;
            if config.generation == held.generation {
                if config == held {
                    return Ok(Stored::Same);
                }
                return Err(AgentError::Invalid(format!(
                    "generation {} is already applied with other content; refused",
                    config.generation
                )));
            }
        }
        let text = serde_json::to_string(config)?;
        let envelope = Envelope {
            generation: config.generation,
            sha256: hex_sha256(text.as_bytes()),
            config: text,
        };
        let bytes = serde_json::to_vec(&envelope)?;
        for path in &self.paths {
            write_atomic(path, &bytes, 0o600)?;
        }
        *current = Some(config.clone());
        Ok(Stored::Newer)
    }

    /// The paths of the two copies (tests break one on purpose).
    pub fn copy_paths(&self) -> &[PathBuf; 2] {
        &self.paths
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<HostConfig>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn load_copy(path: &Path) -> Option<HostConfig> {
    let bytes = std::fs::read(path).ok()?;
    let envelope: Envelope = serde_json::from_slice(&bytes).ok()?;
    if hex_sha256(envelope.config.as_bytes()) != envelope.sha256 {
        return None;
    }
    let config: HostConfig = serde_json::from_str(&envelope.config).ok()?;
    (config.generation == envelope.generation).then_some(config)
}

pub(crate) fn hex_sha256(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}
