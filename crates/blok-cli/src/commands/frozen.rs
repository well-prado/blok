//! `serve` on a host that freezes it while it is idle and restores it when work arrives
//! (BLOK-241, ADR 0057). The beat that notices a restore always runs; the routes that prepare a
//! freeze exist only with `BLOK_FREEZE_TOKEN`, the bearer token of the host:
//!
//! - `POST /__blok/freeze`: `200 {"frozen": true, "nextAt", "nextCronAt"}` once nothing is under way
//!   and the database connections are closed (when a run or a job next falls due, and the next tick
//!   of a cron this process fires; null when there is none), or `409 {"frozen": false, "busy"}`, changing nothing.
//! - `POST /__blok/thaw`: ends it. Any request but `GET /health` does too, and so does a freeze
//!   that did not come within [`FREEZE_WITHIN`].

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use blok_domain::next_run;
use blok_engine::{BEAT_EVERY, TraceStore, Work, freeze};
use blok_server::operator::Secret;
use blok_store_sql::{SqlStore, close_idle_external};
use blok_triggers::cron::CronJob;
use chrono::{DateTime, Utc};
use http_body::{Frame, SizeHint};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use crate::commands::wake::hint_body;

/// How long a freeze waits for work under way (a poll, a request's last bytes) to end.
const QUIET_WITHIN: Duration = Duration::from_secs(2);
/// How long the host has to freeze the process it prepared: past it, the process works again.
const FREEZE_WITHIN: Duration = Duration::from_secs(15);
const RETRY_EVERY: Duration = Duration::from_millis(20);

/// What the freeze routes work on.
#[derive(Clone)]
struct Host {
    /// `BLOK_FREEZE_TOKEN`; without it the routes do not exist.
    token: Option<Secret>,
    sql: Arc<SqlStore>,
    trace: Arc<dyn TraceStore>,
    /// The crons this process fires, which a frozen one would miss.
    crons: Arc<[CronJob]>,
}

/// Starts the beat, and counts every request of `router` as work under way.
pub(crate) fn mount(
    router: Router,
    sql: &Arc<SqlStore>,
    trace: &Arc<dyn TraceStore>,
    crons: Vec<CronJob>,
) -> Router {
    tokio::spawn(async {
        loop {
            freeze().beat();
            tokio::time::sleep(BEAT_EVERY).await;
        }
    });
    let token = std::env::var("BLOK_FREEZE_TOKEN").ok();
    let host = Host {
        token: token.filter(|t| !t.trim().is_empty()).map(Secret),
        sql: Arc::clone(sql),
        trace: Arc::clone(trace),
        crons: crons.into(),
    };
    let gated = blok_server::around(router, axum::middleware::from_fn_with_state(host, gate));
    super::dev::named_deploy(gated)
}

async fn gate(State(host): State<Host>, req: Request, next: Next) -> Response {
    // The liveness probe: it uses nothing a freeze closes, and must not end one.
    if req.method() == Method::GET && req.uri().path() == "/health" {
        return next.run(req).await;
    }
    if let Some(token) = &host.token
        && req.method() == Method::POST
    {
        let prepares = req.uri().path() == "/__blok/freeze";
        if prepares || req.uri().path() == "/__blok/thaw" {
            return match (holds(token, req.headers()), prepares) {
                (false, _) => StatusCode::UNAUTHORIZED.into_response(),
                (true, true) => prepare(&host).await,
                (true, false) => {
                    freeze().thaw();
                    Json(json!({ "frozen": false })).into_response()
                }
            };
        }
    }
    let work = freeze().work();
    let (parts, body) = next.run(req).await.into_parts();
    Response::from_parts(parts, Body::new(Counted { body, _work: work }))
}

pub(crate) fn holds(token: &Secret, headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|given| bool::from(given.trim().as_bytes().ct_eq(token.0.as_bytes())))
}

async fn prepare(host: &Host) -> Response {
    let next_at = match host.sql.next_wake_ms().await {
        Ok(at) => hint_body(at)["next_at"].take(),
        Err(err) => return busy(&json!({ "database": err.message })),
    };
    if let Err(err) = host.trace.flush().await {
        return busy(&json!({ "database": err.message }));
    }
    if let Err(work) = quiet().await {
        return busy(&json!({ "work": work }));
    }
    let thaws = freeze().phase().thaws;
    if let Err(connections) = disconnect(&host.sql).await {
        freeze().thaw();
        return busy(&json!({ "connections": connections }));
    }
    let phase = freeze().phase();
    if !phase.frozen || phase.thaws != thaws {
        return busy(&json!({ "work": 1 }));
    }
    tokio::spawn(async move {
        tokio::time::sleep(FREEZE_WITHIN).await;
        if freeze().phase().thaws == thaws {
            freeze().thaw();
        }
    });
    // The host's own connection must not stay in the snapshot either.
    let close = [(header::CONNECTION, "close")];
    let next_cron_at = hint_body(next_cron_ms(&host.crons, Utc::now()))["next_at"].take();
    let body = json!({ "frozen": true, "nextAt": next_at, "nextCronAt": next_cron_at });
    (close, Json(body)).into_response()
}

/// The first tick of `crons` after `now`.
pub(crate) fn next_cron_ms(crons: &[CronJob], now: DateTime<Utc>) -> Option<u64> {
    let next = crons
        .iter()
        .filter_map(|job| next_run(&job.schedule, now, job.timezone.name()).ok())
        .min()?;
    u64::try_from(next.timestamp_millis()).ok()
}

/// Prepares the freeze once nothing is under way, or answers how much still is.
async fn quiet() -> Result<(), usize> {
    let deadline = tokio::time::Instant::now() + QUIET_WITHIN;
    loop {
        match freeze().try_freeze(0) {
            Err(work) if tokio::time::Instant::now() >= deadline => return Err(work),
            Err(_) => tokio::time::sleep(RETRY_EVERY).await,
            Ok(()) => return Ok(()),
        }
    }
}

/// Closes every database connection, or answers how many stay open.
async fn disconnect(sql: &SqlStore) -> Result<(), usize> {
    let deadline = tokio::time::Instant::now() + QUIET_WITHIN;
    loop {
        let open =
            sql.close_idle().await + close_idle_external().await + freeze().open_connections();
        if open == 0 {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(open);
        }
        tokio::time::sleep(RETRY_EVERY).await;
    }
}

fn busy(what: &Value) -> Response {
    let body = json!({ "frozen": false, "busy": what });
    (StatusCode::CONFLICT, Json(body)).into_response()
}

/// A response body that counts as work under way until its last byte is sent (an SSE stream, a
/// download).
struct Counted {
    body: Body,
    _work: Work<'static>,
}

impl HttpBody for Counted {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}
