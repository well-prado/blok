//! ADR 0014 `blob-v1` Claim-Check offloading for oversized gRPC payloads.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use blok_domain::{BlokError, ErrorCategory};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Capability token advertised in `ListNodesResponse.capabilities` per `runtime.proto`.
pub const BLOB_V1_CAPABILITY: &str = "blob-v1";

#[derive(Debug, Clone)]
pub struct BlobConfig {
    /// Directory shared with the runtime sidecar (`BLOK_BLOB_DIR`).
    pub dir: PathBuf,
    /// Payloads strictly larger than this byte count are offloaded when the sidecar supports `blob-v1`.
    pub threshold_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BlobSentinel {
    #[serde(rename = "$blokBlob")]
    blob: BlobMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BlobMeta {
    id: String,
    bytes: usize,
    codec: String,
}

/// Writes oversized JSON input payloads to a shared directory and emits a tiny Claim-Check sentinel.
#[derive(Debug)]
pub struct BlobOffloader {
    config: BlobConfig,
    seq: AtomicU64,
}

/// RAII guard removing an offloaded temp blob file once its gRPC call completes.
#[derive(Debug)]
pub struct BlobGuard {
    path: PathBuf,
}

impl Drop for BlobGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl BlobOffloader {
    pub fn new(config: BlobConfig) -> Self {
        Self {
            config,
            seq: AtomicU64::new(1),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.config.dir
    }

    /// Offloads `raw_json` if it exceeds `threshold_bytes`, returning the wire bytes to transmit.
    pub fn maybe_offload(
        &self,
        run_id: &str,
        raw_json: Vec<u8>,
        node_id: &str,
    ) -> Result<Vec<u8>, BlokError> {
        let (wire, guard) = self.maybe_offload_guarded(run_id, raw_json, node_id)?;
        // Caller did not request auto-cleanup; keep file on disk for manual tests.
        std::mem::forget(guard);
        Ok(wire)
    }

    /// Offloads `raw_json` if it exceeds `threshold_bytes`, returning wire bytes + cleanup guard.
    pub fn maybe_offload_guarded(
        &self,
        run_id: &str,
        raw_json: Vec<u8>,
        node_id: &str,
    ) -> Result<(Vec<u8>, Option<BlobGuard>), BlokError> {
        if raw_json.len() <= self.config.threshold_bytes {
            return Ok((raw_json, None));
        }
        let safe_run = sanitize_segment(if run_id.is_empty() {
            "ephemeral"
        } else {
            run_id
        });
        let id_num = self.seq.fetch_add(1, Ordering::Relaxed);
        let rel_id = format!("{safe_run}/blob-{id_num}.json");
        let full_path = self.config.dir.join(&rel_id);

        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                BlokError::new(
                    "blob_offload_failed",
                    format!("Failed to create blob directory: {err}"),
                    node_id,
                    ErrorCategory::Internal,
                )
            })?;
        }
        fs::write(&full_path, &raw_json).map_err(|err| {
            BlokError::new(
                "blob_offload_failed",
                format!("Failed to write blob payload: {err}"),
                node_id,
                ErrorCategory::Internal,
            )
        })?;

        let sentinel = json!({
            "$blokBlob": {
                "id": rel_id,
                "bytes": raw_json.len(),
                "codec": "json"
            }
        });
        let wire = serde_json::to_vec(&sentinel).map_err(|err| {
            BlokError::unexpected(format!("Failed to serialize blob sentinel: {err}"), node_id)
        })?;
        Ok((wire, Some(BlobGuard { path: full_path })))
    }

    /// Resolves a `$blokBlob` sentinel back to raw JSON bytes (validating against path traversal).
    pub fn resolve_if_sentinel(dir: &Path, wire_bytes: &[u8]) -> Result<Vec<u8>, String> {
        let Ok(sentinel) = serde_json::from_slice::<BlobSentinel>(wire_bytes) else {
            return Ok(wire_bytes.to_vec());
        };
        if sentinel.blob.id.contains("..") || Path::new(&sentinel.blob.id).is_absolute() {
            return Err(format!("Unsafe blob id \"{}\"", sentinel.blob.id));
        }
        fs::read(dir.join(&sentinel.blob.id))
            .map_err(|err| format!("Failed to read blob \"{}\": {err}", sentinel.blob.id))
    }

    /// True if `wire_bytes` is a valid `$blokBlob` Claim-Check sentinel.
    pub fn is_sentinel(wire_bytes: &[u8]) -> bool {
        serde_json::from_slice::<Value>(wire_bytes)
            .ok()
            .and_then(|v| v.get("$blokBlob").cloned())
            .is_some()
    }
}

fn sanitize_segment(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}
