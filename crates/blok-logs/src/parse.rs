//! Turns request bodies into [`LogLine`]s: NDJSON (BLOK's stderr lines and the BLOK Cloud `http`
//! drain) and OTLP/HTTP JSON logs.

use chrono::DateTime;
use serde_json::{Map, Value};

use crate::Error;
use crate::line::{LogLine, level_of_severity, normalize_level};

/// Keys of an NDJSON line that hold its time, first one found wins.
const TIME_KEYS: [&str; 5] = ["tsMs", "timestamp", "time", "ts", "@timestamp"];
const LEVEL_KEYS: [&str; 4] = ["level", "severity", "lvl", "levelname"];
const MESSAGE_KEYS: [&str; 3] = ["message", "msg", "body"];
const APP_KEYS: [&str; 3] = ["app", "service", "project"];

/// Parses an NDJSON body: one line per log line. A line that is not a JSON object is kept whole
/// as the message of a line with no level; blank lines are skipped.
pub fn parse_ndjson(body: &[u8], now_ns: i64) -> Result<Vec<LogLine>, Error> {
    let text =
        std::str::from_utf8(body).map_err(|_| Error::InvalidBody("body is not UTF-8".into()))?;
    let mut lines = Vec::new();
    for raw in text.lines() {
        let raw = raw.trim_end_matches('\r');
        if raw.trim().is_empty() {
            continue;
        }
        lines.push(parse_ndjson_line(raw, now_ns));
    }
    Ok(lines)
}

/// One NDJSON line.
pub fn parse_ndjson_line(raw: &str, now_ns: i64) -> LogLine {
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(raw) else {
        return LogLine {
            time_ns: now_ns,
            message: raw.to_owned(),
            raw: raw.to_owned(),
            ..LogLine::default()
        };
    };
    let mut line = LogLine {
        time_ns: first_time(&object).unwrap_or(now_ns),
        raw: raw.to_owned(),
        ..LogLine::default()
    };
    for (key, value) in &object {
        let Some(text) = scalar_text(value) else {
            continue;
        };
        assign_ndjson_field(&mut line, key, &text);
    }
    line
}

fn first_time(object: &Map<String, Value>) -> Option<i64> {
    TIME_KEYS
        .iter()
        .find_map(|key| object.get(*key).and_then(|v| time_of(v, *key == "tsMs")))
}

fn assign_ndjson_field(line: &mut LogLine, key: &str, text: &str) {
    if TIME_KEYS.contains(&key) {
        return;
    }
    if LEVEL_KEYS.contains(&key) {
        set_once(&mut line.level, &normalize_level(text));
    } else if MESSAGE_KEYS.contains(&key) {
        set_once(&mut line.message, text);
    } else if APP_KEYS.contains(&key) {
        if line.app.is_empty() {
            text.clone_into(&mut line.app);
        } else {
            line.add_label(key, text);
        }
    } else {
        match key {
            "environment" | "env" => set_once(&mut line.environment, text),
            "replica" | "instance" | "host" | "hostname" => set_once(&mut line.replica, text),
            "source" | "stream" => set_once(&mut line.source, text),
            "trace_id" | "traceId" => set_once(&mut line.trace_id, &text.to_ascii_lowercase()),
            "span_id" | "spanId" => set_once(&mut line.span_id, &text.to_ascii_lowercase()),
            "run_id" | "runId" => set_once(&mut line.run_id, text),
            _ => line.add_label(key, text),
        }
    }
}

fn set_once(slot: &mut String, value: &str) {
    if slot.is_empty() {
        value.clone_into(slot);
    }
}

/// A JSON scalar as text (strings as they are, numbers and booleans as JSON); `None` for null,
/// arrays and objects.
fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// A time in nanoseconds from an RFC 3339 string or a number. A number is read by its size:
/// seconds, milliseconds, microseconds or nanoseconds (`ms` forces milliseconds).
fn time_of(value: &Value, ms: bool) -> Option<i64> {
    match value {
        Value::String(s) => DateTime::parse_from_rfc3339(s)
            .ok()
            .and_then(|t| t.timestamp_nanos_opt())
            .or_else(|| s.parse::<i64>().ok().map(|n| scale_epoch(n, ms))),
        Value::Number(n) => n
            .as_i64()
            .map(|n| scale_epoch(n, ms))
            .or_else(|| n.as_f64().map(|f| float_epoch(f, ms))),
        _ => None,
    }
}

fn scale_epoch(n: i64, ms: bool) -> i64 {
    let abs = n.unsigned_abs();
    let factor: i64 = if ms {
        1_000_000
    } else if abs < 100_000_000_000 {
        1_000_000_000
    } else if abs < 100_000_000_000_000 {
        1_000_000
    } else if abs < 100_000_000_000_000_000 {
        1_000
    } else {
        1
    };
    n.saturating_mul(factor)
}

#[allow(clippy::cast_possible_truncation)]
fn float_epoch(f: f64, ms: bool) -> i64 {
    let scale = if ms || f.abs() >= 1e11 { 1e6 } else { 1e9 };
    (f * scale) as i64
}

/// Parses an OTLP/HTTP JSON logs body (`ExportLogsServiceRequest`).
pub fn parse_otlp_json(body: &[u8], now_ns: i64) -> Result<Vec<LogLine>, Error> {
    let root: Value =
        serde_json::from_slice(body).map_err(|e| Error::InvalidBody(format!("OTLP JSON: {e}")))?;
    let mut lines = Vec::new();
    for resource_logs in array(&root, "resourceLogs") {
        let resource = attributes(resource_logs.get("resource").unwrap_or(&Value::Null));
        for scope_logs in array(resource_logs, "scopeLogs") {
            for record in array(scope_logs, "logRecords") {
                lines.push(otlp_json_record(record, &resource, now_ns));
            }
        }
    }
    Ok(lines)
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The `attributes` list of an OTLP object as `(key, text)` pairs.
fn attributes(value: &Value) -> Vec<(String, String)> {
    array(value, "attributes")
        .iter()
        .filter_map(|kv| {
            let key = kv.get("key")?.as_str()?;
            Some((key.to_owned(), any_value_text(kv.get("value")?)))
        })
        .collect()
}

/// An OTLP JSON `AnyValue` as text: a scalar as itself, an array or map as compact JSON.
fn any_value_text(value: &Value) -> String {
    let Some(object) = value.as_object() else {
        return scalar_text(value).unwrap_or_default();
    };
    for key in [
        "stringValue",
        "intValue",
        "doubleValue",
        "boolValue",
        "bytesValue",
    ] {
        if let Some(v) = object.get(key) {
            return scalar_text(v).unwrap_or_default();
        }
    }
    if let Some(array) = object.get("arrayValue") {
        let items: Vec<Value> = array
            .get("values")
            .and_then(Value::as_array)
            .map(|vs| {
                vs.iter()
                    .map(|v| Value::String(any_value_text(v)))
                    .collect()
            })
            .unwrap_or_default();
        return Value::Array(items).to_string();
    }
    if let Some(map) = object.get("kvlistValue") {
        let pairs: Map<String, Value> =
            attributes(&serde_json::json!({ "attributes": map.get("values") }))
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect();
        return Value::Object(pairs).to_string();
    }
    String::new()
}

fn otlp_json_record(record: &Value, resource: &[(String, String)], now_ns: i64) -> LogLine {
    let nanos = |key: &str| {
        record
            .get(key)
            .and_then(|v| {
                v.as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .or_else(|| v.as_i64())
            })
            .filter(|n| *n > 0)
    };
    let severity_number = record
        .get("severityNumber")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let fields = OtlpFields {
        time_ns: nanos("timeUnixNano")
            .or_else(|| nanos("observedTimeUnixNano"))
            .unwrap_or(now_ns),
        severity_text: record
            .get("severityText")
            .and_then(Value::as_str)
            .unwrap_or(""),
        severity_number,
        body: record.get("body").map(any_value_text).unwrap_or_default(),
        trace_id: record.get("traceId").and_then(Value::as_str).unwrap_or(""),
        span_id: record.get("spanId").and_then(Value::as_str).unwrap_or(""),
    };
    let mut line = otlp_line(&fields, resource, &attributes(record));
    line.raw = record.to_string();
    line
}

/// The fields of one OTLP log record, whichever encoding it came in.
#[derive(Debug)]
pub(crate) struct OtlpFields<'a> {
    pub time_ns: i64,
    pub severity_text: &'a str,
    pub severity_number: i64,
    pub body: String,
    /// Lowercase hex, empty when unset.
    pub trace_id: &'a str,
    pub span_id: &'a str,
}

/// Builds a line from an OTLP record, its resource's attributes and its own attributes.
pub(crate) fn otlp_line(
    fields: &OtlpFields<'_>,
    resource: &[(String, String)],
    record_attributes: &[(String, String)],
) -> LogLine {
    let level = if fields.severity_text.is_empty() {
        level_of_severity(fields.severity_number).to_owned()
    } else {
        normalize_level(fields.severity_text)
    };
    let mut line = LogLine {
        time_ns: fields.time_ns,
        level,
        message: fields.body.clone(),
        trace_id: fields.trace_id.to_ascii_lowercase(),
        span_id: fields.span_id.to_ascii_lowercase(),
        ..LogLine::default()
    };
    for (key, value) in resource.iter().chain(record_attributes) {
        match key.as_str() {
            "service.name" => set_once(&mut line.app, value),
            "deployment.environment" | "deployment.environment.name" => {
                set_once(&mut line.environment, value);
            }
            "service.instance.id" | "host.name" => set_once(&mut line.replica, value),
            "blok.run_id" | "run_id" | "runId" => set_once(&mut line.run_id, value),
            _ => line.add_label(key, value),
        }
    }
    if line.trace_id.chars().all(|c| c == '0') {
        line.trace_id.clear();
    }
    if line.span_id.chars().all(|c| c == '0') {
        line.span_id.clear();
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blok_stderr_line_keeps_its_fields() {
        let raw = r#"{"tsMs":1766300000123,"level":"INFO","service":"shop","msg":"order placed","trace_id":"ABC","run_id":"r1","user":"ana","n":3}"#;
        let line = parse_ndjson_line(raw, 0);
        assert_eq!(line.time_ns, 1_766_300_000_123_000_000);
        assert_eq!(line.level, "info");
        assert_eq!(line.app, "shop");
        assert_eq!(line.message, "order placed");
        assert_eq!(line.trace_id, "abc");
        assert_eq!(line.run_id, "r1");
        assert_eq!(line.labels.get("user").map(String::as_str), Some("ana"));
        assert_eq!(line.labels.get("n").map(String::as_str), Some("3"));
        assert_eq!(line.raw, raw);
    }

    #[test]
    fn a_drain_line_and_plain_text() {
        let raw = r#"{"timestamp":"2026-12-21T10:00:00.5Z","level":"warning","message":"slow","source":"console","replica":"r-1","project":"shop","environment":"prod"}"#;
        let line = parse_ndjson_line(raw, 0);
        assert_eq!(line.time_ns, 1_797_847_200_500_000_000);
        assert_eq!(
            (
                line.level.as_str(),
                line.app.as_str(),
                line.environment.as_str()
            ),
            ("warn", "shop", "prod")
        );
        assert_eq!(
            (line.replica.as_str(), line.source.as_str()),
            ("r-1", "console")
        );
        let plain = parse_ndjson_line("not json at all", 7);
        assert_eq!(
            (plain.time_ns, plain.message.as_str()),
            (7, "not json at all")
        );
    }

    #[test]
    fn epoch_numbers_are_read_by_size() {
        assert_eq!(scale_epoch(1_766_300_000, false), 1_766_300_000_000_000_000);
        assert_eq!(
            scale_epoch(1_766_300_000_000, false),
            1_766_300_000_000_000_000
        );
        assert_eq!(
            scale_epoch(1_766_300_000_000_000, false),
            1_766_300_000_000_000_000
        );
        assert_eq!(
            scale_epoch(1_766_300_000_000_000_000, false),
            1_766_300_000_000_000_000
        );
    }
}
