//! OTLP/HTTP ingest (CLOUD-15, BLOK-275): `POST /v1/traces`, `/v1/logs` and `/v1/metrics` (and the
//! same under `/__blok/otlp`) take the telemetry of outside (non-BLOK) services. Spans are kept by
//! trace id next to the runs' own, so Studio draws one tree for a trace that leaves BLOK and comes
//! back; log lines and metrics go to the stores the app keeps (`blokctl obs add logging|metrics
//! --backend blok`), beside its own.
//!
//! JSON and protobuf, gzip allowed, answered in the encoding of the request. A body is at most
//! [`MAX_BODY`] once decompressed; a request keeps at most [`MAX_SPANS`] spans, each with at most
//! [`MAX_ATTRIBUTES`] attributes of at most [`MAX_VALUE`] bytes; what is not kept is reported as
//! rejected (OTLP partial success).

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use blok_engine::{CODE_EXTERNAL_SPANS_UNSUPPORTED, ExternalSpan, TraceStore};
use blok_otlp::{Encoding, Signal, answer, any_value, decode};
use serde_json::{Map, Value};

use crate::studio_api::observability::{Backends, LogsBackend, MetricsBackend};

/// The signals and the paths exporters post them to. Each is also under [`BLOK_PREFIX`].
pub const PATHS: [(Signal, &str); 3] = [
    (Signal::Traces, "/v1/traces"),
    (Signal::Logs, "/v1/logs"),
    (Signal::Metrics, "/v1/metrics"),
];
/// Where no app route can be (`OTEL_EXPORTER_OTLP_ENDPOINT=https://app/__blok/otlp`).
pub const BLOK_PREFIX: &str = "/__blok/otlp";

/// Largest body taken, after gzip.
pub const MAX_BODY: usize = 4 * 1024 * 1024;
/// Spans kept from one request; the rest are reported rejected.
pub const MAX_SPANS: usize = 1_000;
pub const MAX_ATTRIBUTES: usize = 32;
/// Longest attribute value, service name or span name kept (longer ones are cut).
pub const MAX_VALUE: usize = 1_024;

/// Where each signal is kept; one with no store is refused.
#[derive(Clone)]
pub struct Sinks {
    traces: Arc<dyn TraceStore>,
    logs: Option<Arc<dyn LogsBackend>>,
    metrics: Option<Arc<dyn MetricsBackend>>,
}

impl std::fmt::Debug for Sinks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sinks")
            .field("logs", &self.logs.is_some())
            .field("metrics", &self.metrics.is_some())
            .finish_non_exhaustive()
    }
}

impl Sinks {
    pub fn new(traces: Arc<dyn TraceStore>, backends: &Backends) -> Self {
        Self {
            traces,
            logs: backends.logs.clone(),
            metrics: backends.metrics.clone(),
        }
    }

    fn keeps(&self, signal: Signal) -> bool {
        match signal {
            Signal::Traces => true,
            Signal::Logs => self.logs.is_some(),
            Signal::Metrics => self.metrics.is_some(),
        }
    }
}

/// The ingest routes. A signal's standard path is mounted beside its `/__blok` one when the signal
/// has a store and `standard` says no app route takes that path.
pub fn ingest_router(sinks: &Sinks, standard: impl Fn(&str) -> bool) -> Router {
    let mut router = Router::new();
    for (signal, path) in PATHS {
        let take = move |State(sinks): State<Sinks>, headers: HeaderMap, body: Bytes| async move {
            ingest(signal, &sinks, &headers, &body).await
        };
        router = router.route(&format!("{BLOK_PREFIX}{path}"), post(take));
        if sinks.keeps(signal) && standard(path) {
            router = router.route(path, post(take));
        }
    }
    router
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(tower_http::decompression::RequestDecompressionLayer::new())
        .with_state(sinks.clone())
}

/// What a store did with a request: how many items it did not keep, and why.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Taken {
    pub rejected: u64,
    pub why: String,
}

/// Why a request was not taken at all, as a status and a message.
type Refusal = (StatusCode, String);

async fn ingest(signal: Signal, sinks: &Sinks, headers: &HeaderMap, body: &[u8]) -> Response {
    let kind = headers.get(header::CONTENT_TYPE);
    let kind = kind.and_then(|v| v.to_str().ok()).unwrap_or_default();
    let Some(encoding) = Encoding::of_content_type(kind) else {
        let message = "Send OTLP/HTTP as application/json or application/x-protobuf.";
        let status = StatusCode::UNSUPPORTED_MEDIA_TYPE;
        return refuse(Encoding::Json, status, message);
    };
    let kept = match decode(signal, encoding, body) {
        Ok(request) => keep(signal, sinks, request).await,
        Err(err) => Err((StatusCode::BAD_REQUEST, err.to_string())),
    };
    match kept {
        Ok(taken) => {
            let body = answer(signal, encoding, taken.rejected, &taken.why);
            ([(header::CONTENT_TYPE, encoding.content_type())], body).into_response()
        }
        Err((status, message)) => refuse(encoding, status, &message),
    }
}

async fn keep(signal: Signal, sinks: &Sinks, request: Value) -> Result<Taken, Refusal> {
    match signal {
        Signal::Traces => keep_spans(sinks, &request).await,
        Signal::Logs => {
            let store = sinks.logs.clone().ok_or_else(|| no_store("logging"))?;
            blocking(move || store.ingest_otlp(&request)).await
        }
        Signal::Metrics => {
            let store = sinks.metrics.clone().ok_or_else(|| no_store("metrics"))?;
            blocking(move || store.ingest_otlp(&request)).await
        }
    }
}

/// Exporters give a 501 up and retry a 503.
fn no_store(module: &str) -> Refusal {
    let message = format!("This app keeps none: run `blokctl obs add {module} --backend blok`.");
    (StatusCode::NOT_IMPLEMENTED, message)
}

/// The stores write files: their calls run on the blocking pool.
async fn blocking(
    keep: impl FnOnce() -> Result<Taken, String> + Send + 'static,
) -> Result<Taken, Refusal> {
    let kept = tokio::task::spawn_blocking(keep).await;
    kept.unwrap_or_else(|err| Err(err.to_string()))
        .map_err(|why| (StatusCode::SERVICE_UNAVAILABLE, why))
}

async fn keep_spans(sinks: &Sinks, request: &Value) -> Result<Taken, Refusal> {
    let parsed = parse_request(request, now_ms());
    if let Err(err) = sinks.traces.save_external_spans(&parsed.spans).await {
        let status = if err.code == CODE_EXTERNAL_SPANS_UNSUPPORTED {
            StatusCode::NOT_IMPLEMENTED
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        };
        return Err((status, err.message));
    }
    Ok(Taken {
        rejected: parsed.rejected,
        why: parsed.why,
    })
}

/// An error as OTLP wants it: a `google.rpc.Status` in the encoding of the request.
fn refuse(encoding: Encoding, status: StatusCode, message: &str) -> Response {
    let body = blok_otlp::error(encoding, status.as_u16(), message);
    let kind = [(header::CONTENT_TYPE, encoding.content_type())];
    (status, kind, body).into_response()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// What one request gave: the spans kept and how many were refused, with why.
#[derive(Debug, Default)]
pub struct Parsed {
    pub spans: Vec<ExternalSpan>,
    pub rejected: u64,
    pub why: String,
}

impl Parsed {
    fn reject(&mut self, why: &str) {
        self.rejected += 1;
        if self.why.is_empty() {
            why.clone_into(&mut self.why);
        }
    }
}

/// The spans of an `ExportTraceServiceRequest` in OTLP/HTTP JSON.
pub fn parse_request(request: &Value, received_at_ms: u64) -> Parsed {
    let mut parsed = Parsed::default();
    for resource in list(request, "resourceSpans") {
        let service = resource
            .get("resource")
            .map(|r| attributes(r, usize::MAX))
            .and_then(|attrs| attrs.get("service.name").and_then(Value::as_str).map(cut))
            .unwrap_or_else(|| "unknown_service".to_owned());
        // `instrumentationLibrarySpans`: what exporters before OTLP 0.15 sent.
        let scopes =
            list(resource, "scopeSpans").chain(list(resource, "instrumentationLibrarySpans"));
        for scope in scopes {
            for span in list(scope, "spans") {
                if parsed.spans.len() >= MAX_SPANS {
                    parsed.reject("Too many spans in one request; send smaller batches.");
                    continue;
                }
                match parse_span(span, &service, received_at_ms) {
                    Some(span) => parsed.spans.push(span),
                    None => parsed.reject("A span had no valid traceId or spanId."),
                }
            }
        }
    }
    parsed
}

fn list<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn parse_span(span: &Value, service: &str, received_at_ms: u64) -> Option<ExternalSpan> {
    let id = |key: &str, len: usize| hex_id(span.get(key)?.as_str()?, len);
    let status = span.get("status");
    Some(ExternalSpan {
        trace_id: id("traceId", 32)?,
        span_id: id("spanId", 16)?,
        parent_span_id: id("parentSpanId", 16),
        service: service.to_owned(),
        name: cut(span.get("name").and_then(Value::as_str).unwrap_or_default()),
        kind: small(span.get("kind")),
        start_unix_nano: nanos(span.get("startTimeUnixNano")),
        end_unix_nano: nanos(span.get("endTimeUnixNano")),
        status_code: small(status.and_then(|s| s.get("code"))),
        status_message: status
            .and_then(|s| s.get("message"))
            .and_then(Value::as_str)
            .filter(|m| !m.is_empty())
            .map(cut),
        attributes: attributes(span, MAX_ATTRIBUTES),
        received_at_ms,
    })
}

/// A W3C id as lowercase hex of `len` digits, not all zero (OTLP/HTTP JSON sends hex, not base64).
fn hex_id(raw: &str, len: usize) -> Option<String> {
    let id = raw.trim().to_ascii_lowercase();
    let ok = id.len() == len
        && id.bytes().all(|b| b.is_ascii_hexdigit())
        && id.bytes().any(|b| b != b'0');
    ok.then_some(id)
}

/// A number OTLP JSON may send as a string (int64) or a number.
fn int(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_u64(),
        _ => None,
    }
}

fn nanos(value: Option<&Value>) -> u64 {
    int(value).unwrap_or_default()
}

/// Span kinds and status codes; an enum name (`SPAN_KIND_SERVER`) is taken too.
fn small(value: Option<&Value>) -> u8 {
    if let Some(Value::String(name)) = value {
        let names = [
            ("SPAN_KIND_INTERNAL", 1),
            ("SPAN_KIND_SERVER", 2),
            ("SPAN_KIND_CLIENT", 3),
            ("SPAN_KIND_PRODUCER", 4),
            ("SPAN_KIND_CONSUMER", 5),
            ("STATUS_CODE_OK", 1),
            ("STATUS_CODE_ERROR", 2),
        ];
        if let Some((_, n)) = names.iter().find(|(n, _)| n == name) {
            return *n;
        }
    }
    int(value)
        .and_then(|n| u8::try_from(n).ok())
        .unwrap_or_default()
}

/// `attributes: [{key, value: {stringValue|intValue|...}}]` as `key: value`, at most `max`.
fn attributes(holder: &Value, max: usize) -> Map<String, Value> {
    let mut out = Map::new();
    for attr in list(holder, "attributes").take(max) {
        let Some(key) = attr.get("key").and_then(Value::as_str) else {
            continue;
        };
        let value = attr.get("value").map_or(Value::Null, short);
        out.insert(cut(key), value);
    }
    out
}

/// An attribute's value: arrays and maps stay as their JSON text, cut like a string.
fn short(value: &Value) -> Value {
    match any_value(value) {
        Value::String(s) => Value::String(cut(&s)),
        list @ (Value::Array(_) | Value::Object(_)) => Value::String(cut(&list.to_string())),
        scalar => scalar,
    }
}

/// `raw` cut to at most [`MAX_VALUE`] bytes, on a character boundary.
fn cut(raw: &str) -> String {
    if raw.len() <= MAX_VALUE {
        return raw.to_owned();
    }
    let mut end = MAX_VALUE;
    while !raw.is_char_boundary(end) {
        end -= 1;
    }
    raw[..end].to_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    fn span(trace: &str, id: &str, parent: &str) -> Value {
        json!({
            "traceId": trace, "spanId": id, "parentSpanId": parent, "name": "GET /stock",
            "kind": 2, "startTimeUnixNano": "1700000000000000000", "endTimeUnixNano": 1_700_000_000_500_000_000_u64,
            "status": { "code": 2, "message": "boom" },
            "attributes": [
                { "key": "http.route", "value": { "stringValue": "/stock" } },
                { "key": "http.status_code", "value": { "intValue": "500" } },
                { "key": "retry", "value": { "boolValue": true } },
                { "key": "delta", "value": { "intValue": "-3" } },
                { "key": "tags", "value": { "arrayValue": { "values": [{ "stringValue": "a" }] } } }
            ]
        })
    }

    #[test]
    fn reads_service_ids_times_status_and_attributes() {
        let request = json!({ "resourceSpans": [{
            "resource": { "attributes": [{ "key": "service.name", "value": { "stringValue": "inventory" } }] },
            "scopeSpans": [{ "spans": [
                span("4BF92F3577B34DA6A3CE929D0E0E4736", "00f067aa0ba902b7", ""),
                span("4bf92f3577b34da6a3ce929d0e0e4736", "0000000000000000", ""),
                span("4bf92f35", "00f067aa0ba902b8", "")
            ] }]
        }] });
        let parsed = parse_request(&request, 7);
        assert_eq!((parsed.spans.len(), parsed.rejected), (1, 2));
        let got = &parsed.spans[0];
        assert_eq!(got.trace_id, "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(got.parent_span_id, None);
        assert_eq!(got.service, "inventory");
        assert_eq!((got.kind, got.status_code), (2, 2));
        assert_eq!(got.status_message.as_deref(), Some("boom"));
        assert_eq!(got.end_unix_nano - got.start_unix_nano, 500_000_000);
        assert_eq!(
            Value::Object(got.attributes.clone()),
            json!({ "http.route": "/stock", "http.status_code": 500, "retry": true, "delta": -3,
                "tags": "[\"a\"]" })
        );
        assert_eq!(got.received_at_ms, 7);
    }

    #[test]
    fn keeps_at_most_max_spans_and_cuts_long_values() {
        let long = "é".repeat(MAX_VALUE);
        let spans: Vec<Value> = (0..MAX_SPANS + 5)
            .map(|n| {
                let mut s = span(
                    "4bf92f3577b34da6a3ce929d0e0e4736",
                    &format!("{:016x}", n + 1),
                    "00f067aa0ba902b7",
                );
                s["name"] = json!(long);
                s
            })
            .collect();
        let request = json!({ "resourceSpans": [{ "scopeSpans": [{ "spans": spans }] }] });
        let parsed = parse_request(&request, 1);
        assert_eq!((parsed.spans.len(), parsed.rejected), (MAX_SPANS, 5));
        assert_eq!(parsed.spans[0].service, "unknown_service");
        assert_eq!(
            parsed.spans[0].parent_span_id.as_deref(),
            Some("00f067aa0ba902b7")
        );
        assert!(parsed.spans[0].name.len() <= MAX_VALUE);
        assert!(parsed.why.contains("Too many spans"));
    }
}
