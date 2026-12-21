//! BLOK's object storage (CLOUD-18, BLOK Cloud ADR 0049): the S3 subset `@blok/storage`, the
//! catalog's `s3` connector and Plane use, over blobs named by their content.
//!
//! - [`blob`]: a blob is cut in 1 MiB blocks, each with its SHA-256; the blob's name is the
//!   SHA-256 of that list, so every block a reader gets is checked before it is sent.
//! - [`local`] and [`remote`]: a replica on a folder of this host, or on another host over HTTP.
//! - [`cluster`]: writes to several replicas and answers after a quorum has it on disk; reads from
//!   the next replica when one fails or returns a corrupt block; repairs, scrubs and collects.
//! - [`index`]: buckets, keys, uploads, placement and credentials, in `SQLite` or Postgres
//!   (`blok-store-sql` implements the port).
//! - [`s3`]: the HTTP API, with [`sigv4`] and [`chunked`] checking who sent what.
#![forbid(unsafe_code)]

pub mod index;
pub mod model;

#[cfg(feature = "server")]
pub mod backup;
#[cfg(feature = "server")]
pub mod blob;
#[cfg(feature = "server")]
pub mod body;
#[cfg(feature = "server")]
mod buffers;
#[cfg(feature = "server")]
pub mod checksum;
#[cfg(feature = "server")]
pub mod chunked;
#[cfg(feature = "server")]
pub mod cluster;
#[cfg(feature = "server")]
pub mod commit;
#[cfg(feature = "server")]
mod error;
#[cfg(feature = "server")]
pub mod keys;
#[cfg(feature = "server")]
pub mod local;
#[cfg(feature = "server")]
pub mod maintenance;
#[cfg(feature = "server")]
pub mod metrics;
#[cfg(feature = "server")]
pub mod remote;
#[cfg(feature = "server")]
pub mod replica;
#[cfg(feature = "server")]
pub mod replica_api;
#[cfg(feature = "server")]
pub mod s3;
#[cfg(feature = "server")]
pub mod serve;
#[cfg(feature = "server")]
pub mod sigv4;
#[cfg(feature = "server")]
mod xml;

#[cfg(feature = "server")]
pub use error::{S3Error, StoreError};

/// Milliseconds since the epoch.
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
