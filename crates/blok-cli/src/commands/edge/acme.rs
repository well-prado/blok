//! ACME (plan P1-4): certificates for the routed hosts no file certificate covers, issued and
//! renewed by `blok-router`'s [`AcmeManager`] into the edge's SNI table without a restart.
//!
//! The manager owns the TLS table once it runs: every install replaces the table with its own
//! certificates plus the file certificates given to [`AcmeHandle::set_file_certs`], so the edge
//! hands it the `certs` of each new plan instead of replacing the table itself.

use std::path::PathBuf;
use std::time::Duration;

use blok_router::acme::{AcmeConfig, AcmeManager, CertStatus};
use blok_router::{CertEntry, Proxy, TlsCerts};
use tokio::task::JoinHandle;

use super::config::{AcmeSpec, LETS_ENCRYPT};

/// Where the account key and certificates live when `acme.storage` is absent.
pub const DEFAULT_STORAGE: &str = ".blok/edge/acme";

/// The running ACME manager; dropping it stops issuing and renewing.
#[derive(Debug)]
pub struct AcmeHandle {
    manager: AcmeManager,
    task: JoinHandle<()>,
}

impl AcmeHandle {
    /// Serves `entries` (the plan's file certificates) beside the ACME ones.
    pub fn set_file_certs(&self, entries: Vec<CertEntry>) -> Result<(), String> {
        self.manager
            .set_static_certs(entries)
            .map_err(|e| format!("certificates: {e}"))
    }

    /// Each ACME certificate's names, expiry and last error, for the status page.
    pub fn status(&self) -> Vec<CertStatus> {
        self.manager.status()
    }
}

impl Drop for AcmeHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Starts issuing and renewing certificates for `hosts` (one certificate per host) from
/// `spec`'s CA into `certs`, answering HTTP-01 challenges through `proxy`.
pub fn start_acme(
    spec: &AcmeSpec,
    hosts: &[String],
    certs: &TlsCerts,
    proxy: &Proxy,
    file_certs: Vec<CertEntry>,
) -> Result<AcmeHandle, String> {
    let storage = PathBuf::from(spec.storage.as_deref().unwrap_or(DEFAULT_STORAGE));
    let domains = hosts.iter().map(|h| vec![h.clone()]).collect();
    let mut config = AcmeConfig::new(directory(spec), storage, domains);
    config.contact_email = Some(spec.email.clone());
    if let Some(path) = &spec.ca_roots {
        let pem = std::fs::read(path).map_err(|e| format!("acme.caRoots {path}: {e}"))?;
        config.ca_roots_pem = Some(pem);
        // A test CA issues short-lived certificates: retry sooner than against a public CA.
        config.retry_initial = Duration::from_secs(2);
    }
    let manager =
        AcmeManager::new(config, certs.clone(), proxy).map_err(|e| format!("acme: {e}"))?;
    manager
        .set_static_certs(file_certs)
        .map_err(|e| format!("certificates: {e}"))?;
    let task = manager.spawn();
    Ok(AcmeHandle { manager, task })
}

/// The CA directory `spec` names, Let's Encrypt's production one when absent.
pub fn directory(spec: &AcmeSpec) -> &str {
    spec.directory.as_deref().unwrap_or(LETS_ENCRYPT)
}
