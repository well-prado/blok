//! Tonic gRPC runtime adapter for cross-language SDK sidecars (Go, Python, Rust, JS workers).
//!
//! Implements `Execute`, `ExecuteStream`, `Health`, `ListNodes`, and ADR 0014 `blob-v1` Claim-Check.
#![forbid(unsafe_code)]

pub mod blob;
pub mod client;
pub mod handler;
pub mod plugin;

pub use blob::{BLOB_V1_CAPABILITY, BlobConfig, BlobOffloader};
pub use client::{
    DiscoveredRuntime, GrpcClientConfig, GrpcRuntimeClient, RuntimeHealth, StreamFrame,
};
pub use handler::GrpcNodeHandler;
pub use plugin::GrpcSidecarPlugin;
