//! `blok-logs`: BLOK's log store (CLOUD-14, BLOK Cloud ADR 0048 §blok-logs).
//!
//! Lines arrive as NDJSON (what `blokctl serve` writes on stderr, and what the BLOK Cloud `http`
//! log drain sends) or OTLP/HTTP logs (JSON or protobuf). [`LogStore::ingest`] appends a batch to
//! the team's raw log and `fsync`s it before returning; [`LogStore::index_pending`] moves what
//! was appended into one tantivy index per day and team; [`LogStore::search`] reads them by
//! label, time range and text, and [`LogStore::count`] counts and sums them by label and time. [`LogStore::enforce_limits`] applies retention and the disk cap.
//! See the crate README for the on-disk format and the guarantees.

mod count;
mod index;
mod limits;
mod line;
mod parse;
mod raw;
mod search;
mod store;

pub use count::{Count, Counted, Group, MAX_GROUPS, MAX_STEPS, MAX_VALUES};
pub use index::{DayMeta, QUERY_FIELDS};
pub use limits::{LimitEvent, LimitKind, Limits};
pub use line::{Hit, LABEL_MAX_BYTES, LABELS_MAX, LogLine, level_of_severity, normalize_level};
pub use parse::{parse_ndjson, parse_ndjson_line, parse_otlp};
pub use search::{MAX_LIMIT, Query};
pub use store::{
    Clock, Config, DayInfo, Format, IndexReport, IngestReceipt, LogStore, spawn_indexer,
};

/// What can go wrong in the store. An HTTP layer maps `InvalidTeam`, `InvalidBody` and
/// `InvalidQuery` to 400, `OverDiskCap` to 429, the rest to 500.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid team name: {0}")]
    InvalidTeam(String),
    #[error("invalid body: {0}")]
    InvalidBody(String),
    #[error("invalid query: {0}")]
    InvalidQuery(String),
    #[error(
        "team {team} is over its disk cap ({used} of {cap} bytes) and has no closed day left to delete"
    )]
    OverDiskCap { team: String, used: u64, cap: u64 },
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("index: {0}")]
    Index(String),
    #[error("corrupt store: {0}")]
    Corrupt(String),
}

impl From<tantivy::TantivyError> for Error {
    fn from(e: tantivy::TantivyError) -> Self {
        Error::Index(e.to_string())
    }
}
