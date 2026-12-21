//! Where pending ACME challenges wait to be answered: HTTP-01 key authorizations by token (the
//! proxy answers `/.well-known/acme-challenge/<token>` on the plain listener) and TLS-ALPN-01
//! certificates by hostname (the TLS resolver serves them to a client offering `acme-tls/1`).

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use rcgen::{CertificateParams, CustomExtension, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::sign::CertifiedKey;

use crate::acme::AcmeError;
use crate::table::normalize_host;
use crate::tls::provider;

/// The ALPN protocol a TLS-ALPN-01 validator offers (RFC 8737).
pub const ACME_TLS_ALPN: &[u8] = b"acme-tls/1";

/// The self-signed certificate that answers a TLS-ALPN-01 challenge for one hostname: its SAN is
/// the hostname and its critical `acmeIdentifier` extension holds the SHA-256 of the key
/// authorization. Plain DER, so a store backed by a database can keep it as bytes.
#[derive(Clone)]
pub struct AlpnChallengeCert {
    /// The certificate, DER.
    pub cert_der: Vec<u8>,
    /// Its PKCS#8 private key, DER.
    pub key_der: Vec<u8>,
}

impl fmt::Debug for AlpnChallengeCert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlpnChallengeCert").finish_non_exhaustive()
    }
}

impl AlpnChallengeCert {
    /// A new certificate for `host` carrying `digest` (the SHA-256 of the key authorization).
    pub fn generate(host: &str, digest: &[u8]) -> Result<Self, AcmeError> {
        let key = KeyPair::generate().map_err(|err| AcmeError::Crypto(err.to_string()))?;
        let mut params = CertificateParams::new(vec![host.to_owned()])
            .map_err(|err| AcmeError::Crypto(err.to_string()))?;
        params.custom_extensions = vec![CustomExtension::new_acme_identifier(digest)];
        let cert = params
            .self_signed(&key)
            .map_err(|err| AcmeError::Crypto(err.to_string()))?;
        Ok(Self {
            cert_der: cert.der().to_vec(),
            key_der: key.serialize_der(),
        })
    }

    /// The `rustls` key the resolver hands out for it.
    pub fn certified_key(&self) -> Result<Arc<CertifiedKey>, AcmeError> {
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key_der.clone()));
        let signing = provider()
            .key_provider
            .load_private_key(key)
            .map_err(|err| AcmeError::Crypto(err.to_string()))?;
        let chain = vec![CertificateDer::from(self.cert_der.clone())];
        Ok(Arc::new(CertifiedKey::new(chain, signing)))
    }
}

/// Pending challenges, shared by the ACME manager (which writes them) and the listeners (which
/// answer them). The in-memory [`MemoryChallenges`] serves one process; a control plane running
/// several routers gives one backed by its database. Reads are on the request path and sync:
/// an implementation keeps what it serves in memory.
pub trait ChallengeStore: Send + Sync + fmt::Debug + 'static {
    /// Publishes the HTTP-01 answer for `token`.
    fn put_http01(&self, token: &str, key_authorization: &str) -> Result<(), AcmeError>;
    /// The HTTP-01 answer for `token`, if one is pending.
    fn http01(&self, token: &str) -> Option<String>;
    /// Withdraws the HTTP-01 answer for `token`.
    fn remove_http01(&self, token: &str);
    /// Publishes the TLS-ALPN-01 certificate for `host`.
    fn put_tls_alpn01(&self, host: &str, cert: &AlpnChallengeCert) -> Result<(), AcmeError>;
    /// The TLS-ALPN-01 certificate for `host` (normalized), if one is pending.
    fn tls_alpn01(&self, host: &str) -> Option<Arc<CertifiedKey>>;
    /// Withdraws the TLS-ALPN-01 certificate for `host`.
    fn remove_tls_alpn01(&self, host: &str);
}

/// Challenges kept in this process's memory.
#[derive(Debug, Default)]
pub struct MemoryChallenges {
    http: Mutex<HashMap<String, String>>,
    alpn: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

impl MemoryChallenges {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }
}

fn host_key(host: &str) -> Result<String, AcmeError> {
    normalize_host(host).ok_or_else(|| AcmeError::Config(format!("invalid hostname {host:?}")))
}

impl ChallengeStore for MemoryChallenges {
    fn put_http01(&self, token: &str, key_authorization: &str) -> Result<(), AcmeError> {
        let mut http = self.http.lock().unwrap_or_else(PoisonError::into_inner);
        http.insert(token.to_owned(), key_authorization.to_owned());
        Ok(())
    }

    fn http01(&self, token: &str) -> Option<String> {
        let http = self.http.lock().unwrap_or_else(PoisonError::into_inner);
        http.get(token).cloned()
    }

    fn remove_http01(&self, token: &str) {
        let mut http = self.http.lock().unwrap_or_else(PoisonError::into_inner);
        http.remove(token);
    }

    fn put_tls_alpn01(&self, host: &str, cert: &AlpnChallengeCert) -> Result<(), AcmeError> {
        let key = cert.certified_key()?;
        let mut alpn = self.alpn.lock().unwrap_or_else(PoisonError::into_inner);
        alpn.insert(host_key(host)?, key);
        Ok(())
    }

    fn tls_alpn01(&self, host: &str) -> Option<Arc<CertifiedKey>> {
        let alpn = self.alpn.lock().unwrap_or_else(PoisonError::into_inner);
        alpn.get(&normalize_host(host)?).cloned()
    }

    fn remove_tls_alpn01(&self, host: &str) {
        let Some(key) = normalize_host(host) else {
            return;
        };
        let mut alpn = self.alpn.lock().unwrap_or_else(PoisonError::into_inner);
        alpn.remove(&key);
    }
}
