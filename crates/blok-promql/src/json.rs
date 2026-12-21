//! The Prometheus HTTP API JSON shapes, byte for byte: timestamps as seconds with millisecond
//! fractions (`1700000000.5` is written `1700000000.500`, as Prometheus' `MarshalTimestamp`), values
//! as strings in Go's shortest `'f'` format (`"+Inf"`, `"-Inf"`, `"NaN"`).

use std::fmt::Write as _;

use crate::Error;
use crate::model::Labels;
use crate::query::QueryResult;

/// A sample value as the API writes it.
pub fn format_value(v: f64) -> String {
    if v.is_nan() {
        "NaN".into()
    } else if v == f64::INFINITY {
        "+Inf".into()
    } else if v == f64::NEG_INFINITY {
        "-Inf".into()
    } else {
        // Rust's Display is the shortest round-trip form without an exponent, as Go's 'f', -1.
        format!("{v}")
    }
}

/// A timestamp (unix ms) as the API writes it: seconds, then `.` and three digits when not whole.
pub fn format_timestamp(t_ms: i64) -> String {
    let sign = if t_ms < 0 { "-" } else { "" };
    let abs = t_ms.unsigned_abs();
    let (secs, frac) = (abs / 1000, abs % 1000);
    if frac == 0 {
        format!("{sign}{secs}")
    } else {
        format!("{sign}{secs}.{frac:03}")
    }
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn write_labels(out: &mut String, labels: &Labels) {
    out.push('{');
    for (i, (k, v)) in labels.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{}:{}", quote(k), quote(v));
    }
    out.push('}');
}

fn write_point(out: &mut String, t_ms: i64, v: f64) {
    let _ = write!(
        out,
        "[{},{}]",
        format_timestamp(t_ms),
        quote(&format_value(v))
    );
}

impl QueryResult {
    /// `"scalar"`, `"vector"` or `"matrix"`.
    pub fn result_type(&self) -> &'static str {
        match self {
            Self::Scalar { .. } => "scalar",
            Self::Vector(_) => "vector",
            Self::Matrix(_) => "matrix",
        }
    }

    /// The `data` object: `{"resultType":..,"result":..}`.
    pub fn data_json(&self) -> String {
        let mut out = format!("{{\"resultType\":\"{}\",\"result\":", self.result_type());
        match self {
            Self::Scalar { t_ms, value } => write_point(&mut out, *t_ms, *value),
            Self::Vector(v) => {
                out.push('[');
                for (i, s) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str("{\"metric\":");
                    write_labels(&mut out, &s.labels);
                    out.push_str(",\"value\":");
                    write_point(&mut out, s.t_ms, s.value);
                    out.push('}');
                }
                out.push(']');
            }
            Self::Matrix(m) => {
                out.push('[');
                for (i, s) in m.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str("{\"metric\":");
                    write_labels(&mut out, &s.labels);
                    out.push_str(",\"values\":[");
                    for (j, (t, v)) in s.samples.iter().enumerate() {
                        if j > 0 {
                            out.push(',');
                        }
                        write_point(&mut out, *t, *v);
                    }
                    out.push_str("]}");
                }
                out.push(']');
            }
        }
        out.push('}');
        out
    }

    /// The whole success body: `{"status":"success","data":{..}}`.
    pub fn to_json(&self) -> String {
        format!("{{\"status\":\"success\",\"data\":{}}}", self.data_json())
    }

    /// The success body as a JSON value (timestamps become JSON numbers).
    pub fn to_json_value(&self) -> serde_json::Value {
        serde_json::from_str(&self.to_json()).unwrap_or(serde_json::Value::Null)
    }
}

/// The error body: `{"status":"error","errorType":"..","error":".."}`; answer it with
/// [`Error::http_status`].
pub fn error_json(err: &Error) -> String {
    format!(
        "{{\"status\":\"error\",\"errorType\":{},\"error\":{}}}",
        quote(err.error_type()),
        quote(err.message())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_prometheus() {
        assert_eq!(format_timestamp(1_700_000_000_000), "1700000000");
        assert_eq!(format_timestamp(1_700_000_000_500), "1700000000.500");
        assert_eq!(format_timestamp(1_700_000_000_007), "1700000000.007");
        assert_eq!(format_timestamp(-1500), "-1.500");
        assert_eq!(format_value(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(format_value(1e21), "1000000000000000000000");
        assert_eq!(format_value(2.0), "2");
        assert_eq!(format_value(-0.0), "-0");
        assert_eq!(format_value(f64::INFINITY), "+Inf");
        assert_eq!(format_value(f64::NAN), "NaN");
    }
}
