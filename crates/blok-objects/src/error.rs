//! Errors: [`StoreError`] inside, [`S3Error`] on the wire.

use blok_domain::BlokError;

/// What went wrong with a blob or a replica.
#[derive(Debug)]
pub enum StoreError {
    Io(std::io::Error),
    /// The replica does not have the blob.
    Missing,
    /// The bytes on disk are not the ones that were written.
    Corrupt(String),
    /// Too few replicas have it on disk.
    NoQuorum(String),
    Replica(String),
    Index(BlokError),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "io: {e}"),
            Self::Missing => f.write_str("the replica does not have the blob"),
            Self::Corrupt(what) => write!(f, "corrupt: {what}"),
            Self::NoQuorum(what) => write!(f, "too few replicas: {what}"),
            Self::Replica(what) => write!(f, "replica: {what}"),
            Self::Index(e) => write!(f, "index: {}", e.message),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::NotFound {
            Self::Missing
        } else {
            Self::Io(e)
        }
    }
}

impl From<BlokError> for StoreError {
    fn from(e: BlokError) -> Self {
        Self::Index(e)
    }
}

impl From<tokio::task::JoinError> for StoreError {
    fn from(e: tokio::task::JoinError) -> Self {
        Self::Io(std::io::Error::other(e))
    }
}

/// An error as S3 names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Error {
    pub code: &'static str,
    pub status: u16,
    pub message: String,
}

impl S3Error {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            status,
            message: message.into(),
        }
    }

    pub fn denied(message: impl Into<String>) -> Self {
        Self::new(403, "AccessDenied", message)
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(400, "InvalidArgument", message)
    }

    pub fn no_bucket() -> Self {
        Self::new(404, "NoSuchBucket", "The specified bucket does not exist.")
    }

    pub fn no_key() -> Self {
        Self::new(404, "NoSuchKey", "The specified key does not exist.")
    }

    pub fn no_upload() -> Self {
        Self::new(
            404,
            "NoSuchUpload",
            "The specified upload does not exist. It may have been completed or aborted.",
        )
    }

    pub fn precondition() -> Self {
        Self::new(
            412,
            "PreconditionFailed",
            "At least one of the preconditions you specified did not hold.",
        )
    }
}

impl From<StoreError> for S3Error {
    /// The cause goes to the log; the client learns only whether to try again.
    fn from(e: StoreError) -> Self {
        tracing::error!(error = %e, "object store");
        match e {
            StoreError::NoQuorum(_) | StoreError::Replica(_) | StoreError::Index(_) => Self::new(
                503,
                "ServiceUnavailable",
                "The store cannot take the request now. Try again.",
            ),
            _ => Self::new(500, "InternalError", "We encountered an internal error."),
        }
    }
}

impl From<BlokError> for S3Error {
    fn from(e: BlokError) -> Self {
        StoreError::Index(e).into()
    }
}
