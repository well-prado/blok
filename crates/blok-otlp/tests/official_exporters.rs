//! What the official OpenTelemetry JavaScript exporters send (`fixtures/`, written by
//! `fixtures/capture.mjs`), read by this crate: the JSON and the protobuf of the same telemetry
//! must give the same records.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use blok_otlp::{Encoding, Signal, answer, decode, records, samples};
use serde_json::{Value, json};

const FIXTURES: [(Signal, &[u8], &[u8]); 3] = [
    (
        Signal::Traces,
        include_bytes!("fixtures/traces.json"),
        include_bytes!("fixtures/traces.bin"),
    ),
    (
        Signal::Logs,
        include_bytes!("fixtures/logs.json"),
        include_bytes!("fixtures/logs.bin"),
    ),
    (
        Signal::Metrics,
        include_bytes!("fixtures/metrics.json"),
        include_bytes!("fixtures/metrics.bin"),
    ),
];

fn read(signal: Signal) -> Vec<Value> {
    let (_, json, _) = FIXTURES.into_iter().find(|f| f.0 == signal).unwrap();
    let request = decode(signal, Encoding::Json, json).unwrap();
    records(signal, &request)
        .unwrap()
        .into_iter()
        .map(Value::Object)
        .collect()
}

/// `1` and `1.0` are the same number: the exporter's JSON writes a whole double without a point.
fn doubles(value: &mut Value) {
    match value {
        Value::Number(n) => *value = json!(n.as_f64()),
        Value::Array(items) => items.iter_mut().for_each(doubles),
        Value::Object(fields) => fields.values_mut().for_each(doubles),
        _ => {}
    }
}

#[test]
fn both_encodings_give_the_same_records() {
    for (signal, json, protobuf) in FIXTURES {
        let read = |encoding, body: &[u8]| {
            let request = decode(signal, encoding, body).unwrap();
            let mut all = json!(records(signal, &request).unwrap());
            doubles(&mut all);
            all
        };
        let from_json = read(Encoding::Json, json);
        assert_ne!(from_json, json!([]));
        assert_eq!(from_json, read(Encoding::Protobuf, protobuf), "{signal:?}");
    }
}

#[test]
fn a_span_keeps_everything_the_exporter_sent() {
    let spans = read(Signal::Traces);
    assert_eq!(spans.len(), 2);
    let expected = json!({
        "traceId": "4bf92f3577b34da6a3ce929d0e0e4736", "spanId": "00f067aa0ba902b7",
        "parentSpanId": null, "traceState": "", "name": "attempt", "kind": 1,
        "startTimeUnixNano": "1766300000123456789", "endTimeUnixNano": "1766300000623456789",
        "statusCode": 2, "statusMessage": "boom",
        "attributes": { "run.id": "run_1", "attempt": 2, "ratio": 0.5, "cached": true,
            "tags": ["a", "b"], "negative": -3 },
        "events": [{ "name": "exception", "timeUnixNano": "1766300000123456790",
            "attributes": { "exception.message": "boom ção" } }],
        "links": [{ "traceId": "4bf92f3577b34da6a3ce929d0e0e4736", "spanId": "00f067aa0ba902b9",
            "traceState": "", "attributes": { "why": "retry" } }],
        "resource": { "service.name": "tasks", "service.namespace": "shop",
            "service.instance.id": "i-1", "process.pid": 42 },
        "scope": { "name": "trigger-dev", "version": "4.9.10", "attributes": {} }
    });
    assert_eq!(spans[0], expected);
    assert_eq!(spans[1]["parentSpanId"], "00f067aa0ba902b7");
}

#[test]
fn a_log_keeps_its_body_and_a_metric_its_distribution() {
    let logs = read(Signal::Logs);
    assert_eq!(logs[0]["body"], "card declined");
    assert_eq!(logs[0]["severityNumber"], 17);
    assert_eq!(logs[1]["body"], json!({ "order": 7, "items": ["x"] }));
    assert_eq!(logs[1]["traceId"], Value::Null);

    let points = read(Signal::Metrics);
    let kinds: Vec<_> = points.iter().map(|p| p["kind"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        ["sum", "gauge", "histogram", "exponential_histogram"]
    );
    assert_eq!(
        (&points[0]["value"], &points[0]["monotonic"]),
        (&json!(12.0), &json!(true))
    );
    assert_eq!(points[2]["distribution"]["counts"], json!([1, 2, 1]));
    assert_eq!(points[2]["distribution"]["bounds"], json!([5.0, 10.5]));
    let exponential = &points[3]["distribution"]["exponential"];
    assert_eq!(
        exponential["positive"],
        json!({ "offset": -1, "counts": [1, 1] })
    );
}

#[test]
fn metrics_become_prometheus_series() {
    let (signal, _, protobuf) = FIXTURES[2];
    let request = decode(signal, Encoding::Protobuf, protobuf).unwrap();
    let read = samples(&request, 0);
    let names: Vec<_> = read
        .samples
        .iter()
        .map(|s| s.labels["__name__"].as_str())
        .collect();
    assert_eq!(
        names,
        [
            "runs_started_total",
            "memory_used_bytes",
            "run_duration_milliseconds_bucket",
            "run_duration_milliseconds_bucket",
            "run_duration_milliseconds_bucket",
            "run_duration_milliseconds_sum",
            "run_duration_milliseconds_count"
        ]
    );
    assert_eq!(read.samples[0].labels["job"], "shop/tasks");
    assert_eq!(read.samples[0].time_ms, 1_766_300_001_123);
    assert_eq!(read.rejected, 1, "the exponential histogram");
}

#[test]
fn a_body_that_is_no_request_is_refused_and_answers_match_their_encoding() {
    for (signal, ..) in FIXTURES {
        assert!(decode(signal, Encoding::Protobuf, b"\xff\xff\xff").is_err());
        assert!(decode(signal, Encoding::Json, b"{").is_err());
        assert!(decode(signal, Encoding::Json, b"[]").is_err());
        assert_eq!(answer(signal, Encoding::Protobuf, 0, ""), b"");
        assert_eq!(answer(signal, Encoding::Json, 0, ""), b"{}");
    }
    let partial = answer(Signal::Logs, Encoding::Json, 2, "full");
    let partial: Value = serde_json::from_slice(&partial).unwrap();
    let expected =
        json!({ "partialSuccess": { "rejectedLogRecords": "2", "errorMessage": "full" } });
    assert_eq!(partial, expected);
    // Field 1 (partial_success), 8 bytes: rejected = 2, error_message = "full".
    let partial = answer(Signal::Logs, Encoding::Protobuf, 2, "full");
    assert_eq!(partial, b"\x0a\x08\x08\x02\x12\x04full");
}
