//! `blokctl agent`: the BLOK Cloud host agent (`docs/hosts.md` in blok-cloud, CLOUD-52..54).
//!
//! The agent pulls its [`HostConfig`](blok_cloud_core::types::HostConfig) from the control plane on
//! every heartbeat, keeps it in a two-copy [`ledger`], and a [`reconcile::Reconciler`] drives the
//! host toward it through three traits: [`runtime::Runtime`] (Podman Quadlet or local processes),
//! [`edge::Edge`] (Caddy or a file for `blokctl edge`) and [`mesh::Mesh`] (`WireGuard` + `nftables`).
//! Peers reach it over mTLS on the mesh ([`peer`]).

pub mod agent;
pub mod builds;
pub mod cli;
pub mod control;
pub mod edge;
mod error;
pub mod fsutil;
pub mod history;
pub mod identity;
pub mod jobs;
pub mod ledger;
pub mod mesh;
pub mod peer;
pub mod reboot;
pub mod reconcile;
pub mod render;
pub mod runtime;
pub mod sandbox;
pub mod saved;
pub mod sleep;
pub mod sysinfo;
pub mod traffic;

pub use error::{AgentError, Result};

/// The version the agent reports (`agentVersion`).
pub const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// One line to stderr in a single write (journald keeps it as one entry).
pub(crate) fn note(message: &str) {
    use std::io::Write as _;
    let line = format!("blok-agent: {message}\n");
    let _ = std::io::stderr().lock().write_all(line.as_bytes());
}

/// An id the control plane sends (instance, cert, build, log request) becomes part of a file name,
/// a unit name and a URL path: only `[A-Za-z0-9_-]`, 1 to 64 characters.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub(crate) fn check_id(kind: &str, id: &str) -> Result<()> {
    if valid_id(id) {
        Ok(())
    } else {
        Err(AgentError::Invalid(format!(
            "{kind} id {id:?} is not [A-Za-z0-9_-]{{1,64}}"
        )))
    }
}
