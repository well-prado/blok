//! `otlp/decode@1`: the body an OpenTelemetry exporter posts (traces, logs or metrics; JSON or
//! protobuf) into one flat record per span, log line or data point, ready to store, and the answer
//! the exporter expects back. An app that takes telemetry of its own users (an observability
//! product, a job runner) reads it with this node; the app's own telemetry needs none.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use blok_otlp::{Encoding, Signal};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};
use crate::stdlib_files::{MAX_ITEMS, content, too_large};

pub const ID: &str = "otlp/decode@1";

/// Input `{signal, contentType, contentBase64}`; output `{encoding, spans, logs, points, answer}`,
/// the lists of the other two signals empty.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Reads what an OpenTelemetry exporter posts (OTLP/HTTP traces, logs or metrics, in JSON or protobuf) into flat records with plain attributes, and gives the answer it expects. Bodies up to 5 MB and 10,000 records.",
            "input": { "type": "object", "additionalProperties": false,
                "required": ["signal", "contentType", "contentBase64"],
                "properties": {
                    "signal": { "type": "string", "enum": ["traces", "logs", "metrics"] },
                    "contentType": { "type": "string", "description": "The request's content-type: application/json or application/x-protobuf." },
                    "contentBase64": { "type": "string", "description": "The body's exact bytes: ${request.rawBase64}." }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["encoding", "spans", "logs", "points", "answer"],
                "properties": {
                    "encoding": { "type": "string", "enum": ["json", "protobuf"] },
                    "spans": { "type": "array", "items": span() },
                    "logs": { "type": "array", "items": log() },
                    "points": { "type": "array", "items": point() },
                    "answer": { "type": "object",
                        "description": "The route's result: an empty OTLP answer in the encoding of the request." }
                } },
            "errors": ["unsupported_media_type", "invalid_request", "invalid_base64", "too_large"],
            "errorMeanings": {
                "unsupported_media_type": "The content type is neither application/json nor application/x-protobuf.",
                "invalid_request": "The body is not an OTLP request of that signal.",
                "invalid_base64": "contentBase64 is not base64.",
                "too_large": "The body is over 5 MB, holds over 10,000 records, or repeats a large resource in too many."
            }
        }),
    )
}

/// The schema of a record of its own `properties`, with the resource and scope each one carries.
fn record(mut properties: Value) -> Value {
    if let Value::Object(properties) = &mut properties {
        properties.insert("attributes".to_owned(), json!({ "type": "object" }));
        properties.insert("resource".to_owned(), json!({ "type": "object" }));
        let scope = closed(
            &json!({ "name": { "type": "string" }, "version": { "type": "string" },
            "attributes": { "type": "object" } }),
        );
        properties.insert("scope".to_owned(), scope);
    }
    closed(&properties)
}

fn closed(properties: &Value) -> Value {
    let required: Vec<&String> = properties
        .as_object()
        .into_iter()
        .flat_map(|p| p.keys())
        .collect();
    json!({ "type": "object", "additionalProperties": false, "required": required, "properties": properties })
}

fn nanos() -> Value {
    json!({ "type": "string", "description": "Unix nanoseconds." })
}

fn id() -> Value {
    json!({ "type": ["string", "null"], "description": "Lowercase hex." })
}

fn span() -> Value {
    let attributes = json!({ "type": "object" });
    let text = json!({ "type": "string" });
    record(json!({
        "traceId": id(), "spanId": id(), "parentSpanId": id(), "traceState": text, "name": text,
        "kind": { "type": "integer", "description": "1 internal, 2 server, 3 client, 4 producer, 5 consumer." },
        "startTimeUnixNano": nanos(), "endTimeUnixNano": nanos(),
        "statusCode": { "type": "integer", "description": "0 unset, 1 ok, 2 error." }, "statusMessage": text,
        "events": { "type": "array",
            "items": closed(&json!({ "name": text, "timeUnixNano": nanos(), "attributes": attributes })) },
        "links": { "type": "array",
            "items": closed(&json!({ "traceId": id(), "spanId": id(), "traceState": text, "attributes": attributes })) }
    }))
}

fn log() -> Value {
    let text = json!({ "type": "string" });
    record(json!({
        "timeUnixNano": nanos(), "observedTimeUnixNano": nanos(),
        "severityNumber": { "type": "integer", "description": "1-4 trace, 5-8 debug, 9-12 info, 13-16 warn, 17-20 error, 21-24 fatal." },
        "severityText": text, "eventName": text, "body": {}, "traceId": id(), "spanId": id()
    }))
}

fn point() -> Value {
    let text = json!({ "type": "string" });
    record(json!({
        "name": text, "description": text, "unit": text,
        "kind": { "type": "string", "enum": ["gauge", "sum", "histogram", "exponential_histogram", "summary"] },
        "temporality": { "type": "integer", "description": "0 none, 1 delta, 2 cumulative." },
        "monotonic": { "type": "boolean" },
        "startTimeUnixNano": nanos(), "timeUnixNano": nanos(),
        "value": { "type": ["number", "null"], "description": "Of a gauge or a sum." },
        "distribution": { "type": ["object", "null"],
            "description": "Of the other kinds: count, sum, min, max, bounds and counts, and quantiles or exponential buckets." }
    }))
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let (signal, list) = match text(input, "signal") {
        "traces" => (Signal::Traces, "spans"),
        "logs" => (Signal::Logs, "logs"),
        _ => (Signal::Metrics, "points"),
    };
    let encoding = Encoding::of_content_type(text(input, "contentType")).ok_or_else(|| {
        let why = "Send OTLP/HTTP as application/json or application/x-protobuf.";
        call.fail("unsupported_media_type", why)
    })?;
    let body = content(input, "contentBase64", call)?;
    let request = blok_otlp::decode(signal, encoding, &body)
        .map_err(|err| call.fail("invalid_request", err.to_string()))?;
    let records =
        blok_otlp::records(signal, &request).map_err(|err| too_large(call, &err.to_string()))?;
    if records.len() > MAX_ITEMS {
        let why = format!("{} records; the most is {MAX_ITEMS}.", records.len());
        return Err(too_large(call, &why));
    }
    let answer = String::from_utf8(blok_otlp::answer(signal, encoding, 0, "")).unwrap_or_default();
    let mut out = json!({
        "encoding": if encoding == Encoding::Json { "json" } else { "protobuf" },
        "spans": [], "logs": [], "points": [],
        "answer": { "$http": {
            "headers": { "content-type": encoding.content_type() }, "rawText": answer } }
    });
    out[list] = records.into_iter().map(Value::Object).collect();
    Ok(out)
}
