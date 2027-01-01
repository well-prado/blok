//! Two-layer Blok Marketplace engine (Clean Architecture Ring 3, zero install scripts).
//!
//! - **Layer 1 (`layer1` + `http_client`)**: immutable versioned packages (WASI 0.2 `.wasm`
//!   components / nodes) fetched over HTTPS/HTTP CDN or local mirror, verified by SRI SHA-256 +
//!   optional Sigstore provenance, pinned in `blok.lock`, and publishable via `HttpRegistryClient`.
//! - **Layer 2 (`layer2` + `blocks`)**: 14 official ejectable modular blocks
//!   (`@blok/auth`, `@blok/billing`, `@blok/notifications`, `@blok/storage`, `@blok/queue`,
//!   `@blok/mail`, `@blok/webhooks`, `@blok/teams`) tracked in `blocks/<slug>.block.json` with
//!   lossless 3-way merge upgrades and safe removal.
#![forbid(unsafe_code)]

mod block_agent;
pub mod block_features;
mod block_handlers;
mod block_sql;
pub mod blocks;
pub mod http_client;
pub mod integrity;
pub mod layer1;
pub mod layer2;
pub mod lockfile;
pub mod merge;
pub mod released;

pub use block_features::{
    BlockFeature, block_features, feature_access, feature_verify_allow, installed_features,
    with_features,
};
pub use blocks::{builtin_block_catalog, find_builtin_block};
pub use http_client::{
    HttpRegistryClient, HttpRegistryConfig, PublishPackageRequest, PublishReport,
    RemotePackageManifest, decode_hex, encode_hex, load_publishable_dir,
};
pub use integrity::{compute_digest, verify_provenance, verify_sri};
pub use layer1::{
    BuiltinCatalogFetcher, InstallPackageReport, LocalDirFetcher, PackageArtifact, PackageFetcher,
    PackageRef, install_package, persist_verified_artifact, safe_rel_path, validate_path_segment,
    verify_lockfile_integrity,
};
pub use layer2::{
    AddBlockReport, BlockFile, BlockTemplate, RemoveBlockReport, UPGRADE_PROPOSAL_DIR,
    UpgradeBlockReport, add_block, block_is_current, remove_block, upgrade_block,
};
pub use lockfile::{
    BlockInstallManifest, BlokLockfile, LockedConnector, LockedPackage, LockedProof, PackageKind,
    ProvenanceRecord,
};
pub use merge::{MergeOutcome, has_conflict_markers, merge_three_way};
pub use released::released_block_errors;
