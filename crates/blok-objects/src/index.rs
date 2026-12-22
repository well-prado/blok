//! The index port: what the store asks of a database. `blok-store-sql` implements it on `SQLite`
//! and Postgres.

use async_trait::async_trait;
use blok_domain::BlokError;

use crate::model::{BlobRecord, Bucket, Credential, Object, Part, Upload};

/// One change of the index. Changes are applied in batches, each batch in one transaction.
#[derive(Debug, Clone)]
pub enum Change {
    CreateBucket(Bucket),
    /// Refused with [`Outcome::BucketNotEmpty`] while it holds an object or an open upload.
    DeleteBucket(String),
    PutObject {
        object: Box<Object>,
        /// The blob written for it; `None` for an empty object, a copy or a restored one.
        blob: Option<BlobRecord>,
        /// `If-None-Match: *`: only when the key holds nothing.
        only_if_absent: bool,
    },
    DeleteObject {
        bucket: String,
        key: String,
    },
    StartUpload(Upload),
    PutPart {
        upload: String,
        part: Part,
        blob: Option<BlobRecord>,
    },
    /// Turns the listed parts (number, `ETag`) into the object, whose `segments` are ignored.
    CompleteUpload {
        upload: String,
        parts: Vec<(u32, String)>,
        object: Box<Object>,
        only_if_absent: bool,
    },
    AbortUpload(String),
}

/// How a [`Change`] ended. Anything but `Done` changed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    BucketExists,
    NoBucket,
    BucketNotEmpty,
    /// `only_if_absent`, and the key holds an object.
    KeyExists,
    NoUpload,
    /// A listed part was never uploaded, or its `ETag` differs.
    InvalidPart,
    /// The blob a copy points at was collected in the meantime.
    BlobGone,
}

/// Where a scan of keys starts.
#[derive(Debug, Clone)]
pub enum From {
    /// At this key or after it.
    At(String),
    /// After this key.
    After(String),
}

/// The database behind the store.
#[async_trait]
pub trait ObjectIndex: Send + Sync + std::fmt::Debug {
    /// Applies `changes` in order in one transaction and says how each ended.
    async fn apply(&self, changes: &[Change]) -> Result<Vec<Outcome>, BlokError>;
    /// How many batches may be applied at once (1 on `SQLite`, which writes one at a time).
    fn writers(&self) -> usize;

    async fn buckets(&self) -> Result<Vec<Bucket>, BlokError>;
    async fn bucket(&self, name: &str) -> Result<Option<Bucket>, BlokError>;
    /// The object with its segments.
    async fn object(&self, bucket: &str, key: &str) -> Result<Option<Object>, BlokError>;
    /// Keys in byte order from `from` up to `until` (left out), without segments.
    async fn scan(
        &self,
        bucket: &str,
        from: &From,
        until: Option<&str>,
        limit: u32,
    ) -> Result<Vec<Object>, BlokError>;

    async fn upload(&self, id: &str) -> Result<Option<Upload>, BlokError>;
    /// The parts of an open upload after `after`, by number.
    async fn parts(&self, upload: &str, after: u32, limit: u32) -> Result<Vec<Part>, BlokError>;
    /// Uploads started before `before_ms`.
    async fn stale_uploads(&self, before_ms: i64, limit: u32) -> Result<Vec<String>, BlokError>;

    /// Records a blob before the object that needs it, as a restore does.
    async fn add_blob(&self, record: &BlobRecord) -> Result<(), BlokError>;
    async fn blob(&self, blob: &str) -> Result<Option<BlobRecord>, BlokError>;
    /// Every blob after `after`, by name.
    async fn blobs(&self, after: &str, limit: u32) -> Result<Vec<BlobRecord>, BlokError>;
    /// Blobs whose repair is due at `now_ms`.
    async fn repairs_due(&self, now_ms: i64, limit: u32) -> Result<Vec<BlobRecord>, BlokError>;
    /// Asks for a repair at `at_ms` (`None`: it is whole again) and records where it belongs.
    async fn set_repair(
        &self,
        blob: &str,
        placement: Option<&[String]>,
        at_ms: Option<i64>,
    ) -> Result<(), BlokError>;
    /// Forgets up to `limit` blobs no object and no upload refers to and nobody wrote since
    /// `before_ms`; the caller then deletes their files.
    async fn forget_unused(&self, before_ms: i64, limit: u32)
    -> Result<Vec<BlobRecord>, BlokError>;

    async fn credentials(&self) -> Result<Vec<Credential>, BlokError>;
    async fn credential(&self, access_key: &str) -> Result<Option<Credential>, BlokError>;
    async fn add_credential(&self, credential: &Credential) -> Result<(), BlokError>;
    /// Whether there was one.
    async fn remove_credential(&self, access_key: &str) -> Result<bool, BlokError>;
}
