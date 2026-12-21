//! The agent's own API for its peers, on the mesh address over mTLS: a client must present a
//! certificate that chains to the install's CA (from enrollment).
//!
//! - `GET /v1/health` → `{ hostId, generationApplied }`
//! - `GET /v1/images/:digest` → the image as `podman save` output

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_util::io::ReaderStream;

use crate::runtime::Runtime;
use crate::{AgentError, Result, note};

/// The port of the peer API.
pub const PEER_PORT: u16 = 7443;

/// What the peer API reads.
#[derive(Clone)]
pub struct PeerState {
    pub host_id: String,
    pub runtime: Arc<dyn Runtime>,
    /// The generation applied now.
    pub generation: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl std::fmt::Debug for PeerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerState")
            .field("host_id", &self.host_id)
            .finish_non_exhaustive()
    }
}

fn tls_err(e: impl std::fmt::Display) -> AgentError {
    AgentError::Tls(e.to_string())
}

/// The ring crypto provider (the workspace builds rustls with ring only, so no post-quantum key
/// exchange; the peer API only runs inside the `WireGuard` mesh, which has its own encryption).
#[allow(deprecated)]
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A TLS server config that requires a client certificate chaining to `ca_pem`.
pub fn server_config(
    cert_pem: &str,
    key_pem: &str,
    ca_pem: &str,
) -> Result<Arc<rustls::ServerConfig>> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert_pem.as_bytes())
        .collect::<std::result::Result<_, _>>()
        .map_err(tls_err)?;
    let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes()).map_err(tls_err)?;
    let mut roots = rustls::RootCertStore::empty();
    for ca in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
        roots.add(ca.map_err(tls_err)?).map_err(tls_err)?;
    }
    let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider())
        .build()
        .map_err(tls_err)?;
    let config = rustls::ServerConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(tls_err)?
        .with_client_cert_verifier(verifier)
        .with_single_cert(certs, key)
        .map_err(tls_err)?;
    Ok(Arc::new(config))
}

/// The peer API's routes.
pub fn router(state: PeerState) -> Router {
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/images/:digest", get(image))
        .with_state(state)
}

async fn health(State(s): State<PeerState>) -> Response {
    let body = serde_json::json!({ "hostId": s.host_id, "generationApplied": (s.generation)() });
    axum::Json(body).into_response()
}

/// `sha256:<64 hex>` or the 64 hex alone.
pub fn valid_digest(d: &str) -> bool {
    let hex = d.strip_prefix("sha256:").unwrap_or(d);
    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn image(State(s): State<PeerState>, UrlPath(digest): UrlPath<String>) -> Response {
    if !valid_digest(&digest) {
        return (StatusCode::BAD_REQUEST, "digest must be sha256:<64 hex>").into_response();
    }
    match s.runtime.save_image(&digest).await {
        Ok(stream) => {
            let headers = [("content-type", "application/x-tar")];
            (headers, Body::from_stream(ReaderStream::new(stream))).into_response()
        }
        Err(e) => (StatusCode::NOT_FOUND, e.to_string()).into_response(),
    }
}

/// Serves the peer API on `listener` until the task is dropped. A connection that fails the TLS
/// handshake (no certificate, or one the CA did not sign) is closed.
pub async fn serve(listener: TcpListener, tls: Arc<rustls::ServerConfig>, state: PeerState) {
    let acceptor = TlsAcceptor::from(tls);
    let app = router(state);
    loop {
        let (tcp, addr) = match listener.accept().await {
            Ok(c) => c,
            Err(e) => {
                note(&format!("peer api accept: {e}"));
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        let acceptor = acceptor.clone();
        let app = app.clone();
        tokio::spawn(async move {
            let Ok(stream) = acceptor.accept(tcp).await else {
                note(&format!("peer api: TLS refused from {addr}"));
                return;
            };
            let service = TowerToHyperService::new(app);
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}
