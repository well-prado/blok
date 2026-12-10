//! Opt-in structured JSON logger (`Loki` / `Promtail` ready) and non-blocking OTLP/HTTP span exporter
//! (`Tempo` / `Jaeger` / `OpenTelemetry Collector` ready).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use blok_domain::Span;
use blok_engine::{Logger, SpanSink};
use serde_json::json;
use tokio::sync::mpsc;

/// Structured NDJSON logger writing one JSON line per event to stderr (Grafana Loki / `CloudWatch` ready).
#[derive(Debug, Clone)]
pub struct JsonLogger {
    service: String,
}

impl JsonLogger {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    fn emit(&self, level: &str, message: &str) {
        let ts_ms = now_unix_ms();
        let line = json!({
            "tsMs": ts_ms,
            "level": level,
            "service": self.service,
            "msg": message,
        });
        eprintln!("{line}");
    }
}

impl Logger for JsonLogger {
    fn info(&self, message: &str) {
        self.emit("info", message);
    }

    fn error(&self, message: &str) {
        self.emit("error", message);
    }
}

/// Non-blocking OTLP/HTTP JSON span sink pushing spans to `<endpoint>/v1/traces` on a background task.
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

fn now_unix_ms() -> u64 {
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
