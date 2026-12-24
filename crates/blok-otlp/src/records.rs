//! One flat object per span, log line or data point: what an app stores, with the resource and
//! the scope it came from beside it and every attribute as plain JSON.

use serde_json::{Map, Value, json};

use crate::{Signal, list};

/// One span, log line or data point, flattened.
pub type Record = Map<String, Value>;

/// The largest integer a double holds exactly: past it a number is written as text.
const EXACT: i64 = 1 << 53;

/// The most a request may grow to: each record carries a copy of its resource and scope, so a
/// small body with one large resource and many records would fill the memory.
const MAX_COPIED: usize = 32 * 1024 * 1024;

/// A request whose records would copy more than [`MAX_COPIED`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("The records share a resource too large to be copied beside each one: send fewer at once.")]
pub struct TooLarge;

/// Every record of a request in its JSON shape (see [`crate::decode`]), in its order.
///
/// Times stay text of unix nanoseconds, ids are lowercase hex (null when unset), and a value an
/// exporter left out reads as its default.
pub fn records(signal: Signal, request: &Value) -> Result<Vec<Record>, TooLarge> {
    let (resources, scopes, items) = match signal {
        Signal::Traces => ("resourceSpans", "scopeSpans", "spans"),
        Signal::Logs => ("resourceLogs", "scopeLogs", "logRecords"),
        Signal::Metrics => ("resourceMetrics", "scopeMetrics", "metrics"),
    };
    let mut out = Vec::new();
    let mut copied = 0;
    for resource in list(request, resources) {
        let resource_attributes = attributes(resource.get("resource"));
        for scope in list(resource, scopes) {
            let origin = Origin {
                resource: resource_attributes.clone(),
                scope: scope_of(scope.get("scope")),
            };
            let size = origin.size();
            for item in list(scope, items) {
                let found = match signal {
                    Signal::Traces => vec![span(item)],
                    Signal::Logs => vec![log(item)],
                    Signal::Metrics => points(item, MAX_COPIED - copied)?,
                };
                copied += size.saturating_mul(found.len());
                if copied > MAX_COPIED {
                    return Err(TooLarge);
                }
                out.extend(found.into_iter().map(|record| origin.mark(record)));
            }
        }
    }
    Ok(out)
}

/// Where a record comes from.
struct Origin {
    resource: Value,
    scope: Value,
}

impl Origin {
    fn size(&self) -> usize {
        self.resource.to_string().len() + self.scope.to_string().len()
    }

    fn mark(&self, mut record: Record) -> Record {
        record.insert("resource".to_owned(), self.resource.clone());
        record.insert("scope".to_owned(), self.scope.clone());
        record
    }
}

fn scope_of(scope: Option<&Value>) -> Value {
    let scope = scope.unwrap_or(&Value::Null);
    json!({ "name": text(scope, "name"), "version": text(scope, "version"),
        "attributes": attributes(Some(scope)) })
}

fn span(span: &Value) -> Record {
    let status = span.get("status").unwrap_or(&Value::Null);
    let events = list(span, "events").iter().map(|event| {
        json!({ "name": text(event, "name"), "timeUnixNano": nanos(event, "timeUnixNano"),
            "attributes": attributes(Some(event)) })
    });
    let links = list(span, "links").iter().map(|link| {
        json!({ "traceId": id(link, "traceId"), "spanId": id(link, "spanId"),
            "traceState": text(link, "traceState"), "attributes": attributes(Some(link)) })
    });
    object([
        ("traceId", id(span, "traceId")),
        ("spanId", id(span, "spanId")),
        ("parentSpanId", id(span, "parentSpanId")),
        ("traceState", text(span, "traceState")),
        ("name", text(span, "name")),
        ("kind", integer(span, "kind")),
        ("startTimeUnixNano", nanos(span, "startTimeUnixNano")),
        ("endTimeUnixNano", nanos(span, "endTimeUnixNano")),
        ("statusCode", integer(status, "code")),
        ("statusMessage", text(status, "message")),
        ("attributes", attributes(Some(span))),
        ("events", events.collect()),
        ("links", links.collect()),
    ])
}

fn log(log: &Value) -> Record {
    object([
        ("timeUnixNano", nanos(log, "timeUnixNano")),
        ("observedTimeUnixNano", nanos(log, "observedTimeUnixNano")),
        ("severityNumber", integer(log, "severityNumber")),
        ("severityText", text(log, "severityText")),
        ("eventName", text(log, "eventName")),
        ("body", log.get("body").map_or(Value::Null, any_value)),
        ("traceId", id(log, "traceId")),
        ("spanId", id(log, "spanId")),
        ("attributes", attributes(Some(log))),
    ])
}

/// The kinds of metric: the field that holds its points, and its name in a record.
pub(crate) const KINDS: [(&str, &str); 5] = [
    ("gauge", "gauge"),
    ("sum", "sum"),
    ("histogram", "histogram"),
    ("exponentialHistogram", "exponential_histogram"),
    ("summary", "summary"),
];

/// The points of one metric, each with the metric's name, unit and kind, which may take `max`
/// bytes together.
fn points(metric: &Value, max: usize) -> Result<Vec<Record>, TooLarge> {
    let Some((data, kind)) = KINDS
        .iter()
        .find_map(|(field, kind)| Some((metric.get(field)?, *kind)))
    else {
        return Ok(Vec::new());
    };
    let head: usize = ["name", "description", "unit"]
        .iter()
        .filter_map(|key| metric.get(key)?.as_str())
        .map(str::len)
        .sum();
    if head.saturating_mul(list(data, "dataPoints").len()) > max {
        return Err(TooLarge);
    }
    let monotonic = data.get("isMonotonic").and_then(Value::as_bool);
    let point = |point: &Value| {
        object([
            ("name", text(metric, "name")),
            ("description", text(metric, "description")),
            ("unit", text(metric, "unit")),
            ("kind", json!(kind)),
            ("temporality", integer(data, "aggregationTemporality")),
            ("monotonic", json!(monotonic.unwrap_or(false))),
            ("startTimeUnixNano", nanos(point, "startTimeUnixNano")),
            ("timeUnixNano", nanos(point, "timeUnixNano")),
            ("value", number_of(point).map_or(Value::Null, Value::from)),
            ("distribution", distribution(point, kind)),
            ("attributes", attributes(Some(point))),
        ])
    };
    Ok(list(data, "dataPoints").iter().map(point).collect())
}

/// What a histogram or a summary measured; null for a plain number.
fn distribution(point: &Value, kind: &str) -> Value {
    if matches!(kind, "gauge" | "sum") {
        return Value::Null;
    }
    let float = |value: &Value, key: &str| value.get(key).and_then(double);
    let floats = |key: &str| -> Vec<f64> { list(point, key).iter().filter_map(double).collect() };
    let mut out = object([
        ("count", integer(point, "count")),
        ("sum", json!(float(point, "sum"))),
        ("min", json!(float(point, "min"))),
        ("max", json!(float(point, "max"))),
        ("bounds", json!([])),
        ("counts", json!([])),
    ]);
    match kind {
        "histogram" => {
            out.insert("bounds".to_owned(), json!(floats("explicitBounds")));
            out.insert("counts".to_owned(), counts(point));
        }
        "summary" => {
            let quantiles = list(point, "quantileValues").iter().map(|q| {
                json!({ "quantile": float(q, "quantile").unwrap_or_default(), "value": float(q, "value") })
            });
            out.insert("quantiles".to_owned(), quantiles.collect());
        }
        _ => {
            let side = |key: &str| {
                let buckets = point.get(key).unwrap_or(&Value::Null);
                json!({ "offset": integer(buckets, "offset"), "counts": counts(buckets) })
            };
            let exponential = json!({ "scale": integer(point, "scale"),
                "zeroCount": integer(point, "zeroCount"),
                "zeroThreshold": float(point, "zeroThreshold").unwrap_or_default(),
                "positive": side("positive"), "negative": side("negative") });
            out.insert("exponential".to_owned(), exponential);
        }
    }
    Value::Object(out)
}

fn counts(holder: &Value) -> Value {
    let counts = list(holder, "bucketCounts").iter();
    counts.map(|n| whole(int(n).unwrap_or_default())).collect()
}

fn object<const N: usize>(fields: [(&str, Value); N]) -> Record {
    fields
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

fn text(holder: &Value, key: &str) -> Value {
    json!(holder.get(key).and_then(Value::as_str).unwrap_or_default())
}

/// A trace or span id in lowercase hex; null when it is absent, empty or all zeros (OTLP's unset).
fn id(holder: &Value, key: &str) -> Value {
    let id = holder.get(key).and_then(Value::as_str).unwrap_or_default();
    if id.bytes().all(|b| b == b'0') {
        Value::Null
    } else {
        json!(id.to_ascii_lowercase())
    }
}

/// Unix nanoseconds as text: they do not fit a double.
fn nanos(holder: &Value, key: &str) -> Value {
    json!(nanos_of(holder, key).to_string())
}

pub(crate) fn nanos_of(holder: &Value, key: &str) -> u64 {
    match holder.get(key) {
        Some(Value::String(s)) => s.parse().unwrap_or_default(),
        Some(value) => value.as_u64().unwrap_or_default(),
        None => 0,
    }
}

fn integer(holder: &Value, key: &str) -> Value {
    whole(holder.get(key).and_then(int).unwrap_or_default())
}

/// An integer, which OTLP/JSON writes as text or as a number.
pub(crate) fn int(value: &Value) -> Option<i64> {
    match value {
        Value::String(s) => s.parse().ok(),
        other => other.as_i64(),
    }
}

fn whole(number: i64) -> Value {
    if (-EXACT..=EXACT).contains(&number) {
        json!(number)
    } else {
        json!(number.to_string())
    }
}

/// A double; protobuf's JSON writes `NaN` and the infinities as text.
pub(crate) fn double(value: &Value) -> Option<f64> {
    match value {
        Value::String(s) => s.parse().ok(),
        other => other.as_f64(),
    }
}

/// A plain number of a gauge or a sum.
pub(crate) fn number_of(point: &Value) -> Option<f64> {
    if let Some(value) = point.get("asDouble") {
        return double(value);
    }
    #[allow(clippy::cast_precision_loss)] // a metric's value is a double everywhere it is read
    point.get("asInt").and_then(int).map(|n| n as f64)
}

/// The `attributes` of a resource, scope or record as one plain object; the last of a repeated
/// key stays.
pub(crate) fn attributes(holder: Option<&Value>) -> Value {
    holder.map_or_else(|| json!({}), |holder| pairs(list(holder, "attributes")))
}

fn pairs(list: &[Value]) -> Value {
    let pair = |pair: &Value| {
        let key = pair.get("key")?.as_str()?.to_owned();
        Some((key, pair.get("value").map_or(Value::Null, any_value)))
    };
    Value::Object(list.iter().filter_map(pair).collect())
}

/// An OTLP `AnyValue` as plain JSON. An integer a double cannot hold stays text, and bytes stay
/// base64.
pub fn any_value(value: &Value) -> Value {
    let Some((kind, inner)) = value.as_object().and_then(|fields| fields.iter().next()) else {
        return Value::Null;
    };
    match kind.as_str() {
        "intValue" => int(inner).map_or(Value::Null, whole),
        "arrayValue" => list(inner, "values").iter().map(any_value).collect(),
        "kvlistValue" => pairs(list(inner, "values")),
        _ => inner.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_become_plain_json() {
        let cases = [
            (json!({ "stringValue": "a" }), json!("a")),
            (json!({ "boolValue": false }), json!(false)),
            (json!({ "intValue": "-7" }), json!(-7)),
            (json!({ "intValue": 7 }), json!(7)),
            (
                json!({ "intValue": "9007199254740993" }),
                json!("9007199254740993"),
            ),
            (json!({ "doubleValue": 0.5 }), json!(0.5)),
            (json!({ "bytesValue": "AQI=" }), json!("AQI=")),
            (
                json!({ "arrayValue": { "values": [{ "intValue": "1" }, {}] } }),
                json!([1, null]),
            ),
            (
                json!({ "kvlistValue": { "values": [{ "key": "k", "value": { "boolValue": true } }] } }),
                json!({ "k": true }),
            ),
            (json!({ "arrayValue": {} }), json!([])),
            (json!({}), Value::Null),
            (Value::Null, Value::Null),
        ];
        for (otlp, plain) in cases {
            assert_eq!(any_value(&otlp), plain, "{otlp}");
        }
    }

    #[test]
    fn a_sparse_record_reads_as_defaults_and_unset_ids_as_null() {
        let request = json!({ "resourceSpans": [{ "scopeSpans": [{ "spans": [
            { "traceId": "ABCD", "spanId": "", "parentSpanId": "0000000000000000" }
        ] }] }] });
        let records = records(Signal::Traces, &request).unwrap_or_default();
        assert_eq!(records.len(), 1);
        let span = &records[0];
        assert_eq!(span["traceId"], "abcd");
        assert_eq!(
            (&span["spanId"], &span["parentSpanId"]),
            (&Value::Null, &Value::Null)
        );
        assert_eq!(
            (&span["startTimeUnixNano"], &span["kind"]),
            (&json!("0"), &json!(0))
        );
        assert_eq!(span["resource"], json!({}));
    }

    #[test]
    fn a_large_resource_beside_many_records_is_refused() {
        let large = json!({ "attributes": [
            { "key": "k", "value": { "stringValue": "x".repeat(1024 * 1024) } }] });
        let logs = |n: usize| {
            json!({ "resourceLogs": [{ "resource": large,
                "scopeLogs": [{ "logRecords": vec![json!({}); n] }] }] })
        };
        assert_eq!(records(Signal::Logs, &logs(3)).map(|r| r.len()), Ok(3));
        assert_eq!(records(Signal::Logs, &logs(40)), Err(TooLarge));
    }
}
