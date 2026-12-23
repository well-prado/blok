//! `GET /ready` for load balancers (ADR 0031): `200` when every check passes (the database
//! answers, the workers can take a request) and the server is not draining, `503` with what failed
//! otherwise. `GET /health` (`app.rs`) stays the liveness probe: the process answers.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

/// How long one check may take before it counts as failed.
const CHECK_TIMEOUT: Duration = Duration::from_secs(2);

/// One readiness check: `Err` says why the server cannot take traffic.
pub type ReadyCheck = Arc<dyn Fn() -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// The checks `/ready` runs, and the drain flag a graceful shutdown sets first. Clones share both,
/// so a check set after the route is mounted (a reloaded generation's workers) takes effect.
#[derive(Clone, Default)]
pub struct Readiness {
    checks: Arc<Mutex<Vec<(String, ReadyCheck)>>>,
    draining: Arc<AtomicBool>,
}

impl std::fmt::Debug for Readiness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<String> = self.checks().into_iter().map(|(n, _)| n).collect();
        f.debug_struct("Readiness")
            .field("checks", &names)
            .finish_non_exhaustive()
    }
}

impl Readiness {
    /// Adds check `name`, or replaces the one of that name.
    pub fn set(&self, name: impl Into<String>, check: ReadyCheck) {
        let name = name.into();
        let mut checks = self.checks.lock().unwrap_or_else(PoisonError::into_inner);
        checks.retain(|(existing, _)| *existing != name);
        checks.push((name, check));
    }

    fn checks(&self) -> Vec<(String, ReadyCheck)> {
        self.checks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// From now on `/ready` answers `503`, so load balancers stop sending before the drain.
    pub fn drain(&self) {
        self.draining.store(true, Ordering::Release);
    }

    /// Runs every check at once; `true` when all pass and the server is not draining.
    pub async fn evaluate(&self) -> (bool, Value) {
        let checks_now = self.checks();
        let runs = checks_now
            .iter()
            .map(|(_, check)| tokio::time::timeout(CHECK_TIMEOUT, check()));
        let outcomes = futures::future::join_all(runs).await;
        let mut ready = !self.draining.load(Ordering::Acquire);
        let mut checks = Map::new();
        for ((name, _), outcome) in checks_now.iter().zip(outcomes) {
            let verdict = match outcome {
                Ok(Ok(())) => "ok".to_owned(),
                Ok(Err(why)) => why,
                Err(_) => format!("no answer in {} s", CHECK_TIMEOUT.as_secs()),
            };
            ready &= verdict == "ok";
            checks.insert(name.clone(), Value::String(verdict));
        }
        let status = match (ready, self.draining.load(Ordering::Acquire)) {
            (true, _) => "ready",
            (false, true) => "draining",
            (false, false) => "not_ready",
        };
        (ready, json!({ "status": status, "checks": checks }))
    }
}

/// Answers `GET /ready` in front of `router`'s routes: a workflow bound at `/ready` neither
/// collides with it (axum panics on overlapping routes) nor hides it from the load balancer.
pub fn with_ready(router: Router, readiness: Readiness) -> Router {
    crate::around(
        router,
        axum::middleware::from_fn_with_state(readiness, ready_layer),
    )
}

async fn ready_layer(State(readiness): State<Readiness>, req: Request, next: Next) -> Response {
    if req.method() == Method::GET && req.uri().path() == "/ready" {
        return answer(&readiness).await;
    }
    next.run(req).await
}

async fn answer(readiness: &Readiness) -> Response {
    let (ready, body) = readiness.evaluate().await;
    let code = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (code, Json(body)).into_response()
}

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::routing::get;
    use tower::ServiceExt;

    use super::*;

    fn fixed(result: Result<(), String>) -> ReadyCheck {
        Arc::new(move || {
            let result = result.clone();
            Box::pin(async move { result })
        })
    }

    async fn get_ready(readiness: Readiness) -> (StatusCode, Value) {
        // A project route at `/ready` must not collide with the probe or hide it.
        let app = Router::new()
            .route("/ready", get(|| async { "workflow" }))
            .route("/pay", get(|| async { "paid" }));
        let resp = with_ready(app, readiness)
            .oneshot(Request::get("/ready").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let code = resp.status();
        let body = to_bytes(resp.into_body(), 1 << 16).await.unwrap();
        (code, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn ready_only_when_every_check_passes_and_not_draining() {
        let ok = Readiness::default();
        ok.set("database", fixed(Ok(())));
        ok.set("workers", fixed(Err("starting".to_owned())));
        let mounted = ok.clone();
        let (code, body) = get_ready(mounted.clone()).await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["checks"]["workers"], "starting");
        assert_eq!(body["checks"]["database"], "ok");

        ok.set("workers", fixed(Ok(())));
        assert_eq!(get_ready(mounted.clone()).await.0, StatusCode::OK);

        ok.drain();
        let (code, body) = get_ready(mounted).await;
        assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body["status"], "draining");
    }
    #[tokio::test]
    async fn other_routes_and_unknown_paths_pass_through() {
        let app = Router::new().route("/pay", get(|| async { "paid" }));
        let app = with_ready(app, Readiness::default());
        let pay = app
            .clone()
            .oneshot(Request::get("/pay").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(to_bytes(pay.into_body(), 64).await.unwrap(), "paid");
        let missing = app
            .oneshot(Request::get("/nope").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }
}
