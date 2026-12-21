//! Errors raised while building a route table.

/// A route table that cannot be built; the caller keeps its current table.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RouterError {
    /// An upstream that is not `host:port`.
    #[error("invalid upstream {0:?}: expected host:port")]
    InvalidUpstream(String),
    /// A route with no upstream to send requests to.
    #[error("a route needs at least one upstream")]
    NoUpstreams,
    /// A hostname that is empty or holds characters a hostname cannot have.
    #[error("invalid hostname {0:?}")]
    InvalidHost(String),
    /// The same hostname given to two routes.
    #[error("hostname {0:?} is routed twice")]
    DuplicateHost(String),
}
