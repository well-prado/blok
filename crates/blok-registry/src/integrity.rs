//! Cryptographic SRI SHA-256 verification and provenance checks (fail-closed, zero install scripts).

use blok_domain::{BlokError, ErrorCategory, Sha256Digest};
use sha2::{Digest, Sha256};

use crate::lockfile::ProvenanceRecord;

/// Computes the canonical `sha256:<64-lowercase-hex>` digest of arbitrary artifact bytes.
pub fn compute_digest(bytes: &[u8]) -> Sha256Digest {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let raw: [u8; 32] = hasher.finalize().into();
    Sha256Digest::from_bytes(raw)
}

/// Verifies downloaded artifact bytes against an expected SRI SHA-256 digest before writing to disk.
pub fn verify_sri(
    bytes: &[u8],
    expected: &Sha256Digest,
    package_name: &str,
) -> Result<(), BlokError> {
    let actual = compute_digest(bytes);
    if actual != *expected {
        return Err(BlokError::new(
            "registry_integrity_mismatch",
            format!(
                "SRI SHA-256 mismatch for \"{package_name}\": expected {expected}, computed {actual}. Refusing to install."
            ),
            "registry.integrity",
            ErrorCategory::Permission,
        ));
    }
    Ok(())
}

/// Enforces optional Sigstore/SLSA provenance attestation metadata on registry artifacts.
pub fn verify_provenance(
    provenance: Option<&ProvenanceRecord>,
    require_provenance: bool,
    package_name: &str,
) -> Result<(), BlokError> {
    let Some(prov) = provenance else {
        if require_provenance {
            return Err(BlokError::new(
                "registry_missing_provenance",
                format!(
                    "Package \"{package_name}\" has no Sigstore/SLSA provenance attestation and --require-provenance is enabled."
                ),
                "registry.integrity",
                ErrorCategory::Permission,
            ));
        }
        return Ok(());
    };
    if prov.issuer.trim().is_empty()
        || prov.subject.trim().is_empty()
        || prov.bundle_digest.trim().is_empty()
    {
        return Err(BlokError::new(
            "registry_invalid_provenance",
            format!("Package \"{package_name}\" carries incomplete provenance metadata."),
            "registry.integrity",
            ErrorCategory::Permission,
        ));
    }
    Ok(())
}
