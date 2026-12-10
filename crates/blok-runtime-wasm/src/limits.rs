//! Fail-closed capability gating, SHA-256 artifact integrity, and execution bounds for WASI nodes.

use std::collections::BTreeSet;

use blok_domain::{
    BlokError, ErrorCategory, Sha256Digest, WasiComponentLimits, WasiComponentManifestV1,
};
use sha2::{Digest, Sha256};

/// Default safe execution limits when a manifest omits explicit bounds.
#[derive(Debug, Clone)]
pub struct WasmHostConfig {
    /// Capabilities approved by deployment policy for this host/tenant.
    pub approved_capabilities: BTreeSet<String>,
    /// Maximum compiled components kept in the in-memory cache.
    pub max_cached_components: usize,
    /// Default deterministic compute budget (Wasmtime fuel).
    pub default_fuel: u64,
    /// Default wall-clock execution timeout in milliseconds.
    pub default_max_duration_ms: u64,
    /// Default linear memory cap per invocation in bytes (default: 32 MiB).
    pub default_max_memory_bytes: usize,
    /// Default maximum JSON input size in bytes (default: 1 MiB).
    pub default_max_input_bytes: usize,
    /// Default maximum JSON output size in bytes (default: 1 MiB).
    pub default_max_output_bytes: usize,
    /// Default maximum log bytes emitted per invocation (default: 64 KiB).
    pub default_max_log_bytes: usize,
    /// Default maximum host interface calls per invocation.
    pub default_max_host_calls: u32,
}

impl Default for WasmHostConfig {
    fn default() -> Self {
        Self {
            approved_capabilities: BTreeSet::new(),
            max_cached_components: 64,
            default_fuel: 10_000_000,
            default_max_duration_ms: 5_000,
            default_max_memory_bytes: 32 * 1024 * 1024,
            default_max_input_bytes: 1024 * 1024,
            default_max_output_bytes: 1024 * 1024,
            default_max_log_bytes: 64 * 1024,
            default_max_host_calls: 256,
        }
    }
}

/// Effective resolved limits for one invocation (strict minimum of manifest and host defaults).
#[derive(Debug, Clone, Copy)]
pub struct EffectiveLimits {
    pub fuel: u64,
    pub max_duration_ms: u64,
    pub max_memory_bytes: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub max_log_bytes: usize,
    pub max_host_calls: u32,
}

impl WasmHostConfig {
    /// Computes effective bounds by applying the stricter of manifest bounds and host defaults.
    pub fn resolve_limits(&self, manifest: Option<&WasiComponentLimits>) -> EffectiveLimits {
        let m = manifest.cloned().unwrap_or_default();
        EffectiveLimits {
            fuel: m
                .fuel
                .map_or(self.default_fuel, |f| f.min(self.default_fuel)),
            max_duration_ms: m.max_duration_ms.map_or(self.default_max_duration_ms, |d| {
                d.min(self.default_max_duration_ms)
            }),
            max_memory_bytes: cap_usize(m.max_memory_bytes, self.default_max_memory_bytes),
            max_input_bytes: cap_usize(m.max_input_bytes, self.default_max_input_bytes),
            max_output_bytes: cap_usize(m.max_output_bytes, self.default_max_output_bytes),
            max_log_bytes: cap_usize(m.max_log_bytes, self.default_max_log_bytes),
            max_host_calls: m.max_host_calls.map_or(self.default_max_host_calls, |c| {
                c.min(self.default_max_host_calls)
            }),
        }
    }
}

fn cap_usize(requested: Option<u64>, ceiling: usize) -> usize {
    requested
        .and_then(|v| usize::try_from(v).ok())
        .map_or(ceiling, |v| v.min(ceiling))
}

/// Computes canonical lowercase `sha256:<64-hex>` over raw component bytes.
pub fn compute_sha256_digest(bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for byte in hash {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Fail-closed integrity check: verifies raw bytes match `manifest.artifact.digest` BEFORE compilation.
pub fn verify_digest(
    bytes: &[u8],
    expected: &Sha256Digest,
    node_id: &str,
) -> Result<(), BlokError> {
    let actual = compute_sha256_digest(bytes);
    if actual != expected.as_str() {
        return Err(BlokError::new(
            "wasi_digest_mismatch",
            format!(
                "WASI component bytes digest \"{actual}\" does not match manifest digest \"{}\".",
                expected.as_str()
            ),
            node_id,
            ErrorCategory::Permission,
        ));
    }
    Ok(())
}

/// Fail-closed capability policy gate: every capability declared by the component must be approved.
pub fn verify_capabilities(
    manifest: &WasiComponentManifestV1,
    approved: &BTreeSet<String>,
    node_id: &str,
) -> Result<(), BlokError> {
    let denied: Vec<&str> = manifest
        .capability_manifest
        .capabilities
        .iter()
        .map(String::as_str)
        .filter(|cap| !approved.contains(*cap))
        .collect();

    if !denied.is_empty() {
        return Err(BlokError::new(
            "wasi_capability_denied",
            format!(
                "WASI component \"{node_id}\" requests unapproved capabilities: {}.",
                denied.join(", ")
            ),
            node_id,
            ErrorCategory::Permission,
        )
        .with_remediation("Grant the required capabilities in WasmHostConfig::approved_capabilities or remove them from the component manifest."));
    }
    Ok(())
}
