//! Deterministic lockfile (`blok.lock`) and modular block manifest (`blocks/<slug>.block.json`) models.

use std::collections::BTreeMap;
use std::path::Path;

use blok_domain::{BlokError, ErrorCategory, Sha256Digest};
use serde::{Deserialize, Serialize};

/// Distinguishes sandboxed WASI 0.2 connectors from language-specific native packages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PackageKind {
    WasiComponent,
    NativePackage,
}

/// Sigstore / SLSA build provenance metadata recorded in `blok.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvenanceRecord {
    pub issuer: String,
    pub subject: String,
    pub bundle_digest: String,
}

/// Pinned Layer 1 package entry inside `blok.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockedPackage {
    pub name: String,
    pub version: String,
    pub kind: PackageKind,
    pub runtime: String,
    pub source_url: String,
    pub integrity: Sha256Digest,
    pub artifact_path: String,
    pub contract_path: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ProvenanceRecord>,
}

/// A catalog connector ejected into the app (`blokctl add connector`): where it came from and
/// the digest of the files as ejected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockedConnector {
    pub version: String,
    pub source: String,
    pub integrity: Sha256Digest,
    /// What the catalog says of its connections, for the Studio: each handle's `provider` and
    /// `fields`, and `test`, the read that proves one works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<serde_json::Value>,
}

/// The receipt `blokctl prove` writes for a proved node (ADR 0043): which prover accepted which
/// theorems, on which spec and which node files, resting on which axioms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockedProof {
    pub prover: String,
    /// The prover's own version line (`Lean (version 4.37.1, ...)`).
    pub version: String,
    /// Digest of the spec file.
    pub spec: Sha256Digest,
    /// Digest of the node's files outside `proofs/` (contract, handler, test).
    pub node: Sha256Digest,
    /// Each theorem and the axioms it rests on.
    pub theorems: BTreeMap<String, Vec<String>>,
}

/// Project-wide deterministic lockfile stored at `blok.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlokLockfile {
    pub version: String,
    #[serde(default)]
    pub packages: BTreeMap<String, LockedPackage>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connectors: BTreeMap<String, LockedConnector>,
    /// Catalog recipes (`blokctl add recipe`), pinned the same way.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub recipes: BTreeMap<String, LockedConnector>,
    /// Catalog nodes added one by one (`blokctl node add`), by node id, pinned the same way.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub nodes: BTreeMap<String, LockedConnector>,
    /// The blueprint the app was created from (`blokctl new <app> --blueprint`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub blueprints: BTreeMap<String, LockedConnector>,
    /// Proved nodes (`blokctl prove`, ADR 0043), by node id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub proofs: BTreeMap<String, LockedProof>,
}

impl Default for BlokLockfile {
    fn default() -> Self {
        Self {
            version: "1".to_owned(),
            packages: BTreeMap::new(),
            connectors: BTreeMap::new(),
            recipes: BTreeMap::new(),
            nodes: BTreeMap::new(),
            blueprints: BTreeMap::new(),
            proofs: BTreeMap::new(),
        }
    }
}

impl BlokLockfile {
    pub fn load_or_default(path: &Path) -> Result<Self, BlokError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path).map_err(|e| io_err("read blok.lock", &e))?;
        serde_json::from_str(&raw).map_err(|e| {
            BlokError::new(
                "invalid_lockfile",
                format!("Failed to parse {}: {e}", path.display()),
                "registry.lockfile",
                ErrorCategory::Configuration,
            )
        })
    }

    pub fn save(&self, path: &Path) -> Result<(), BlokError> {
        let content = serde_json::to_string_pretty(self)
            .map_err(|e| BlokError::unexpected(e.to_string(), "registry.lockfile"))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io_err("mkdir lockfile", &e))?;
        }
        std::fs::write(path, format!("{content}\n")).map_err(|e| io_err("write blok.lock", &e))
    }
}

/// Tracking manifest for an ejected Layer 2 modular block (`blocks/<slug>.block.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockInstallManifest {
    pub name: String,
    pub slug: String,
    pub version: String,
    pub adapter: String,
    #[serde(default)]
    pub files: BTreeMap<String, Sha256Digest>,
}

impl BlockInstallManifest {
    pub fn load(path: &Path) -> Result<Self, BlokError> {
        let raw = std::fs::read_to_string(path).map_err(|e| io_err("read block manifest", &e))?;
        serde_json::from_str(&raw).map_err(|e| {
            BlokError::new(
                "invalid_block_manifest",
                format!("Failed to parse {}: {e}", path.display()),
                "registry.block",
                ErrorCategory::Configuration,
            )
        })
    }

    pub fn save(&self, path: &Path) -> Result<(), BlokError> {
        let content = serde_json::to_string_pretty(self)
            .map_err(|e| BlokError::unexpected(e.to_string(), "registry.block"))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io_err("mkdir blocks/", &e))?;
        }
        std::fs::write(path, format!("{content}\n")).map_err(|e| io_err("write block manifest", &e))
    }
}

pub(crate) fn io_err(op: &str, err: &std::io::Error) -> BlokError {
    BlokError::new(
        "registry_io_error",
        format!("Registry I/O error during {op}: {err}"),
        "registry.io",
        ErrorCategory::Internal,
    )
}
