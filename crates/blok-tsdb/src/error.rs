//! The store's errors, each with a stable `snake_case` code.

use std::io;

/// Everything the store can fail with.
#[derive(Debug, thiserror::Error)]
pub enum TsdbError {
    /// A disk read or write failed.
    #[error("tsdb i/o error: {0}")]
    Io(#[from] io::Error),
    /// A block or WAL file failed its checksum or does not parse.
    #[error("tsdb data is corrupt: {0}")]
    Corrupt(String),
    /// A line of a Prometheus text exposition does not parse; nothing of that scrape is stored.
    #[error("exposition line {line}: {reason}")]
    Parse { line: usize, reason: String },
    /// A series lacks the `team` or `app` label every series must carry.
    #[error("series has no `{0}` label")]
    MissingTenant(&'static str),
    /// A new series would take its team past the team's series cap.
    #[error("team `{team}` reached its limit of {limit} series")]
    SeriesLimit { team: String, limit: usize },
    /// A regex matcher does not compile.
    #[error("invalid matcher on `{name}`: {reason}")]
    InvalidMatcher { name: String, reason: String },
}

impl TsdbError {
    /// The stable code an HTTP API answers with.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "tsdb_io",
            Self::Corrupt(_) => "tsdb_corrupt",
            Self::Parse { .. } => "invalid_exposition",
            Self::MissingTenant(_) => "missing_tenant_label",
            Self::SeriesLimit { .. } => "series_limit",
            Self::InvalidMatcher { .. } => "invalid_matcher",
        }
    }
}

pub(crate) fn corrupt(what: impl Into<String>) -> TsdbError {
    TsdbError::Corrupt(what.into())
}
