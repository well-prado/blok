//! ACME (plan P1-4) integration point. The `acme` section is parsed and checked
//! ([`super::config::AcmeSpec`]); issuing and renewing certificates is `blok-router`'s ACME
//! manager, which this build does not have yet.
//!
//! To wire it in, replace the body of [`start_acme`]: build the router's ACME config from `spec`
//! (email, directory, the hosts of `hosts`), start its manager with the `certs` handle so every
//! issued or renewed certificate goes into the SNI table through `TlsCerts::replace` (merged with
//! the file certificates of the current plan), and answer HTTP-01 challenges on the plain
//! listener, which already passes `/.well-known/acme-challenge/` through instead of redirecting.
//! Return the manager's handle as [`AcmeHandle`] so the edge can stop it and show its state.

use blok_router::TlsCerts;

use super::config::{AcmeSpec, LETS_ENCRYPT};

/// The running ACME manager, once there is one.
#[derive(Debug)]
pub struct AcmeHandle {
    _private: (),
}

/// Why ACME is not running.
pub const ACME_UNAVAILABLE: &str = "acme is not available in this build: the edge serves only \
     the certificates in \"certs\" (ACME issuance arrives with blok-router's ACME manager, P1-4)";

/// Starts issuing and renewing certificates for `hosts` from `spec`'s CA into `certs`.
///
/// **Integration point (P1-4):** this build has no ACME manager, so it returns
/// [`ACME_UNAVAILABLE`] and the caller logs it and keeps serving the file certificates.
pub fn start_acme(
    spec: &AcmeSpec,
    hosts: &[String],
    certs: &TlsCerts,
) -> Result<AcmeHandle, String> {
    let _ = (directory(spec), hosts, certs);
    Err(ACME_UNAVAILABLE.to_owned())
}

/// The CA directory `spec` names, Let's Encrypt's production one when absent.
pub fn directory(spec: &AcmeSpec) -> &str {
    spec.directory.as_deref().unwrap_or(LETS_ENCRYPT)
}
