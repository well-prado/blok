//! OTLP/HTTP, as the OpenTelemetry exporters send it: traces, logs and metrics, in protobuf
//! (`application/x-protobuf`) or JSON (BLOK-275).
//!
//! [`decode`] reads either encoding into the JSON one, so everything after it reads one shape;
//! [`records`] flattens a request into one object per span, log line or data point, attributes as
//! plain JSON; [`samples`] turns metrics into Prometheus series. No I/O: the host's ingest
//! (`blok-server`) and the node `otlp/decode@1` (`blok-engine`) share it.

pub mod pb;
mod prometheus;
mod records;

use prost::Message as _;
use serde_json::Value;

pub use prometheus::{Sample, Samples, samples};
pub use records::{Record, TooLarge, any_value, records};

/// What a request carries: each signal has its own path and its own message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Traces,
    Logs,
    Metrics,
}

/// How a body is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Json,
    Protobuf,
}

impl Encoding {
    /// The encoding a `Content-Type` names; `None` for one OTLP does not have.
    pub fn of_content_type(content_type: &str) -> Option<Self> {
        let kind = content_type.split(';').next().unwrap_or_default().trim();
        if kind.eq_ignore_ascii_case("application/json") {
            Some(Self::Json)
        } else if kind.eq_ignore_ascii_case("application/x-protobuf") {
            Some(Self::Protobuf)
        } else {
            None
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Json => "application/json",
            Self::Protobuf => "application/x-protobuf",
        }
    }
}

/// A body that is not a request of its signal.
#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("The body is not OTLP protobuf: {0}")]
    Protobuf(#[from] prost::DecodeError),
    #[error("The body is not JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("The body is not an OTLP request: a JSON object is expected.")]
    NotARequest,
}

/// Reads an `Export<signal>ServiceRequest` in either encoding as OTLP/HTTP JSON: ids in hex,
/// 64-bit integers as text, `lowerCamelCase` names.
pub fn decode(signal: Signal, encoding: Encoding, body: &[u8]) -> Result<Value, DecodeError> {
    let request = match encoding {
        Encoding::Json => serde_json::from_slice(body)?,
        Encoding::Protobuf => match signal {
            Signal::Traces => serde_json::to_value(pb::TracesRequest::decode(body)?)?,
            Signal::Logs => serde_json::to_value(pb::LogsRequest::decode(body)?)?,
            Signal::Metrics => serde_json::to_value(pb::MetricsRequest::decode(body)?)?,
        },
    };
    if request.is_object() {
        Ok(request)
    } else {
        Err(DecodeError::NotARequest)
    }
}

/// The answer to a request, in the encoding it came in: empty when all of it was taken, else how
/// many items were refused and why (OTLP's partial success).
pub fn answer(signal: Signal, encoding: Encoding, rejected: u64, why: &str) -> Vec<u8> {
    let count = i64::try_from(rejected).unwrap_or(i64::MAX);
    match encoding {
        Encoding::Protobuf => {
            let partial_success = (rejected > 0).then(|| pb::PartialSuccess {
                rejected: count,
                error_message: why.to_owned(),
            });
            pb::ExportResponse { partial_success }.encode_to_vec()
        }
        Encoding::Json if rejected == 0 => b"{}".to_vec(),
        Encoding::Json => {
            let field = match signal {
                Signal::Traces => "rejectedSpans",
                Signal::Logs => "rejectedLogRecords",
                Signal::Metrics => "rejectedDataPoints",
            };
            let partial = serde_json::json!({ field: count.to_string(), "errorMessage": why });
            serde_json::json!({ "partialSuccess": partial })
                .to_string()
                .into_bytes()
        }
    }
}

/// A refusal, as OTLP/HTTP asks: a `google.rpc.Status` in the encoding of the request.
pub fn error(encoding: Encoding, code: u16, message: &str) -> Vec<u8> {
    match encoding {
        Encoding::Json => serde_json::json!({ "code": code, "message": message })
            .to_string()
            .into_bytes(),
        Encoding::Protobuf => pb::RpcStatus {
            code: i32::from(code),
            message: message.to_owned(),
        }
        .encode_to_vec(),
    }
}

/// The items of the list `key` of `value`; none when it is absent or not a list.
fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}
