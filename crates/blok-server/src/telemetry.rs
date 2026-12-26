//! Structured JSON logs (`Loki` / `CloudWatch` ready) correlated with the W3C trace context of
//! the request being answered, and the HTTP middleware that captures that context (ADR 0031).

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::Request;
use axum::middleware::Next;
use axum::response::Response;
use blok_domain::Span;
use blok_engine::{Logger, NodeLine, SpanSink};
use serde_json::json;
use tokio::sync::mpsc;

use crate::node_log::json_line;
use crate::trace_context::TraceContext;
pub use crate::trace_context::{incoming_trace, with_trace};

static IN_FLIGHT: AtomicI64 = AtomicI64::new(0);

/// HTTP requests being answered now, across every server in the process.
pub fn requests_in_flight() -> i64 {
    IN_FLIGHT.load(Ordering::Relaxed)
}

struct InFlight;

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Axum middleware: counts the request in flight and keeps its `traceparent` for the logs and
/// traces the run behind it writes (`axum::middleware::from_fn(observe_request)`).
pub async fn observe_request(req: Request, next: Next) -> Response {
    IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
    let _in_flight = InFlight;
    let incoming = req
        .headers()
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .and_then(TraceContext::parse);
    with_trace(incoming, next.run(req)).await
}

/// Structured NDJSON logger writing one JSON line per event to stderr, with the `trace_id` of the
/// request being answered.
#[derive(Clone)]
pub struct JsonLogger {
    service: String,
    tee: Option<LineSink>,
    prints_plain: bool,
}

/// Takes each line [`JsonLogger`] wrote. It must not block: it runs on the request path.
pub type LineSink = Arc<dyn Fn(String) + Send + Sync>;

impl std::fmt::Debug for JsonLogger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JsonLogger")
            .field("service", &self.service)
            .field("tee", &self.tee.is_some())
            .field("prints_plain", &self.prints_plain)
            .finish()
    }
}

impl JsonLogger {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            tee: None,
            prints_plain: false,
        }
    }

    /// Also gives every line to `sink` (the log store of `obs add logging --backend blok`).
    #[must_use]
    pub fn tee(mut self, sink: LineSink) -> Self {
        self.tee = Some(sink);
        self
    }

    /// What a handler prints (`console.log`, `print`) goes to stderr as it is, for a person at a
    /// terminal; the sink still gets it as JSON, with its run.
    #[must_use]
    pub fn prints_plain(mut self, plain: bool) -> Self {
        self.prints_plain = plain;
        self
    }

    fn emit(&self, level: &str, message: &str) {
        let line = self.shape(level, message).to_string();
        eprintln!("{line}");
        self.keep(line);
    }

    fn keep(&self, line: String) {
        if let Some(tee) = &self.tee {
            tee(line);
        }
    }

    fn shape(&self, level: &str, message: &str) -> serde_json::Value {
        let mut line = json!({
            "tsMs": now_unix_ms(),
            "level": level,
            "service": self.service,
            "msg": message,
        });
        if let Some(ctx) = incoming_trace() {
            line["trace_id"] = json!(ctx.trace_id_hex());
        }
        line
    }
}

impl Logger for JsonLogger {
    fn info(&self, message: &str) {
        self.emit("info", message);
    }

    fn error(&self, message: &str) {
        self.emit("error", message);
    }

    fn line(&self, line: NodeLine) -> Option<NodeLine> {
        let is_plain = self.prints_plain && line.printed;
        if is_plain {
            eprintln!("{}", line.message);
        }
        if is_plain && self.tee.is_none() {
            return None;
        }
        let line = json_line(&self.service, now_unix_ms(), line).to_string();
        if !is_plain {
            eprintln!("{line}");
        }
        self.keep(line);
        None
    }
}

/// Legacy OTLP span sink: one trace per span, no run id. Superseded by `crate::otlp::OtlpTraceStore`
/// (a run is one trace); delete once `blokctl serve` wires that one (ADR 0031).
pub struct OtlpSpanSink {
    tx: mpsc::Sender<Span>,
}

impl std::fmt::Debug for OtlpSpanSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OtlpSpanSink").finish_non_exhaustive()
    }
}

static TRACE_SEQ: AtomicU64 = AtomicU64::new(1);

const OTLP_BATCH_SIZE: usize = 64;
const OTLP_FLUSH_MS: u64 = 500;

impl OtlpSpanSink {
    /// Spawns a background exporter batching spans to `{endpoint}/v1/traces` without blocking callers.
    pub fn spawn(service: impl Into<String>, endpoint: impl Into<String>) -> Self {
        let service_name = service.into();
        let traces_url = format!("{}/v1/traces", endpoint.into().trim_end_matches('/'));
        let (tx, mut rx) = mpsc::channel::<Span>(512);

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        tokio::spawn(async move {
            let mut batch = Vec::with_capacity(OTLP_BATCH_SIZE);
            while let Some(first) = rx.recv().await {
                batch.push(first);
                let deadline = tokio::time::Instant::now() + Duration::from_millis(OTLP_FLUSH_MS);
                while batch.len() < OTLP_BATCH_SIZE {
                    match tokio::time::timeout_at(deadline, rx.recv()).await {
                        Ok(Some(next)) => batch.push(next),
                        Ok(None) | Err(_) => break,
                    }
                }
                let payload = build_otlp_batch_payload(&service_name, &batch);
                let _ = client.post(&traces_url).json(&payload).send().await;
                batch.clear();
            }
        });

        Self { tx }
    }
}

impl SpanSink for OtlpSpanSink {
    fn record(&self, span: Span) {
        // Best-effort non-blocking send: telemetry never slows or fails business traffic.
        let _ = self.tx.try_send(span);
    }
}

/// Builds a standards-compliant OTLP/HTTP JSON `ExportTraceServiceRequest` for one `Span`.
pub fn build_otlp_payload(service: &str, span: &Span) -> serde_json::Value {
    build_otlp_batch_payload(service, std::slice::from_ref(span))
}

/// Builds a batched OTLP/HTTP JSON `ExportTraceServiceRequest` for a slice of `Span`s.
pub fn build_otlp_batch_payload(service: &str, spans: &[Span]) -> serde_json::Value {
    let otlp_spans: Vec<serde_json::Value> = spans.iter().map(encode_otlp_span).collect();
    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    { "key": "service.name", "value": { "stringValue": service } },
                    { "key": "blok.engine", "value": { "stringValue": "rust" } }
                ]
            },
            "scopeSpans": [{
                "scope": { "name": "blok.core", "version": "3.0.0" },
                "spans": otlp_spans
            }]
        }]
    })
}

fn encode_otlp_span(span: &Span) -> serde_json::Value {
    let end_ns = now_unix_ns();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let dur_ns = (span.ms.max(0.0) * 1_000_000.0) as u64;
    let start_ns = end_ns.saturating_sub(dur_ns);
    let seq = TRACE_SEQ.fetch_add(1, Ordering::Relaxed);
    let trace_id = format!("{end_ns:016x}{seq:016x}");
    let span_id = format!("{seq:016x}");
    let status_code = if span.ok { 1 } else { 2 };

    json!({
        "traceId": trace_id,
        "spanId": span_id,
        "name": span.id,
        "kind": 1,
        "startTimeUnixNano": start_ns.to_string(),
        "endTimeUnixNano": end_ns.to_string(),
        "attributes": [
            { "key": "blok.unit.kind", "value": { "stringValue": format!("{:?}", span.kind) } },
            { "key": "blok.attempts", "value": { "intValue": span.attempts.to_string() } },
            { "key": "blok.error.code", "value": { "stringValue": span.error.clone().unwrap_or_default() } }
        ],
        "status": { "code": status_code }
    })
}

pub(crate) fn now_unix_ms() -> u64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(dur.as_millis()).unwrap_or(u64::MAX)
}

fn now_unix_ns() -> u64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(dur.as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;
    use axum::routing::get;
    use tower::ServiceExt;

    use super::*;

    const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    #[tokio::test]
    async fn a_request_with_traceparent_logs_its_trace_id() {
        let app = Router::new()
            .route(
                "/x",
                get(|| async {
                    let line = JsonLogger::new("gw").shape("info", "charged");
                    let in_flight = requests_in_flight();
                    format!(
                        "{}|{in_flight}",
                        line["trace_id"].as_str().unwrap_or("none")
                    )
                }),
            )
            .layer(axum::middleware::from_fn(observe_request));
        let call = |header: Option<&str>| {
            let mut req = Request::get("/x");
            if let Some(h) = header {
                req = req.header("traceparent", h);
            }
            app.clone().oneshot(req.body(Body::empty()).unwrap())
        };
        let body = |resp: Response| async {
            let bytes = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
            String::from_utf8(bytes.to_vec()).unwrap()
        };
        let traced = body(call(Some(PARENT)).await.unwrap()).await;
        assert!(
            traced.starts_with("4bf92f3577b34da6a3ce929d0e0e4736|"),
            "{traced}"
        );
        assert!(
            !traced.ends_with("|0"),
            "the request counts itself in flight"
        );
        assert!(body(call(None).await.unwrap()).await.starts_with("none|"));
        assert!(
            body(call(Some("garbage")).await.unwrap())
                .await
                .starts_with("none|")
        );
    }
}
