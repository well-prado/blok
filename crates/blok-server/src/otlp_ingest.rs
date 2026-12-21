//! OTLP/HTTP trace ingest (CLOUD-15): `POST /v1/traces` (and `/__blok/otlp/v1/traces`) takes
//! the spans of outside (non-BLOK) services and keeps them by trace id next to the runs' own, so
//! Studio draws one tree for a trace that leaves BLOK and comes back.
//!
//! JSON only (`application/json`, gzip allowed); protobuf gets 415, and the exporter is told to
//! send JSON. A body is at most [`MAX_BODY`] once decompressed, a request keeps at most
//! [`MAX_SPANS`] spans and reports the rest as rejected (OTLP partial success), and each span keeps
//! at most [`MAX_ATTRIBUTES`] attributes of at most [`MAX_VALUE`] bytes each.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::post;
use axum::{Json, Router};
use blok_engine::{CODE_EXTERNAL_SPANS_UNSUPPORTED, ExternalSpan, TraceStore};
use serde_json::{Map, Value, json};

/// The paths an exporter posts to: the standard one, and one under `/__blok` that no app route can
/// take (`OTEL_EXPORTER_OTLP_ENDPOINT=https://app/__blok/otlp`).
pub const INGEST_PATH: &str = "/v1/traces";
pub const INGEST_PATH_BLOK: &str = "/__blok/otlp/v1/traces";

/// Largest body taken, after gzip.
pub const MAX_BODY: usize = 4 * 1024 * 1024;
/// Spans kept from one request; the rest are reported rejected.
pub const MAX_SPANS: usize = 1_000;
pub const MAX_ATTRIBUTES: usize = 32;
/// Longest attribute value, service name or span name kept (longer ones are cut).
pub const MAX_VALUE: usize = 1_024;

/// The ingest routes, `mount_standard` adding `/v1/traces` beside the `/__blok` one.
pub fn ingest_router(store: Arc<dyn TraceStore>, mount_standard: bool) -> Router {
    let mut router = Router::new().route(INGEST_PATH_BLOK, post(ingest));
    if mount_standard {
        router = router.route(INGEST_PATH, post(ingest));
    }
    router
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(tower_http::decompression::RequestDecompressionLayer::new())
        .with_state(store)
}

async fn ingest(
    State(store): State<Arc<dyn TraceStore>>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    if !is_json(&headers) {
        let message = "Send OTLP/HTTP JSON (Content-Type: application/json); protobuf is not taken \
                       here: set OTEL_EXPORTER_OTLP_PROTOCOL=http/json.";
        return refuse(StatusCode::UNSUPPORTED_MEDIA_TYPE, message);
    }
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return refuse(StatusCode::BAD_REQUEST, "The body is not JSON.");
    };
    let parsed = parse_request(&request, now_ms());
    if let Err(err) = store.save_external_spans(&parsed.spans).await {
        let status = if err.code == CODE_EXTERNAL_SPANS_UNSUPPORTED {
            StatusCode::NOT_IMPLEMENTED
        } else {
            // OTLP exporters retry a 503.
            StatusCode::SERVICE_UNAVAILABLE
        };
        return refuse(status, &err.message);
    }
    let answer = if parsed.rejected == 0 {
        json!({})
    } else {
        json!({ "partialSuccess": {
            "rejectedSpans": parsed.rejected.to_string(),
            "errorMessage": parsed.why,
        } })
    };
    (StatusCode::OK, Json(answer))
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
}

fn refuse(status: StatusCode, message: &str) -> (StatusCode, Json<Value>) {
    (
        status,
        Json(json!({ "code": status.as_u16(), "message": message })),
    )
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
        let value = attr.get("value").map_or(Value::Null, any_value);
        out.insert(cut(key), value);
    }
    out
}

fn any_value(value: &Value) -> Value {
    let field = |key: &str| value.get(key);
    if let Some(s) = field("stringValue").and_then(Value::as_str) {
        return Value::String(cut(s));
    }
    if let Some(b) = field("boolValue").and_then(Value::as_bool) {
        return Value::Bool(b);
    }
    if let Some(n) = field("intValue") {
        return int(Some(n)).map_or(Value::Null, Value::from);
    }
    if let Some(n) = field("doubleValue").and_then(Value::as_f64) {
        return Value::from(n);
    }
    // Arrays, maps and bytes: kept as their JSON text, cut like a string.
    Value::String(cut(&value.to_string()))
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

    use super::*;

    fn span(trace: &str, id: &str, parent: &str) -> Value {
        json!({
            "traceId": trace, "spanId": id, "parentSpanId": parent, "name": "GET /stock",
            "kind": 2, "startTimeUnixNano": "1700000000000000000", "endTimeUnixNano": 1_700_000_000_500_000_000_u64,
            "status": { "code": 2, "message": "boom" },
            "attributes": [
                { "key": "http.route", "value": { "stringValue": "/stock" } },
                { "key": "http.status_code", "value": { "intValue": "500" } },
                { "key": "retry", "value": { "boolValue": true } }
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
            json!({ "http.route": "/stock", "http.status_code": 500, "retry": true })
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
