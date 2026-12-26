//! `blok-router`: the first piece of BLOK's own edge (ADR 0021, piece 1; plan P1-2).
//!
//! A reverse proxy that picks an app by the request's `Host` (or HTTP/2 `:authority`) from a
//! [`RouteTable`], forwards to one of the route's upstreams in round robin, passes WebSocket
//! upgrades through as a byte tunnel and streams bodies (SSE included) frame by frame, never
//! buffering them. Text-like responses are compressed by `Accept-Encoding` (P1-5) and a route can
//! answer from a folder first, with `ETag`, `304` and `Range` (P1-6). An unknown host gets `421 Misdirected Request` unless the table has a fallback.
//!
//! The table lives behind an [`arc_swap::ArcSwap`]: [`Proxy::replace_routes`] swaps it whole and
//! atomically, so a request sees either the old table or the new one, and requests in flight keep
//! the route they started with. TLS ([`serve_tls`], P1-3) terminates with `rustls`, choosing the
//! certificate by SNI from a [`CertTable`] swapped the same way ([`TlsCerts::replace`]); a
//! certificate is checked before it enters the table. The `edge` section of `blok.json` (P1-7)
//! builds on this crate; nothing from it enters the engine.
//!
//! # ACME (P1-4)
//!
//! [`acme::AcmeManager`] issues and renews certificates from an ACME CA (Let's Encrypt, or any
//! RFC 8555 directory) and keeps them in the [`TlsCerts`] table without a restart:
//!
//! ```no_run
//! # async fn edge() -> Result<(), Box<dyn std::error::Error>> {
//! use blok_router::acme::{AcmeConfig, AcmeManager, ChallengeKind, LETS_ENCRYPT_PRODUCTION};
//! use blok_router::{Proxy, ProxyConfig, RouteTable, TlsCerts};
//!
//! let proxy = Proxy::new(RouteTable::new(), ProxyConfig::default());
//! let certs = TlsCerts::default();
//! let mut config = AcmeConfig::new(
//!     LETS_ENCRYPT_PRODUCTION,
//!     "/var/lib/blok/acme",
//!     vec![vec!["example.com".into(), "www.example.com".into()]],
//! );
//! config.contact_email = Some("ops@example.com".into());
//! config.challenge = ChallengeKind::Http01; // or TlsAlpn01: no port 80 needed
//! // Loads what the store holds and serves it at once; installs the challenge answers in
//! // `proxy` (HTTP-01 on the plain listener) and `certs` (TLS-ALPN-01).
//! let acme = AcmeManager::new(config, certs.clone(), &proxy)?;
//! let _task = acme.spawn(); // orders what is missing, renews at 2/3 of the lifetime
//! let plain = tokio::net::TcpListener::bind("0.0.0.0:80").await?;
//! let tls = tokio::net::TcpListener::bind("0.0.0.0:443").await?;
//! tokio::spawn(blok_router::serve_redirect(plain, proxy.clone(), 443));
//! tokio::spawn(blok_router::serve_tls(tls, proxy, certs));
//! for cert in acme.status() {
//!     println!("{:?} until {:?}: {:?}", cert.names, cert.not_after, cert.last_error);
//! }
//! # Ok(()) }
//! ```
//!
//! - [`acme::AcmeConfig`]: directory URL, contact, store directory, hostname sets (one
//!   certificate each), challenge kind, extra CA roots, backoff and order timeout.
//! - [`acme::AcmeManager`]: `new` / `with_challenge_store` (a shared [`acme::ChallengeStore`]),
//!   `spawn`, `status` ([`acme::CertStatus`]: names, validity, renewal time, last error,
//!   failures), `force_renewal(host)` and `set_static_certs` (certificates uploaded by hand,
//!   served beside the ACME ones: the manager owns the table).
//! - [`acme::CertStore`]: the account key (`account.key.pem`) and one JSON file per certificate
//!   (`certs/<first name>.json`: names, chain, key), each written to a `0600` temporary file,
//!   fsynced, renamed and its directory fsynced before use, so `kill -9` loses nothing.

pub mod acme;
mod compress;
mod error;
mod gate;
mod headers;
mod health;
mod listener;
mod load;
mod outbound;
mod proxy;
mod server;
mod static_files;
mod table;
mod tls;

pub use error::{CertError, RouterError};
pub use gate::{Gate, GateStatus, HOLD_FOR, serve_gate};
pub use listener::bind_reuseport;
pub use load::{HostTraffic, UpstreamLoad};
pub use proxy::{BoxError, Proxy, ProxyBody, ProxyConfig};
pub use server::{
    IDLE_GRACE, serve, serve_draining, serve_redirect, serve_redirect_draining, serve_tls,
    serve_tls_draining, serve_tls_until, serve_until,
};
pub use table::{Route, RouteOptions, RouteTable, Upstream, normalize_host};
pub use tls::{ALPN_PROTOCOLS, CertEntry, CertTable, TlsCerts};
