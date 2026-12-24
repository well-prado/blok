//! OTLP metrics as Prometheus series, named as Prometheus' own OTLP receiver names them: the unit
//! as a suffix, `_total` on a counter, `_bucket`/`_sum`/`_count` for a histogram, and `job` and
//! `instance` from the service's name and instance.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::list;
use crate::records::{KINDS, attributes, double, int, nanos_of, number_of};

/// One value of one series.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// The series' labels, its name under `__name__`.
    pub labels: BTreeMap<String, String>,
    pub time_ms: i64,
    pub value: f64,
}

/// The samples of a request, and the points Prometheus has no series for.
#[derive(Debug, Default)]
pub struct Samples {
    pub samples: Vec<Sample>,
    pub rejected: u64,
    /// Why the first of them was refused.
    pub why: String,
}

impl Samples {
    fn reject(&mut self, points: usize, why: &str) {
        self.rejected += u64::try_from(points).unwrap_or(u64::MAX);
        if self.why.is_empty() && points > 0 {
            why.clone_into(&mut self.why);
        }
    }
}

/// The most samples of one request: a histogram point is one per bucket, each with the labels.
const MAX_SAMPLES: usize = 20_000;
const MAX_LABELS: usize = 32;
/// The longest name or value of a label; longer ones are cut.
const MAX_TEXT: usize = 1_024;

const FULL: &str = "Too many series in one request; send smaller batches.";
const DELTA: &str = "Send cumulative metrics (the exporter's default): a delta has no series here.";
const EXPONENTIAL: &str = "Send histograms with explicit buckets: exponential ones are not kept.";

/// Reads a metrics request in its JSON shape (see [`crate::decode`]). A point with no time gets
/// `now_ms`.
pub fn samples(request: &Value, now_ms: i64) -> Samples {
    let mut out = Samples::default();
    for resource in list(request, "resourceMetrics") {
        let target = target(resource.get("resource"));
        for scope in list(resource, "scopeMetrics") {
            for metric in list(scope, "metrics") {
                read_metric(metric, &target, now_ms, &mut out);
            }
        }
    }
    out
}

/// `job` and `instance`, as Prometheus reads them from a resource.
fn target(resource: Option<&Value>) -> BTreeMap<String, String> {
    let attributes = attributes(resource);
    let get = |key: &str| attributes.get(key).map(plain).filter(|v| !v.is_empty());
    let mut labels = BTreeMap::new();
    if let Some(name) = get("service.name") {
        let job =
            get("service.namespace").map_or_else(|| name.clone(), |ns| format!("{ns}/{name}"));
        labels.insert("job".to_owned(), job);
    }
    if let Some(instance) = get("service.instance.id") {
        labels.insert("instance".to_owned(), instance);
    }
    labels
}

fn read_metric(metric: &Value, target: &BTreeMap<String, String>, now_ms: i64, out: &mut Samples) {
    let found = KINDS
        .iter()
        .find_map(|(field, kind)| Some((metric.get(field)?, *kind)));
    let Some((data, kind)) = found else {
        return;
    };
    let points = list(data, "dataPoints");
    if kind == "exponential_histogram" {
        return out.reject(points.len(), EXPONENTIAL);
    }
    // 1 is delta, 2 cumulative; a gauge and a summary say neither.
    let temporality = data.get("aggregationTemporality").and_then(int);
    if matches!(kind, "sum" | "histogram") && temporality != Some(2) {
        return out.reject(points.len(), DELTA);
    }
    let counter = data.get("isMonotonic").and_then(Value::as_bool) == Some(true);
    let name = series_name(metric, kind, counter);
    for point in points {
        let parts = list(point, "bucketCounts").len() + list(point, "quantileValues").len() + 3;
        if out.samples.len() + parts > MAX_SAMPLES {
            out.reject(1, FULL);
            continue;
        }
        let time_ms = i64::try_from(nanos_of(point, "timeUnixNano") / 1_000_000).unwrap_or(now_ms);
        let mut labels = labels_of(point);
        labels.extend(target.clone());
        let series = Series {
            name: &name,
            labels,
            time_ms: if time_ms == 0 { now_ms } else { time_ms },
        };
        match kind {
            "histogram" => series.histogram(point, &mut out.samples),
            "summary" => series.summary(point, &mut out.samples),
            _ => match number_of(point) {
                Some(value) => series.push("", None, value, &mut out.samples),
                None => out.reject(1, "A point had no value."),
            },
        }
    }
}

/// The series one point writes.
struct Series<'a> {
    name: &'a str,
    labels: BTreeMap<String, String>,
    time_ms: i64,
}

impl Series<'_> {
    fn push(&self, suffix: &str, label: Option<(&str, String)>, value: f64, out: &mut Vec<Sample>) {
        let mut labels = self.labels.clone();
        labels.insert("__name__".to_owned(), format!("{}{suffix}", self.name));
        if let Some((name, value)) = label {
            labels.insert(name.to_owned(), value);
        }
        out.push(Sample {
            labels,
            time_ms: self.time_ms,
            value,
        });
    }

    fn histogram(&self, point: &Value, out: &mut Vec<Sample>) {
        let bounds = list(point, "explicitBounds").iter().filter_map(double);
        let counts = list(point, "bucketCounts").iter().filter_map(int);
        let mut seen = 0;
        for (bound, count) in bounds.zip(counts) {
            seen += count;
            self.push("_bucket", Some(("le", bound.to_string())), float(seen), out);
        }
        let total = float(point.get("count").and_then(int).unwrap_or_default());
        self.push("_bucket", Some(("le", "+Inf".to_owned())), total, out);
        self.total(point, total, out);
    }

    fn summary(&self, point: &Value, out: &mut Vec<Sample>) {
        for quantile in list(point, "quantileValues") {
            let part = |key: &str| quantile.get(key).and_then(double);
            if let (Some(q), Some(value)) = (part("quantile"), part("value")) {
                self.push("", Some(("quantile", q.to_string())), value, out);
            }
        }
        let total = float(point.get("count").and_then(int).unwrap_or_default());
        self.total(point, total, out);
    }

    fn total(&self, point: &Value, count: f64, out: &mut Vec<Sample>) {
        if let Some(sum) = point.get("sum").and_then(double) {
            self.push("_sum", None, sum, out);
        }
        self.push("_count", None, count, out);
    }
}

#[allow(clippy::cast_precision_loss)] // counts are doubles in Prometheus
fn float(count: i64) -> f64 {
    count as f64
}

fn labels_of(point: &Value) -> BTreeMap<String, String> {
    let Value::Object(attributes) = attributes(Some(point)) else {
        return BTreeMap::new();
    };
    let label = |(key, value): (String, Value)| (clean(&key, false), plain(&value));
    attributes.into_iter().take(MAX_LABELS).map(label).collect()
}

/// An attribute as a label's text.
fn plain(value: &Value) -> String {
    match value {
        Value::String(s) => cut(s),
        Value::Null => String::new(),
        other => cut(&other.to_string()),
    }
}

fn cut(text: &str) -> String {
    let end = text.floor_char_boundary(MAX_TEXT);
    text[..end].to_owned()
}

/// `name` in the characters Prometheus takes: any other becomes `_`, and a leading digit gets one
/// before it.
fn clean(name: &str, colon: bool) -> String {
    let ok = |c: char| c.is_ascii_alphanumeric() || c == '_' || (colon && c == ':');
    let clean: String = name
        .chars()
        .take(MAX_TEXT)
        .map(|c| if ok(c) { c } else { '_' })
        .collect();
    if clean.starts_with(|c: char| c.is_ascii_digit()) {
        format!("_{clean}")
    } else {
        clean
    }
}

/// The unit names Prometheus uses for the UCUM codes OpenTelemetry asks for.
const UNITS: [(&str, &str); 17] = [
    ("d", "days"),
    ("h", "hours"),
    ("min", "minutes"),
    ("s", "seconds"),
    ("ms", "milliseconds"),
    ("us", "microseconds"),
    ("ns", "nanoseconds"),
    ("By", "bytes"),
    ("KiBy", "kibibytes"),
    ("MiBy", "mebibytes"),
    ("GiBy", "gibibytes"),
    ("KBy", "kilobytes"),
    ("MBy", "megabytes"),
    ("GBy", "gigabytes"),
    ("%", "percent"),
    ("Hz", "hertz"),
    ("Cel", "celsius"),
];

fn series_name(metric: &Value, kind: &str, counter: bool) -> String {
    let field = |key: &str| metric.get(key).and_then(Value::as_str).unwrap_or_default();
    let mut name = clean(field("name"), true);
    let unit = field("unit");
    let known = UNITS.iter().find(|(code, _)| *code == unit);
    let suffix = match known {
        Some((_, word)) => word,
        // `1` is a share of a whole; `{request}` only says what is counted.
        None if unit == "1" && kind == "gauge" => "ratio",
        None => "",
    };
    if !suffix.is_empty() && !name.split('_').any(|part| part == suffix) {
        // The unit goes before `_total`.
        if counter && name.ends_with("_total") {
            name.truncate(name.len() - "_total".len());
        }
        name = format!("{name}_{suffix}");
    }
    if counter && !name.ends_with("_total") {
        name.push_str("_total");
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(metric: &Value) -> Samples {
        let request = json!({ "resourceMetrics": [{
            "resource": { "attributes": [
                { "key": "service.name", "value": { "stringValue": "api" } },
                { "key": "service.namespace", "value": { "stringValue": "shop" } },
                { "key": "service.instance.id", "value": { "stringValue": "i-1" } }
            ] },
            "scopeMetrics": [{ "metrics": [metric] }]
        }] });
        samples(&request, 9)
    }

    /// `name{labels} value @time`, `job` and `instance` left out.
    fn lines(samples: &Samples) -> Vec<String> {
        let line = |s: &Sample| {
            let mut labels = s.labels.clone();
            assert_eq!(labels.remove("job").as_deref(), Some("shop/api"));
            assert_eq!(labels.remove("instance").as_deref(), Some("i-1"));
            let name = labels.remove("__name__").unwrap_or_default();
            let labels: Vec<_> = labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
            format!("{name}{{{}}} {} @{}", labels.join(","), s.value, s.time_ms)
        };
        samples.samples.iter().map(line).collect()
    }

    #[test]
    fn a_counter_a_gauge_and_a_histogram_get_prometheus_names() {
        let point = |value: Value| {
            let mut point = json!({ "timeUnixNano": "5000000",
                "attributes": [{ "key": "http.route", "value": { "stringValue": "/a" } }] });
            if let (Value::Object(point), Value::Object(value)) = (&mut point, value) {
                point.extend(value);
            }
            point
        };
        let counter = json!({ "name": "http.requests", "unit": "{request}", "sum": {
            "aggregationTemporality": 2, "isMonotonic": true, "dataPoints": [point(json!({ "asInt": "3" }))] } });
        assert_eq!(
            lines(&read(&counter)),
            ["http_requests_total{http_route=/a} 3 @5"]
        );
        let gauge = json!({ "name": "9lives.used", "unit": "1", "gauge": {
            "dataPoints": [{ "asDouble": 0.5 }] } });
        assert_eq!(lines(&read(&gauge)), ["_9lives_used_ratio{} 0.5 @9"]);
        let histogram = json!({ "name": "http.duration", "unit": "ms", "histogram": {
            "aggregationTemporality": 2, "dataPoints": [point(json!({
                "count": "4", "sum": 30.5, "bucketCounts": ["1", "2", "1"], "explicitBounds": [5, 10.5] }))] } });
        assert_eq!(
            lines(&read(&histogram)),
            [
                "http_duration_milliseconds_bucket{http_route=/a,le=5} 1 @5",
                "http_duration_milliseconds_bucket{http_route=/a,le=10.5} 3 @5",
                "http_duration_milliseconds_bucket{http_route=/a,le=+Inf} 4 @5",
                "http_duration_milliseconds_sum{http_route=/a} 30.5 @5",
                "http_duration_milliseconds_count{http_route=/a} 4 @5"
            ]
        );
    }

    #[test]
    fn deltas_and_exponential_histograms_are_refused_and_counted() {
        let points = json!([{ "asInt": "1" }, { "asInt": "2" }]);
        let delta =
            json!({ "name": "n", "sum": { "aggregationTemporality": 1, "dataPoints": points } });
        let read_delta = read(&delta);
        assert_eq!((read_delta.samples.len(), read_delta.rejected), (0, 2));
        assert!(read_delta.why.contains("cumulative"), "{}", read_delta.why);
        let exponential = json!({ "name": "n", "exponentialHistogram": {
            "aggregationTemporality": 2, "dataPoints": points } });
        assert_eq!(read(&exponential).rejected, 2);
    }

    #[test]
    fn a_request_that_would_make_too_many_series_is_cut_short() {
        let point = json!({ "count": "1", "bucketCounts": vec!["0"; 9_000], "explicitBounds": vec![1.0; 8_999],
            "attributes": [{ "key": "k", "value": { "stringValue": "é".repeat(5_000) } }] });
        let histogram = json!({ "name": "h", "histogram": {
            "aggregationTemporality": 2, "dataPoints": [point, point, point] } });
        let read = read(&histogram);
        assert_eq!((read.rejected, read.why.as_str()), (1, FULL));
        assert!(read.samples.len() <= MAX_SAMPLES);
        assert!(read.samples.iter().all(|s| s.labels["k"].len() <= MAX_TEXT));
    }
}
