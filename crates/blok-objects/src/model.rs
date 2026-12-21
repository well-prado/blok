//! What the index keeps: buckets, objects, uploads, blobs with their placement, credentials.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A stretch of an object's bytes: one whole blob. A plain PUT has one, a multipart upload one per part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Segment {
    /// The blob's name, 64 hex digits.
    pub blob: String,
    pub size: u64,
}

/// An object under its key. An empty object has no segment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Object {
    pub bucket: String,
    pub key: String,
    pub size: u64,
    /// Without quotes: the MD5, or `<md5 of md5s>-<parts>` for a multipart upload.
    pub etag: String,
    /// `content-type`, `cache-control`, `x-amz-meta-*`, … as they are sent back.
    pub headers: BTreeMap<String, String>,
    pub modified_ms: i64,
    pub segments: Vec<Segment>,
}

/// A blob as it was written: how big, and on which replicas it belongs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobRecord {
    pub blob: String,
    pub size: u64,
    /// The names of the replicas that hold it, or should.
    pub placement: Vec<String>,
    /// Fewer copies than asked for were on disk when it was committed: a repair is due.
    pub needs_repair: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bucket {
    pub name: String,
    pub created_ms: i64,
}

/// A multipart upload that was started and neither completed nor aborted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    pub id: String,
    pub bucket: String,
    pub key: String,
    pub headers: BTreeMap<String, String>,
    pub started_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub number: u32,
    pub blob: Option<String>,
    pub size: u64,
    /// The part's MD5 in hex.
    pub etag: String,
    pub modified_ms: i64,
}

/// An access key. Its secret is not stored: `keys` derives it from the root key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credential {
    pub access_key: String,
    pub label: String,
    /// The buckets it reaches; `None` reaches all and may create and delete buckets.
    pub buckets: Option<Vec<String>>,
    pub read_only: bool,
    pub created_ms: i64,
}

impl Credential {
    /// Whether it may use `bucket`.
    pub fn reaches(&self, bucket: &str) -> bool {
        self.buckets
            .as_ref()
            .is_none_or(|all| all.iter().any(|b| b == bucket))
    }
}
