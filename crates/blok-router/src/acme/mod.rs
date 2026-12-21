//! ACME (plan P1-4): certificates issued and renewed without a restart.
//!
//! An [`AcmeManager`] keeps one certificate per configured hostname set. It loads what the
//! [`CertStore`] holds at start (so a restart serves from disk at once), orders what is missing
//! through HTTP-01 (answered by the [`Proxy`](crate::Proxy) on the plain listener) or
//! TLS-ALPN-01 (answered by the [`TlsCerts`](crate::TlsCerts) resolver for `acme-tls/1`),
//! renews each at two thirds of its lifetime, retries failures with exponential backoff, and
//! swaps every new certificate into the SNI table with [`TlsCerts::replace`](crate::TlsCerts::replace):
//! connections already open keep the certificate they agreed on. A certificate is checked like
//! any other before it enters the table, and written to disk and fsynced before it is served.

mod challenge;
mod client;
mod manager;
mod store;
mod validity;

use std::path::PathBuf;
use std::time::Duration;

pub use challenge::{ACME_TLS_ALPN, AlpnChallengeCert, ChallengeStore, MemoryChallenges};
pub use manager::{AcmeManager, CertStatus};
pub use store::{CertStore, StoredCert};
pub use validity::validity;

use crate::error::CertError;
use crate::table::normalize_host;

/// Let's Encrypt's production directory.
pub const LETS_ENCRYPT_PRODUCTION: &str = "https://acme-v02.api.letsencrypt.org/directory";
/// Let's Encrypt's staging directory (untrusted certificates, generous rate limits).
pub const LETS_ENCRYPT_STAGING: &str = "https://acme-staging-v02.api.letsencrypt.org/directory";
/// Where HTTP-01 challenges are fetched on the plain listener.
pub(crate) const ACME_CHALLENGE_PATH: &str = "/.well-known/acme-challenge/";

/// How the CA checks that this router answers for a hostname.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChallengeKind {
    /// `http://<host>/.well-known/acme-challenge/<token>` on port 80: the plain listener
    /// ([`serve`](crate::serve) or [`serve_redirect`](crate::serve_redirect)) must be on it.
    #[default]
    Http01,
    /// A TLS handshake on port 443 offering ALPN `acme-tls/1`: the TLS listener
    /// ([`serve_tls`](crate::serve_tls)) must be on it. Needs no plain port.
    TlsAlpn01,
}

/// What the [`AcmeManager`] issues and where it keeps it.
#[derive(Debug, Clone)]
pub struct AcmeConfig {
    /// The CA's directory URL (`https://`), e.g. [`LETS_ENCRYPT_PRODUCTION`].
    pub directory_url: String,
    /// The account's contact address (without `mailto:`), for the CA's expiry notices.
    pub contact_email: Option<String>,
    /// The store directory: account key and certificates (created `0700`).
    pub store_dir: PathBuf,
    /// One certificate per inner list; its first name names the file. Wildcards need DNS-01
    /// and are refused.
    pub domains: Vec<Vec<String>>,
    /// The challenge every order answers.
    pub challenge: ChallengeKind,
    /// PEM roots trusted for the directory's HTTPS besides the Mozilla list (a private CA, or
    /// Pebble's in tests).
    pub ca_roots_pem: Option<Vec<u8>>,
    /// The first wait after a failed order; doubled on each failure after it.
    pub retry_initial: Duration,
    /// The longest wait between two attempts.
    pub retry_max: Duration,
    /// Longest wait for the CA to validate an order and then to issue it.
    pub order_timeout: Duration,
}

impl AcmeConfig {
    /// A config for `domains` at `directory_url`, stored in `store_dir`, answering HTTP-01,
    /// retrying from one minute up to six hours.
    pub fn new(
        directory_url: impl Into<String>,
        store_dir: impl Into<PathBuf>,
        domains: Vec<Vec<String>>,
    ) -> Self {
        Self {
            directory_url: directory_url.into(),
            contact_email: None,
            store_dir: store_dir.into(),
            domains,
            challenge: ChallengeKind::Http01,
            ca_roots_pem: None,
            retry_initial: Duration::from_mins(1),
            retry_max: Duration::from_hours(6),
            order_timeout: Duration::from_secs(90),
        }
    }

    /// The hostname sets, normalized; refuses an empty set, a wildcard, an invalid name and a
    /// name in two sets.
    pub(crate) fn normalized_domains(&self) -> Result<Vec<Vec<String>>, AcmeError> {
        let mut seen = std::collections::HashSet::new();
        let mut sets = Vec::with_capacity(self.domains.len());
        for set in &self.domains {
            if set.is_empty() {
                return Err(AcmeError::Config(
                    "a certificate needs a hostname".to_owned(),
                ));
            }
            let mut names = Vec::with_capacity(set.len());
            for name in set {
                if name.starts_with("*.") {
                    return Err(AcmeError::Config(format!(
                        "{name:?}: wildcards need DNS-01, which this router does not answer"
                    )));
                }
                let host = normalize_host(name)
                    .ok_or_else(|| AcmeError::Config(format!("invalid hostname {name:?}")))?;
                if !seen.insert(host.clone()) {
                    return Err(AcmeError::Config(format!(
                        "{host:?} is in two certificates"
                    )));
                }
                names.push(host);
            }
            sets.push(names);
        }
        Ok(sets)
    }
}

/// Why ACME could not do something; the manager records it in the certificate's status and
/// tries again later.
#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
pub enum AcmeError {
    /// A configuration the manager refuses.
    #[error("ACME config: {0}")]
    Config(String),
    /// The store directory could not be read or written.
    #[error("certificate store: {0}")]
    Store(String),
    /// The CA refused or could not be reached.
    #[error("ACME: {0}")]
    Acme(String),
    /// A key or certificate could not be made.
    #[error("crypto: {0}")]
    Crypto(String),
    /// The issued certificate failed the checks of the SNI table.
    #[error("issued certificate refused: {0}")]
    Cert(#[from] CertError),
}
