//! TLS termination (plan P1-3): certificates checked before they enter an SNI table that is
//! swapped whole and atomically, like the route table.
//!
//! A certificate enters a [`CertTable`] only when its key matches its leaf, its names cover every
//! host it is given for, it is valid now, its purpose allows server authentication and its chain
//! leads to the issuer it names. A table that fails any of these is never built, so the caller
//! keeps serving the one it has. [`TlsCerts`] is the `rustls` resolver: every handshake reads the
//! table in place at that moment, and a connection already open keeps the certificate it agreed on.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, PoisonError, RwLock};

use arc_swap::ArcSwap;
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{ServerConfig, version};

use crate::acme::{ACME_TLS_ALPN, ChallengeStore};
use crate::error::CertError;
use crate::table::normalize_host;

/// The ALPN protocols the TLS listener offers, most preferred first.
pub const ALPN_PROTOCOLS: [&[u8]; 2] = [b"h2", b"http/1.1"];

/// One certificate as uploaded: the PEM chain (leaf first, then its intermediates, as in a
/// `fullchain.pem`), its PEM private key, and the hostnames it is served for.
#[derive(Clone)]
pub struct CertEntry {
    /// Hostnames served with this certificate; `*.example.com` covers one label under it.
    pub hosts: Vec<String>,
    /// The PEM certificate chain, leaf first.
    pub chain_pem: Vec<u8>,
    /// The PEM private key (PKCS#8, PKCS#1 or SEC1).
    pub key_pem: Vec<u8>,
}

impl fmt::Debug for CertEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CertEntry")
            .field("hosts", &self.hosts)
            .finish_non_exhaustive()
    }
}

impl CertEntry {
    /// Reads a chain and a key from files. The key file must be readable by its owner only
    /// (mode `0600` or tighter) where the platform has modes.
    pub fn from_files(hosts: Vec<String>, chain: &Path, key: &Path) -> Result<Self, CertError> {
        let read = |path: &Path| {
            std::fs::read(path)
                .map_err(|err| CertError::Read(path.display().to_string(), err.to_string()))
        };
        key_is_private(key)?;
        Ok(Self {
            hosts,
            chain_pem: read(chain)?,
            key_pem: read(key)?,
        })
    }
}

#[cfg(unix)]
fn key_is_private(key: &Path) -> Result<(), CertError> {
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::metadata(key)
        .map_err(|err| CertError::Read(key.display().to_string(), err.to_string()))?;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(CertError::KeyFileOpen(key.display().to_string(), mode));
    }
    Ok(())
}

#[cfg(not(unix))]
fn key_is_private(_key: &Path) -> Result<(), CertError> {
    Ok(())
}

/// Hostname → certificate, built only from certificates that passed every check.
#[derive(Debug, Default)]
pub struct CertTable {
    hosts: HashMap<String, Arc<CertifiedKey>>,
    fallback: Option<Arc<CertifiedKey>>,
}

impl CertTable {
    /// An empty table: every handshake is refused.
    pub fn new() -> Self {
        Self::default()
    }

    /// Checks `entry` and adds it for each of its hosts.
    pub fn with_cert(mut self, entry: &CertEntry) -> Result<Self, CertError> {
        self.add(entry, UnixTime::now())?;
        Ok(self)
    }

    /// Checks `entry` and serves it to a client that sends no SNI name or one the table lacks.
    pub fn with_fallback(mut self, entry: &CertEntry) -> Result<Self, CertError> {
        self.fallback = Some(certified(entry, UnixTime::now())?);
        Ok(self)
    }

    /// Builds a table from `entries`; the first refused certificate fails the whole table.
    pub fn from_entries(entries: &[CertEntry]) -> Result<Self, CertError> {
        entries.iter().try_fold(Self::new(), Self::with_cert)
    }

    fn add(&mut self, entry: &CertEntry, now: UnixTime) -> Result<(), CertError> {
        let key = certified(entry, now)?;
        for host in &entry.hosts {
            let name = table_key(host)?;
            if self.hosts.insert(name.clone(), key.clone()).is_some() {
                return Err(CertError::DuplicateHost(name));
            }
        }
        Ok(())
    }

    /// The certificate for the SNI name `host`: exact, then `*.` its parent, then the fallback.
    pub fn lookup(&self, host: Option<&str>) -> Option<Arc<CertifiedKey>> {
        let host = host.and_then(normalize_host);
        let exact = host.as_deref().and_then(|h| self.hosts.get(h));
        let wildcard = || {
            let parent = host.as_deref()?.split_once('.')?.1;
            self.hosts.get(&format!("*.{parent}"))
        };
        exact
            .or_else(wildcard)
            .cloned()
            .or_else(|| self.fallback.clone())
    }

    /// The hostnames the table serves, normalized.
    pub fn hosts(&self) -> impl Iterator<Item = &str> {
        self.hosts.keys().map(String::as_str)
    }
}

/// The table key for a configured host: normalized, a leading `*.` kept.
fn table_key(host: &str) -> Result<String, CertError> {
    let invalid = || CertError::InvalidHost(host.to_owned());
    match host.strip_prefix("*.") {
        Some(rest) => normalize_host(rest)
            .map(|r| format!("*.{r}"))
            .ok_or_else(invalid),
        None => normalize_host(host).ok_or_else(invalid),
    }
}

/// Parses and checks one entry: key matches, names cover the hosts, valid now, server auth.
fn certified(entry: &CertEntry, now: UnixTime) -> Result<Arc<CertifiedKey>, CertError> {
    if entry.hosts.is_empty() {
        return Err(CertError::NoHosts);
    }
    let chain = CertificateDer::pem_slice_iter(&entry.chain_pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|err| CertError::BadPem(format!("certificate chain: {err}")))?;
    let key = PrivateKeyDer::from_pem_slice(&entry.key_pem)
        .map_err(|err| CertError::BadPem(format!("private key: {err}")))?;
    let Some(leaf) = chain.first() else {
        return Err(CertError::BadPem("no certificate in the chain".to_owned()));
    };
    let leaf_cert =
        webpki::EndEntityCert::try_from(leaf).map_err(|err| CertError::Invalid(err.to_string()))?;
    check_chain(&leaf_cert, &chain, now)?;
    for host in &entry.hosts {
        check_name(&leaf_cert, host)?;
    }
    let provider = provider();
    let signing = provider
        .key_provider
        .load_private_key(key)
        .map_err(|err| CertError::BadKey(err.to_string()))?;
    let certified = CertifiedKey::new(chain, signing);
    certified.keys_match().map_err(|_| CertError::KeyMismatch)?;
    Ok(Arc::new(certified))
}

/// The leaf is valid now, allows server authentication and is signed by the next certificate
/// of the chain (a lone certificate must sign itself). Whether a client trusts the issuer is
/// the client's call; the chain is only checked to be whole.
fn check_chain(
    leaf_cert: &webpki::EndEntityCert<'_>,
    chain: &[CertificateDer<'_>],
    now: UnixTime,
) -> Result<(), CertError> {
    let Some(top) = chain.last() else {
        return Err(CertError::BadPem("no certificate in the chain".to_owned()));
    };
    let anchor =
        webpki::anchor_from_trusted_cert(top).map_err(|err| CertError::Invalid(err.to_string()))?;
    let intermediates = chain.get(1..).unwrap_or_default();
    leaf_cert
        .verify_for_usage(
            provider().signature_verification_algorithms.all,
            &[anchor],
            intermediates,
            now,
            webpki::KeyUsage::server_auth(),
            None,
            None,
        )
        .map(|_| ())
        .map_err(chain_error)
}

fn chain_error(err: webpki::Error) -> CertError {
    #[allow(deprecated)]
    match err {
        webpki::Error::CertExpired { .. } => CertError::Expired,
        webpki::Error::CertNotValidYet { .. } => CertError::NotYetValid,
        webpki::Error::RequiredEkuNotFound | webpki::Error::RequiredEkuNotFoundContext(_) => {
            CertError::NotForServerAuth
        }
        webpki::Error::UnknownIssuer => CertError::IncompleteChain,
        other => CertError::Invalid(other.to_string()),
    }
}

/// `host` is among the leaf's names; a `*.example.com` host needs a wildcard name.
fn check_name(leaf: &webpki::EndEntityCert<'_>, host: &str) -> Result<(), CertError> {
    let key = table_key(host)?;
    // A name a wildcard covers and nothing exact would: proves the certificate holds `*.parent`.
    let probe = match key.strip_prefix("*.") {
        Some(parent) => format!("blok-wildcard-probe.{parent}"),
        None => key.clone(),
    };
    let name = ServerName::try_from(probe).map_err(|_| CertError::InvalidHost(host.to_owned()))?;
    leaf.verify_is_valid_for_subject_name(&name)
        .map_err(|_| CertError::NameNotCovered(key))
}

/// The process default provider when one is installed, else `ring`: the provider the workspace
/// already builds `rustls` with (through `reqwest`); `aws-lc-rs`, with the post-quantum key
/// exchange `ring` lacks, would add a C build (cmake, nasm) to every target.
pub(crate) fn provider() -> Arc<CryptoProvider> {
    #[allow(deprecated)]
    let ring = || Arc::new(rustls::crypto::ring::default_provider());
    CryptoProvider::get_default().cloned().unwrap_or_else(ring)
}

/// The `rustls` certificate resolver over a swapped [`CertTable`]. Cheap to clone; clones share
/// the table.
#[derive(Debug, Clone, Default)]
pub struct TlsCerts {
    table: Arc<ArcSwap<CertTable>>,
    /// TLS-ALPN-01 certificates, served to a client offering `acme-tls/1` (P1-4).
    challenges: Arc<RwLock<Option<Arc<dyn ChallengeStore>>>>,
}

impl TlsCerts {
    /// A resolver serving `table`.
    pub fn new(table: CertTable) -> Self {
        Self {
            table: Arc::new(ArcSwap::from_pointee(table)),
            challenges: Arc::default(),
        }
    }

    /// Answers TLS-ALPN-01 from `store`: a client offering ALPN `acme-tls/1` gets the challenge
    /// certificate pending for its SNI name (or no handshake), never one from the table.
    pub fn set_acme_challenges(&self, store: Arc<dyn ChallengeStore>) {
        let mut slot = self
            .challenges
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(store);
    }

    fn alpn_challenge(&self, host: Option<&str>) -> Option<Arc<CertifiedKey>> {
        let store = self
            .challenges
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()?;
        store.tls_alpn01(host?)
    }

    /// Swaps in `table` atomically and returns the one it replaced. Handshakes from now on use
    /// it; connections already open keep their certificate.
    pub fn replace(&self, table: CertTable) -> Arc<CertTable> {
        self.table.swap(Arc::new(table))
    }

    /// The table in use now.
    pub fn table(&self) -> Arc<CertTable> {
        self.table.load_full()
    }

    /// A server config (TLS 1.2 and 1.3, ALPN `h2` then `http/1.1`, and `acme-tls/1` for
    /// TLS-ALPN-01 validators) resolving through `self`.
    pub fn server_config(&self) -> Result<Arc<ServerConfig>, CertError> {
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&version::TLS13, &version::TLS12])
            .map_err(|err| CertError::Invalid(err.to_string()))?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(self.clone()));
        config.alpn_protocols = ALPN_PROTOCOLS.iter().map(|p| p.to_vec()).collect();
        config.alpn_protocols.push(ACME_TLS_ALPN.to_vec());
        Ok(Arc::new(config))
    }
}

impl ResolvesServerCert for TlsCerts {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let acme = client_hello
            .alpn()
            .is_some_and(|mut protocols| protocols.any(|p| p == ACME_TLS_ALPN));
        if acme {
            return self.alpn_challenge(client_hello.server_name());
        }
        self.table.load().lookup(client_hello.server_name())
    }
}
