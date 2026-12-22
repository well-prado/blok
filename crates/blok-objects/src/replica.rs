//! A replica: one place that keeps whole blobs.

use async_trait::async_trait;
use bytes::Bytes;
use serde::{Deserialize, Serialize};

use crate::StoreError;
use crate::blob::{Block, Manifest};

/// What a replica says of a blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Health {
    Ok,
    Missing,
    Corrupt,
}

/// A blob found on a replica's disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub blob: String,
    pub written_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Space {
    pub free: u64,
    pub total: u64,
}

/// One place that keeps blobs. Every read is checked against the blob's name, here or by the caller.
#[async_trait]
pub trait Replica: Send + Sync + std::fmt::Debug {
    /// A blob being written. Dropping it before [`Sink::finish`] leaves nothing readable.
    async fn begin(&self) -> Result<Box<dyn Sink>, StoreError>;
    /// The checked manifest and the checked block `index`.
    async fn open(&self, blob: &str, index: usize) -> Result<(Manifest, Bytes), StoreError>;
    /// Block `index`, checked against `manifest`.
    async fn block(
        &self,
        blob: &str,
        manifest: &Manifest,
        index: usize,
    ) -> Result<Bytes, StoreError>;
    /// Whether it has the blob; `deep` reads and checks every block.
    async fn check(&self, blob: &str, deep: bool) -> Result<Health, StoreError>;
    /// Deletes the blob if it was last written before `before_ms`; says whether it did.
    async fn remove(&self, blob: &str, before_ms: i64) -> Result<bool, StoreError>;
    /// Blobs on disk after `after`, by name.
    async fn list(&self, after: &str, limit: usize) -> Result<Vec<Found>, StoreError>;
    async fn space(&self) -> Result<Space, StoreError>;
    /// On this host: read from it first.
    fn is_local(&self) -> bool;
}

/// A blob being written to one replica.
#[async_trait]
pub trait Sink: Send {
    async fn write(&mut self, block: Block) -> Result<(), StoreError>;
    /// Makes the blob durable under its name.
    async fn finish(self: Box<Self>, manifest: &Manifest, blob: &str) -> Result<(), StoreError>;
}
