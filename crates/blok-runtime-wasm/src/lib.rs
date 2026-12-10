//! Sandboxed WASI 0.2 Component Model host (`wasmtime`) implementing `blok:runtime/blok-node@1.0.0`.
//!
//! Enforces SHA-256 artifact integrity, capability allowlists, deterministic fuel budgets,
//! wall-clock epoch interruption, linear memory caps, host call quotas, and S10 connection isolation.
#![forbid(unsafe_code)]

pub mod handler;
pub mod host;
pub mod limits;
pub mod plugin;

pub use handler::WasiNodeHandler;
pub use host::{WasmHost, WasmHostStats};
pub use limits::{WasmHostConfig, compute_sha256_digest, verify_capabilities, verify_digest};
pub use plugin::WasiRuntimePlugin;
