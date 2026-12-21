//! `blokctl edge`'s operator endpoint (`listen.admin`): `GET /status` (also at
//! `/__blok/api/edge`, the path Studio reads) and `GET /health`. It listens on loopback unless
//! `BLOK_EDGE_ADMIN_TOKEN` is set; with a token every request needs `Authorization: Bearer
//! <token>`, as the app's operator endpoints do with `BLOK_METRICS_TOKEN`.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::runtime::Edge;

/// The environment variable holding the admin endpoint's bearer token.
pub const ADMIN_TOKEN_ENV: &str = "BLOK_EDGE_ADMIN_TOKEN";

/// Refuses an admin address off loopback when no token guards it.
pub fn check_admin_addr(addr: SocketAddr, token: Option<&str>) -> Result<(), String> {
    if addr.ip().is_loopback() || token.is_some_and(|t| !t.is_empty()) {
        return Ok(());
    }
    Err(format!(
        "listen.admin {addr} is not a loopback address: set {ADMIN_TOKEN_ENV} to guard it, or \
         listen on 127.0.0.1"
    ))
}

/// The admin router: status and health, behind the token when there is one.
pub fn router(edge: Arc<Edge>, token: Option<String>) -> Router {
    let status = |State(edge): State<Arc<Edge>>| async move { Json(edge.status().await) };
    let router = Router::new()
        .route("/status", get(status))
        .route("/__blok/api/edge", get(status))
        .route("/health", get(|| async { Json(json!({ "status": "ok" })) }))
        .with_state(edge);
    match token.filter(|t| !t.is_empty()) {
        Some(token) => router.layer(middleware::from_fn_with_state(Arc::new(token), bearer)),
        None => router,
    }
}

async fn bearer(State(token): State<Arc<String>>, req: Request, next: Next) -> Response {
    let sent = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if bool::from(sent.as_bytes().ct_eq(token.as_bytes())) {
        return next.run(req).await;
    }
    let body = json!({ "error": "unauthorized", "message": format!("Send Authorization: Bearer <{ADMIN_TOKEN_ENV}>.") });
    (StatusCode::UNAUTHORIZED, Json(body)).into_response()
}

/// Serves the admin router on `addr` until `shutdown`.
pub fn spawn_admin(
    edge: Arc<Edge>,
    addr: SocketAddr,
    token: Option<String>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<JoinHandle<()>, String> {
    check_admin_addr(addr, token.as_deref())?;
    // Shared like the other listeners, so the next version of the edge starts beside this one.
    let listener = blok_router::bind_reuseport(addr)
        .map_err(|e| format!("cannot listen on {addr} (admin): {e}"))?;
    let app = router(edge, token);
    Ok(tokio::spawn(async move {
        let stop = async move {
            let _ = shutdown.wait_for(|stopping| *stopping).await;
        };
        if let Err(err) = axum::serve(listener, app)
            .with_graceful_shutdown(stop)
            .await
        {
            eprintln!("[edge] admin endpoint stopped: {err}");
        }
    }))
}
