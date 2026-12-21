//! Errors raised while building a route table or a certificate table.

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

/// A certificate refused before it enters the TLS table; the caller keeps its current table.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum CertError {
    /// A file that could not be read.
    #[error("cannot read {0}: {1}")]
    Read(String, String),
    /// A key file that others than its owner can read.
    #[error("key file {0} has mode {1:o}: it must be readable by its owner only (0600)")]
    KeyFileOpen(String, u32),
    /// PEM that holds no certificate or key, or does not parse.
    #[error("bad PEM: {0}")]
    BadPem(String),
    /// A private key the TLS provider cannot use.
    #[error("unusable private key: {0}")]
    BadKey(String),
    /// A private key that does not belong to the leaf certificate.
    #[error("the private key does not match the certificate")]
    KeyMismatch,
    /// A certificate given for no hostname.
    #[error("a certificate needs at least one hostname")]
    NoHosts,
    /// A hostname that is not one.
    #[error("invalid hostname {0:?}")]
    InvalidHost(String),
    /// A hostname the certificate's names do not cover.
    #[error("the certificate does not cover {0:?}")]
    NameNotCovered(String),
    /// The same hostname given to two certificates.
    #[error("hostname {0:?} has two certificates")]
    DuplicateHost(String),
    /// A certificate past its `notAfter`.
    #[error("the certificate has expired")]
    Expired,
    /// A certificate before its `notBefore`.
    #[error("the certificate is not valid yet")]
    NotYetValid,
    /// A certificate whose extended key usage excludes server authentication.
    #[error("the certificate is not for server authentication")]
    NotForServerAuth,
    /// A leaf whose issuer is not in the chain (upload the full chain).
    #[error("the chain does not reach the leaf's issuer: upload the full chain (fullchain.pem)")]
    IncompleteChain,
    /// Any other reason the certificate fails its checks.
    #[error("invalid certificate: {0}")]
    Invalid(String),
}
