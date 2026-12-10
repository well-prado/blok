//! Layer 1 Marketplace: immutable versioned WASI/node packages verified by SRI SHA-256 + `blok.lock`.
//!
//! Zero install scripts are ever executed. Artifacts are verified cryptographically before any
//! byte is persisted under `.blok/packages/`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use blok_domain::{
    BlokError, CapabilityClassification, CapabilityDeterminism, CapabilityEffect,
    CapabilityIdempotency, CapabilityManifestV1, CapabilityMaturity, ConnectionRequirement,
    ErrorCategory, JsonSchema, NodeContract, RUNTIME_WASI, Sha256Digest, WasiComponentArtifact,
    WasiComponentManifestV1, WasiComponentWorld,
};

use crate::integrity::{compute_digest, verify_provenance, verify_sri};
use crate::lockfile::{BlokLockfile, LockedPackage, PackageKind, ProvenanceRecord, io_err};

/// Parsed package coordinate (`@scope/name` or `@scope/name@1.2.0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageRef {
    pub name: String,
    pub version: Option<String>,
}

impl PackageRef {
    pub fn parse(raw: &str) -> Result<Self, BlokError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(BlokError::invalid_input(
                "Package reference cannot be empty.",
                "registry",
            ));
        }
        // Scoped names start with `@scope/pkg` and may end with `@1.0.0`.
        let split_at = trimmed
            .strip_prefix('@')
            .and_then(|rest| rest.find('@').map(|idx| idx + 1))
            .or_else(|| {
                if trimmed.starts_with('@') {
                    None
                } else {
                    trimmed.find('@')
                }
            });
        let (name, version) = match split_at {
            Some(idx) => (&trimmed[..idx], Some(trimmed[idx + 1..].to_owned())),
            None => (trimmed, None),
        };
        if name.is_empty() || name.contains("..") {
            return Err(BlokError::invalid_input(
                format!("Invalid package reference \"{trimmed}\"."),
                "registry",
            ));
        }
        Ok(Self {
            name: name.to_owned(),
            version,
        })
    }
}

/// Downloadable package payload returned by a `PackageFetcher`.
#[derive(Debug, Clone)]
pub struct PackageArtifact {
    pub name: String,
    pub version: String,
    pub kind: PackageKind,
    pub runtime: String,
    pub source_url: String,
    pub integrity: Sha256Digest,
    pub provenance: Option<ProvenanceRecord>,
    pub contract: NodeContract,
    pub wasi_manifest: Option<WasiComponentManifestV1>,
    pub bytes: Vec<u8>,
}

/// DIP port fetching Layer 1 packages from a remote CDN, air-gapped local mirror, or built-in catalog.
pub trait PackageFetcher: Send + Sync {
    fn fetch(&self, pkg: &PackageRef) -> Result<PackageArtifact, BlokError>;
}

/// Summary returned after installing a Layer 1 package.
#[derive(Debug, Clone)]
pub struct InstallPackageReport {
    pub locked: LockedPackage,
    pub lockfile_path: PathBuf,
}

/// Installs one Layer 1 package into `project_dir`, enforcing SRI SHA-256 + provenance before writing.
pub fn install_package(
    project_dir: &Path,
    pkg_ref: &PackageRef,
    fetcher: &dyn PackageFetcher,
    require_provenance: bool,
) -> Result<InstallPackageReport, BlokError> {
    let artifact = fetcher.fetch(pkg_ref)?;
    persist_verified_artifact(project_dir, artifact, require_provenance)
}

/// Verifies SRI SHA-256 + provenance on an artifact and persists it under `.blok/packages/` + `blok.lock`.
pub fn persist_verified_artifact(
    project_dir: &Path,
    artifact: PackageArtifact,
    require_provenance: bool,
) -> Result<InstallPackageReport, BlokError> {
    verify_sri(&artifact.bytes, &artifact.integrity, &artifact.name)?;
    verify_provenance(
        artifact.provenance.as_ref(),
        require_provenance,
        &artifact.name,
    )?;

    let safe_dir = sanitize_package_dir(&artifact.name);
    let version = validate_path_segment(&artifact.version, "registry.layer1")?;
    let rel_dir = format!(".blok/packages/{safe_dir}/{version}");
    let abs_dir = project_dir.join(&rel_dir);
    std::fs::create_dir_all(&abs_dir).map_err(|e| io_err("mkdir package dir", &e))?;

    let artifact_rel = format!("{rel_dir}/component.wasm");
    let contract_rel = format!("{rel_dir}/contract.json");
    let manifest_rel = format!("{rel_dir}/wasi-manifest.json");

    std::fs::write(project_dir.join(&artifact_rel), &artifact.bytes)
        .map_err(|e| io_err("write component.wasm", &e))?;

    let contract_json = serde_json::to_string_pretty(&artifact.contract)
        .map_err(|e| BlokError::unexpected(e.to_string(), "registry.layer1"))?;
    std::fs::write(
        project_dir.join(&contract_rel),
        format!("{contract_json}\n"),
    )
    .map_err(|e| io_err("write contract.json", &e))?;

    if let Some(wasi) = &artifact.wasi_manifest {
        let wasi_json = serde_json::to_string_pretty(wasi)
            .map_err(|e| BlokError::unexpected(e.to_string(), "registry.layer1"))?;
        std::fs::write(project_dir.join(&manifest_rel), format!("{wasi_json}\n"))
            .map_err(|e| io_err("write wasi-manifest.json", &e))?;
    }

    let capabilities = artifact
        .wasi_manifest
        .as_ref()
        .map(|m| m.capability_manifest.capabilities.clone())
        .unwrap_or_default();

    let locked = LockedPackage {
        name: artifact.name.clone(),
        version: artifact.version,
        kind: artifact.kind,
        runtime: artifact.runtime,
        source_url: artifact.source_url,
        integrity: artifact.integrity,
        artifact_path: artifact_rel,
        contract_path: contract_rel,
        capabilities,
        provenance: artifact.provenance,
    };

    let lockfile_path = project_dir.join("blok.lock");
    let mut lockfile = BlokLockfile::load_or_default(&lockfile_path)?;
    lockfile.packages.insert(artifact.name, locked.clone());
    lockfile.save(&lockfile_path)?;

    Ok(InstallPackageReport {
        locked,
        lockfile_path,
    })
}

/// Verifies every installed artifact listed in `blok.lock` matches its pinned SHA-256 digest on disk.
pub fn verify_lockfile_integrity(project_dir: &Path) -> Result<Vec<String>, BlokError> {
    let lockfile = BlokLockfile::load_or_default(&project_dir.join("blok.lock"))?;
    let mut problems = Vec::new();
    for (name, pkg) in &lockfile.packages {
        let full = project_dir.join(&pkg.artifact_path);
        match std::fs::read(&full) {
            Err(_) => problems.push(format!(
                "Locked package \"{name}\" artifact is missing at {}.",
                pkg.artifact_path
            )),
            Ok(bytes) => {
                if let Err(err) = verify_sri(&bytes, &pkg.integrity, name) {
                    problems.push(err.message);
                }
            }
        }
    }
    Ok(problems)
}

/// Local-directory registry mirror (for offline / air-gapped enterprise registries and tests).
#[derive(Debug, Clone)]
pub struct LocalDirFetcher {
    root: PathBuf,
}

impl LocalDirFetcher {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

impl PackageFetcher for LocalDirFetcher {
    fn fetch(&self, pkg: &PackageRef) -> Result<PackageArtifact, BlokError> {
        let version =
            validate_path_segment(pkg.version.as_deref().unwrap_or("latest"), "registry.local")?;
        let dir = self
            .root
            .join(sanitize_package_dir(&pkg.name))
            .join(version);
        let meta_raw = std::fs::read_to_string(dir.join("package.json")).map_err(|_| {
            BlokError::new(
                "registry_package_not_found",
                format!(
                    "Package \"{}@{version}\" not found in local registry {}.",
                    pkg.name,
                    self.root.display()
                ),
                "registry.local",
                ErrorCategory::NotFound,
            )
        })?;
        let meta: crate::http_client::RemotePackageManifest = serde_json::from_str(&meta_raw)
            .map_err(|e| {
                BlokError::invalid_input(
                    format!("Invalid local package.json: {e}"),
                    "registry.local",
                )
            })?;
        let bytes = std::fs::read(dir.join("component.wasm"))
            .map_err(|e| io_err("read local component.wasm", &e))?;
        Ok(PackageArtifact {
            name: meta.name,
            version: meta.version,
            kind: meta.kind,
            runtime: meta.runtime,
            source_url: format!("file://{}", dir.display()),
            integrity: meta.integrity,
            provenance: meta.provenance,
            contract: meta.contract,
            wasi_manifest: meta.wasi_manifest,
            bytes,
        })
    }
}

/// Built-in official WASI 0.2 connector catalog (`@blok/stripe`, `@blok/resend`) for zero-network demos.
#[derive(Debug, Default, Clone, Copy)]
pub struct BuiltinCatalogFetcher;

const STRIPE_WASI_WAT: &str = r#"
(component
  (core module $guest
    (memory (export "memory") 1)
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 1024))
    (data (i32.const 64) "{\"chargeId\":\"ch_wasi_001\",\"status\":\"succeeded\"}")
    (func (export "execute") (param i32 i32) (result i32)
      (i32.store (i32.const 256) (i32.const 0))
      (i32.store (i32.const 260) (i32.const 64))
      (i32.store (i32.const 264) (i32.const 47))
      (i32.const 256)
    )
  )
  (core instance $guest_inst (instantiate $guest))
  (alias core export $guest_inst "memory" (core memory $memory))
  (alias core export $guest_inst "cabi_realloc" (core func $realloc))
  (func (export "execute") (param "input-json" string) (result (result string (error string)))
    (canon lift
      (core func $guest_inst "execute")
      (memory $memory)
      (realloc $realloc)
      string-encoding=utf8
    )
  )
)
"#;

const RESEND_WASI_WAT: &str = r#"
(component
  (core module $guest
    (memory (export "memory") 1)
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 1024))
    (data (i32.const 64) "{\"messageId\":\"msg_wasi_001\",\"sent\":true}")
    (func (export "execute") (param i32 i32) (result i32)
      (i32.store (i32.const 256) (i32.const 0))
      (i32.store (i32.const 260) (i32.const 64))
      (i32.store (i32.const 264) (i32.const 40))
      (i32.const 256)
    )
  )
  (core instance $guest_inst (instantiate $guest))
  (alias core export $guest_inst "memory" (core memory $memory))
  (alias core export $guest_inst "cabi_realloc" (core func $realloc))
  (func (export "execute") (param "input-json" string) (result (result string (error string)))
    (canon lift
      (core func $guest_inst "execute")
      (memory $memory)
      (realloc $realloc)
      string-encoding=utf8
    )
  )
)
"#;

impl PackageFetcher for BuiltinCatalogFetcher {
    fn fetch(&self, pkg: &PackageRef) -> Result<PackageArtifact, BlokError> {
        match pkg.name.as_str() {
            "@blok/stripe" => Ok(build_stripe_artifact(
                pkg.version.as_deref().unwrap_or("1.0.0"),
            )),
            "@blok/resend" => Ok(build_resend_artifact(
                pkg.version.as_deref().unwrap_or("1.0.0"),
            )),
            other => Err(BlokError::new(
                "registry_package_not_found",
                format!(
                    "Package \"{other}\" is not in the built-in catalog. Available built-ins: @blok/stripe, @blok/resend (or pass --registry-dir)."
                ),
                "registry.catalog",
                ErrorCategory::NotFound,
            )),
        }
    }
}

fn build_stripe_artifact(version: &str) -> PackageArtifact {
    let bytes = STRIPE_WASI_WAT.as_bytes().to_vec();
    let digest = compute_digest(&bytes);
    let mut inp = BTreeMap::new();
    inp.insert("amount".to_owned(), JsonSchema::kind("integer"));
    inp.insert("currency".to_owned(), JsonSchema::kind("string"));
    let mut out = BTreeMap::new();
    out.insert("chargeId".to_owned(), JsonSchema::kind("string"));
    out.insert("status".to_owned(), JsonSchema::kind("string"));
    let mut contract = NodeContract::new(
        "stripe/charge@1",
        JsonSchema::object(inp, vec!["amount".to_owned()]),
        JsonSchema::object(out, vec!["chargeId".to_owned(), "status".to_owned()]).closed(),
    );
    contract
        .description
        .push_str("Sandboxed WASI 0.2 Stripe charge connector.");
    contract.errors = vec!["card_declined".to_owned()];
    contract.effects = vec!["network".to_owned(), "payment".to_owned()];
    contract.connections.insert(
        "stripe".to_owned(),
        ConnectionRequirement {
            provider: "stripe".to_owned(),
            optional: true,
        },
    );
    let wasi = build_wasi_manifest("@blok/stripe", version, &digest, bytes.len(), vec![]);
    PackageArtifact {
        name: "@blok/stripe".to_owned(),
        version: version.to_owned(),
        kind: PackageKind::WasiComponent,
        runtime: RUNTIME_WASI.to_owned(),
        source_url: format!(
            "https://registry.blok.dev/packages/@blok/stripe/{version}/component.wasm"
        ),
        integrity: digest.clone(),
        provenance: Some(ProvenanceRecord {
            issuer: "https://token.actions.githubusercontent.com".to_owned(),
            subject: "https://github.com/deskree-inc/blok-registry/.github/workflows/release.yml"
                .to_owned(),
            bundle_digest: digest.as_str().to_owned(),
        }),
        contract,
        wasi_manifest: Some(wasi),
        bytes,
    }
}

fn build_resend_artifact(version: &str) -> PackageArtifact {
    let bytes = RESEND_WASI_WAT.as_bytes().to_vec();
    let digest = compute_digest(&bytes);
    let mut inp = BTreeMap::new();
    inp.insert("to".to_owned(), JsonSchema::kind("string"));
    inp.insert("subject".to_owned(), JsonSchema::kind("string"));
    let mut out = BTreeMap::new();
    out.insert("messageId".to_owned(), JsonSchema::kind("string"));
    out.insert("sent".to_owned(), JsonSchema::kind("boolean"));
    let mut contract = NodeContract::new(
        "resend/send-email@1",
        JsonSchema::object(inp, vec!["to".to_owned(), "subject".to_owned()]),
        JsonSchema::object(out, vec!["messageId".to_owned(), "sent".to_owned()]).closed(),
    );
    contract
        .description
        .push_str("Sandboxed WASI 0.2 Resend transactional email connector.");
    contract.effects = vec!["network".to_owned(), "email".to_owned()];
    let wasi = build_wasi_manifest("@blok/resend", version, &digest, bytes.len(), vec![]);
    PackageArtifact {
        name: "@blok/resend".to_owned(),
        version: version.to_owned(),
        kind: PackageKind::WasiComponent,
        runtime: RUNTIME_WASI.to_owned(),
        source_url: format!(
            "https://registry.blok.dev/packages/@blok/resend/{version}/component.wasm"
        ),
        integrity: digest.clone(),
        provenance: Some(ProvenanceRecord {
            issuer: "https://token.actions.githubusercontent.com".to_owned(),
            subject: "https://github.com/deskree-inc/blok-registry/.github/workflows/release.yml"
                .to_owned(),
            bundle_digest: digest.as_str().to_owned(),
        }),
        contract,
        wasi_manifest: Some(wasi),
        bytes,
    }
}

fn build_wasi_manifest(
    name: &str,
    version: &str,
    digest: &Sha256Digest,
    size_bytes: usize,
    capabilities: Vec<String>,
) -> WasiComponentManifestV1 {
    WasiComponentManifestV1 {
        version: "1".to_owned(),
        artifact: WasiComponentArtifact {
            uri: format!("registry://{name}@{version}"),
            digest: digest.clone(),
            media_type: "application/wasm-component".to_owned(),
            size_bytes: Some(u64::try_from(size_bytes).unwrap_or(0)),
        },
        world: WasiComponentWorld {
            package: "blok:runtime".to_owned(),
            world: "blok-node".to_owned(),
            version: "1.0.0".to_owned(),
        },
        wasi_version: "0.2".to_owned(),
        export_name: "execute".to_owned(),
        capability_manifest: CapabilityManifestV1 {
            version: "1".to_owned(),
            classification: CapabilityClassification::AgentCompatible,
            effects: vec![CapabilityEffect::Network],
            capabilities,
            secrets: vec![],
            determinism: CapabilityDeterminism::External,
            idempotency: CapabilityIdempotency::Idempotent,
            maturity: CapabilityMaturity::Stable,
            resources: None,
            runtimes: vec![RUNTIME_WASI.to_owned()],
            triggers: vec![],
        },
        limits: None,
    }
}

/// Validates a single safe path segment (no `.`, `..`, slashes, or control chars).
pub fn validate_path_segment<'a>(raw: &'a str, context: &str) -> Result<&'a str, BlokError> {
    if raw.is_empty()
        || raw == "."
        || raw == ".."
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(BlokError::invalid_input(
            format!("Unsafe path segment \"{raw}\"."),
            context,
        ));
    }
    Ok(raw)
}

/// Validates a relative file path against path traversal (`..`, root, or prefix components).
pub fn safe_rel_path(raw: &str, context: &str) -> Result<PathBuf, BlokError> {
    let mut clean = PathBuf::new();
    for comp in Path::new(raw).components() {
        match comp {
            std::path::Component::Normal(part) => clean.push(part),
            _ => {
                return Err(BlokError::invalid_input(
                    format!("Unsafe relative path \"{raw}\"."),
                    context,
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(BlokError::invalid_input(
            "Relative path cannot be empty.",
            context,
        ));
    }
    Ok(clean)
}

pub(crate) fn sanitize_package_dir(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "pkg".to_owned()
    } else {
        cleaned
    }
}
