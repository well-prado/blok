//! What the agent keeps of each sandbox, so a restart goes on where it was: one folder per sandbox,
//! `0700`, with `record.json` in it. The last wish of the control plane is saved before it is acted
//! on.

use std::path::{Path, PathBuf};

use blok_cloud_core::sandbox::{SandboxReport, SandboxSpec};
use serde::{Deserialize, Serialize};

use crate::fsutil::{private_dir, write_secret};
use crate::{Result, note, valid_id};

/// What was last done with a sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// Not started yet, or the agent stopped while it started it.
    New,
    Running,
    Frozen,
    Ended,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub spec: SandboxSpec,
    pub phase: Phase,
    /// The epoch `phase` answers.
    pub epoch: u64,
    /// Which `/30` it has, for good: a restored process still has its address.
    pub slot: u16,
    /// Milliseconds it ran before its last freeze.
    pub ran_ms: u64,
    /// Unix milliseconds it runs since.
    pub since_ms: u64,
    /// Its end, once it has one.
    pub end: Option<SandboxReport>,
}

/// The folder of all sandboxes.
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn new(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        private_dir(&root)?;
        Ok(Self { root })
    }

    pub fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn save(&self, record: &Record) -> Result<()> {
        let dir = self.dir(&record.spec.id);
        private_dir(&dir)?;
        write_secret(&dir.join("record.json"), &serde_json::to_vec(record)?)
    }

    /// Forgets the sandbox, its frozen image and output included.
    pub fn remove(&self, id: &str) -> Result<()> {
        match std::fs::remove_dir_all(self.dir(id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Every sandbox of before. A record that does not read is noted and left out: its container has
    /// no owner then, and goes.
    pub fn load(&self) -> Result<Vec<Record>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.root)? {
            let path = entry?.path().join("record.json");
            let Ok(text) = std::fs::read(&path) else {
                continue;
            };
            match serde_json::from_slice::<Record>(&text) {
                Ok(record) if valid_id(&record.spec.id) => out.push(record),
                Ok(_) => note(&format!("{}: not a sandbox id", path.display())),
                Err(e) => note(&format!("{}: {e}", path.display())),
            }
        }
        Ok(out)
    }
}
