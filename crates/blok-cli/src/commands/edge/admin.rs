//! `blokctl edge`'s operator endpoint (`listen.admin`): `GET /status` (also at
//! `/__blok/api/edge`, the path Studio reads), `GET /load` (requests per upstream),
//! `POST /reload` (reads the file now: 200 once it is served, 422 with the reason when it is refused)
//! and `GET /health`. `GET /gates`, `GET /gates/held`, `POST /gates/open` and `POST /gates/shut` are
//! how a host's agent puts instances to sleep ([`super::gates`]). It listens on a Unix socket only its owner opens, or on loopback unless
//! `BLOK_EDGE_ADMIN_TOKEN` is set; with a token every request needs `Authorization: Bearer
//! <token>`, as the app's operator endpoints do with `BLOK_METRICS_TOKEN`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
#[cfg(unix)]
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use serde::Deserialize;
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::config::AdminAddr;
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
        .route(
            "/load",
            get(|State(edge): State<Arc<Edge>>| async move { Json(edge.load()) }),
        )
        .route("/reload", post(reload))
        .route("/gates", get(gates))
        .route("/gates/held", get(held))
        .route("/gates/open", post(open))
        .route("/gates/shut", post(shut))
        .route("/health", get(|| async { Json(json!({ "status": "ok" })) }))
        .with_state(edge);
    match token.filter(|t| !t.is_empty()) {
        Some(token) => router.layer(middleware::from_fn_with_state(Arc::new(token), bearer)),
        None => router,
    }
}

async fn reload(State(edge): State<Arc<Edge>>) -> Response {
    match edge.reload_now() {
        Ok(doc) => Json(doc).into_response(),
        Err(why) => {
            let body = json!({ "error": "edge_config_invalid", "message": why });
            (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
        }
    }
}

async fn gates(State(edge): State<Arc<Edge>>) -> Response {
    Json(json!({ "gates": edge.gates.list() })).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeldQuery {
    #[serde(default)]
    wait_ms: u64,
}

/// Answers once a request waits at a gate, or with none after `waitMs` (30 s at most).
async fn held(State(edge): State<Arc<Edge>>, Query(query): Query<HeldQuery>) -> Response {
    let wait = Duration::from_millis(query.wait_ms.min(30_000));
    Json(json!({ "held": edge.gates.held(wait).await })).into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GateOrder {
    listen: SocketAddr,
    /// `/gates/shut` only when no request came for this long.
    #[serde(default)]
    idle_ms: u64,
}

fn no_gate(listen: SocketAddr) -> Response {
    let body = json!({ "error": "gate_not_found", "message": format!("no gate on {listen}") });
    (StatusCode::NOT_FOUND, Json(body)).into_response()
}

async fn open(State(edge): State<Arc<Edge>>, Json(order): Json<GateOrder>) -> Response {
    if edge.gates.open(order.listen) {
        return Json(json!({ "open": true })).into_response();
    }
    no_gate(order.listen)
}

/// 200 once requests are held; 409 with what the gate is doing while it is busy.
async fn shut(State(edge): State<Arc<Edge>>, Json(order): Json<GateOrder>) -> Response {
    let idle = Duration::from_millis(order.idle_ms);
    match edge.gates.shut(order.listen, idle) {
        Some(Ok(())) => Json(json!({ "open": false })).into_response(),
        Some(Err(doc)) => (StatusCode::CONFLICT, Json(doc)).into_response(),
        None => no_gate(order.listen),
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
    addr: &AdminAddr,
    token: Option<String>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<JoinHandle<()>, String> {
    let cannot = |e: std::io::Error| format!("cannot listen on {addr} (admin): {e}");
    let stop = async move {
        let _ = shutdown.wait_for(|stopping| *stopping).await;
    };
    let served = match addr {
        AdminAddr::Tcp(tcp) => {
            check_admin_addr(*tcp, token.as_deref())?;
            // Shared like the other listeners, so the next version of the edge starts beside this one.
            let listener = blok_router::bind_reuseport(*tcp).map_err(cannot)?;
            let app = router(edge, token);
            tokio::spawn(async move {
                let served = axum::serve(listener, app).with_graceful_shutdown(stop);
                if let Err(err) = served.await {
                    eprintln!("[edge] admin endpoint stopped: {err}");
                }
            })
        }
        #[cfg(unix)]
        AdminAddr::Unix(path) => {
            let listener = bind_socket(path).map_err(cannot)?;
            tokio::spawn(serve_socket(listener, router(edge, token), stop))
        }
        #[cfg(not(unix))]
        AdminAddr::Unix(_) => return Err(cannot(std::io::ErrorKind::Unsupported.into())),
    };
    Ok(served)
}

/// Binds beside `path`, closes it to others (`0600`), then renames it in place: nobody can dial it
/// before the mode is set, and the next version of the edge takes the name from this one.
#[cfg(unix)]
fn bind_socket(path: &std::path::Path) -> std::io::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt as _;
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}", std::process::id()));
    let fresh = std::path::PathBuf::from(name);
    let _ = std::fs::remove_file(&fresh);
    let listener = tokio::net::UnixListener::bind(&fresh)?;
    std::fs::set_permissions(&fresh, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&fresh, path)?;
    Ok(listener)
}

/// Serves `app` on a Unix socket until `stop` completes (axum 0.7 only serves TCP).
#[cfg(unix)]
async fn serve_socket(
    listener: tokio::net::UnixListener,
    app: Router,
    stop: impl Future<Output = ()>,
) {
    tokio::pin!(stop);
    loop {
        let accepted = tokio::select! {
            () = &mut stop => return,
            accepted = listener.accept() => accepted,
        };
        let Ok((stream, _)) = accepted else {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            continue;
        };
        let service = TowerToHyperService::new(app.clone());
        tokio::spawn(async move {
            let conn = hyper::server::conn::http1::Builder::new();
            // An error is the caller hanging up: nothing to do for it.
            let _ = conn.serve_connection(TokioIo::new(stream), service).await;
        });
    }
}
