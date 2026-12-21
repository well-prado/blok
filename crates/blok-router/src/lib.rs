//! `blok-router`: the first piece of BLOK's own edge (ADR 0021, piece 1; plan P1-2).
//!
//! A reverse proxy that picks an app by the request's `Host` (or HTTP/2 `:authority`) from a
//! [`RouteTable`], forwards to one of the route's upstreams in round robin, passes WebSocket
//! upgrades through as a byte tunnel and streams bodies (SSE included) frame by frame, never
//! buffering them. An unknown host gets `421 Misdirected Request` unless the table has a fallback.
//!
//! The table lives behind an [`arc_swap::ArcSwap`]: [`Proxy::replace_routes`] swaps it whole and
//! atomically, so a request sees either the old table or the new one, and requests in flight keep
//! the route they started with. TLS ([`serve_tls`], P1-3) terminates with `rustls`, choosing the
//! certificate by SNI from a [`CertTable`] swapped the same way ([`TlsCerts::replace`]); a
//! certificate is checked before it enters the table. ACME (P1-4) and the `edge` section of `blok.json`
//! (P1-7) build on this crate; nothing from it enters the engine.

mod error;
mod headers;
mod health;
mod proxy;
mod server;
mod table;
mod tls;

pub use error::{CertError, RouterError};
pub use proxy::{BoxError, Proxy, ProxyBody, ProxyConfig};
pub use server::{serve, serve_redirect, serve_tls, serve_tls_until, serve_until};
pub use table::{Route, RouteOptions, RouteTable, Upstream, normalize_host};
pub use tls::{ALPN_PROTOCOLS, CertEntry, CertTable, TlsCerts};
