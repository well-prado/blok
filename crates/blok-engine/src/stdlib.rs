//! What the standard library nodes in `src/nodes/` share: a node that is one function of its
//! input (and of the clock), contracts written as JSON, and readers for input fields.
//!
//! These nodes do one generic thing each (an id, a hash, a date, a slug), so a workflow composes
//! them instead of a project writing the same handler again. None of them has an effect: a run
//! that uses them is not made durable by them, and a durable run keeps their output in its
//! journal like any step's, so a replay sees the same id, token or time.

use std::fmt::Write as _;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::Value;

use crate::context::{NodeContext, ResolvedConnections};
use crate::ports::{Clock, NodeHandler};

/// What a standard node's function sees besides its input.
pub(crate) struct Call<'a> {
    pub(crate) contract: &'a NodeContract,
    /// The step's connections (`handle -> { field -> value }`).
    pub(crate) connections: &'a ResolvedConnections,
    pub(crate) now_ms: u64,
}

impl Call<'_> {
    /// A business error the node's contract declares (as `NodeContext::fail`).
    pub(crate) fn fail(&self, code: &str, message: impl Into<String>) -> BlokError {
        let id = &self.contract.id;
        if !self.contract.declares_error(code) {
            let why = format!("{id} failed with \"{code}\", which its contract does not declare");
            return BlokError::unexpected(why, id);
        }
        BlokError::business(code, message, id)
    }
}

pub(crate) type Run = fn(&Value, &Call<'_>) -> Result<Value, BlokError>;

/// A node whose output is a function of its input. `slow` runs it off the async workers (a
/// password hash takes tens of milliseconds of CPU).
pub(crate) struct FnNode {
    contract: NodeContract,
    run: Run,
    clock: Arc<dyn Clock>,
    slow: bool,
}

/// The handler of a standard node.
pub(crate) fn node(
    contract: NodeContract,
    run: Run,
    clock: &Arc<dyn Clock>,
) -> Arc<dyn NodeHandler> {
    Arc::new(FnNode {
        contract,
        run,
        clock: Arc::clone(clock),
        slow: false,
    })
}

/// The handler of a standard node that takes CPU time.
pub(crate) fn slow_node(
    contract: NodeContract,
    run: Run,
    clock: &Arc<dyn Clock>,
) -> Arc<dyn NodeHandler> {
    Arc::new(FnNode {
        contract,
        run,
        clock: Arc::clone(clock),
        slow: true,
    })
}

#[async_trait]
impl NodeHandler for FnNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let now_ms = ctx.now_ms.unwrap_or_else(|| self.clock.now_ms());
        if !self.slow {
            let call = Call {
                contract: &self.contract,
                connections: &ctx.connections,
                now_ms,
            };
            return (self.run)(&input, &call);
        }
        let (run, contract, connections) =
            (self.run, self.contract.clone(), ctx.connections.clone());
        tokio::task::spawn_blocking(move || {
            let call = Call {
                contract: &contract,
                connections: &connections,
                now_ms,
            };
            run(&input, &call)
        })
        .await
        .map_err(|e| BlokError::unexpected(e.to_string(), &self.contract.id))?
    }
}

/// A contract written as the JSON of a `.contract.json` file. The standard contracts are
/// literals checked by the tests, so a typo there fails `cargo test`, not a project.
pub(crate) fn contract(id: &str, json: Value) -> NodeContract {
    let mut json = json;
    if let Some(map) = json.as_object_mut() {
        map.insert("id".to_owned(), Value::String(id.to_owned()));
    }
    serde_json::from_value(json).unwrap_or_else(|_| {
        NodeContract::new(id, JsonSchema::kind("object"), JsonSchema::kind("object"))
    })
}

/// A text field of the input (`""` when it is missing; the contract makes required ones present).
pub(crate) fn text<'a>(input: &'a Value, key: &str) -> &'a str {
    input.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// An optional text field, `None` when missing or null.
pub(crate) fn opt_text<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

/// An integer field, or `default`.
pub(crate) fn int(input: &Value, key: &str, default: i64) -> i64 {
    input.get(key).and_then(Value::as_i64).unwrap_or(default)
}

/// The time zone named by the input's `timezone` (an IANA name such as `America/Sao_Paulo`),
/// UTC when there is none; `unknown_timezone` when the name is not one.
pub(crate) fn timezone(input: &Value, call: &Call<'_>) -> Result<Tz, BlokError> {
    match opt_text(input, "timezone") {
        None | Some("") => Ok(Tz::UTC),
        Some(name) => name.parse::<Tz>().map_err(|_| {
            call.fail(
                "unknown_timezone",
                format!("\"{name}\" is not an IANA time zone (like America/Sao_Paulo)."),
            )
        }),
    }
}

/// A date the input gives at `key`: an RFC 3339 text (`2026-12-19T14:00:00Z`), a date and time
/// without offset or a bare date (`2026-12-19`, midnight), both read in `tz`, or a number of
/// milliseconds since 1970. `invalid_date` otherwise.
pub(crate) fn date(
    input: &Value,
    key: &str,
    tz: Tz,
    call: &Call<'_>,
) -> Result<DateTime<Utc>, BlokError> {
    let value = input.get(key).unwrap_or(&Value::Null);
    let parsed = match value {
        Value::Number(n) => n.as_i64().and_then(DateTime::from_timestamp_millis),
        Value::String(s) => parse_date(s.trim(), tz),
        _ => None,
    };
    parsed.ok_or_else(|| {
        call.fail(
            "invalid_date",
            format!("{key} is not a date: give an ISO 8601 text or milliseconds since 1970."),
        )
    })
}

fn parse_date(text: &str, tz: Tz) -> Option<DateTime<Utc>> {
    if let Ok(at) = DateTime::parse_from_rfc3339(text) {
        return Some(at.with_timezone(&Utc));
    }
    let local = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
    ]
    .iter()
    .find_map(|f| NaiveDateTime::parse_from_str(text, f).ok())
    .or_else(|| {
        NaiveDate::parse_from_str(text, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.and_hms_opt(0, 0, 0))
    })?;
    tz.from_local_datetime(&local)
        .earliest()
        .map(|at| at.with_timezone(&Utc))
}

/// How the standard nodes write an instant: RFC 3339 in `tz`, with milliseconds.
pub(crate) fn iso(at: &DateTime<Utc>, tz: Tz) -> String {
    at.with_timezone(&tz)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Bytes as `hex`, `base64` or `base64url` (no padding); `None` for another name.
pub(crate) fn encode(bytes: &[u8], encoding: &str) -> Option<String> {
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    match encoding {
        "hex" => Some(bytes.iter().fold(String::new(), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })),
        "base64" => Some(STANDARD.encode(bytes)),
        "base64url" => Some(URL_SAFE_NO_PAD.encode(bytes)),
        _ => None,
    }
}

/// Text written as `hex`, `base64` or `base64url` (padding optional), back to bytes.
pub(crate) fn decode(text: &str, encoding: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    match encoding {
        "hex" => {
            if !text.len().is_multiple_of(2) {
                return None;
            }
            (0..text.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
                .collect()
        }
        "base64" => STANDARD.decode(text).ok(),
        "base64url" => URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).ok(),
        _ => None,
    }
}

/// The schema of `encoding` inputs.
pub(crate) fn encodings() -> Value {
    serde_json::json!({ "type": "string", "enum": ["hex", "base64", "base64url"], "default": "hex" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_and_base64_round_trip() {
        let bytes = [0_u8, 1, 0xfe, 0xff, b'a'];
        for encoding in ["hex", "base64", "base64url"] {
            let text = encode(&bytes, encoding).unwrap_or_default();
            assert_eq!(decode(&text, encoding), Some(bytes.to_vec()), "{encoding}");
        }
        assert_eq!(decode("abc", "hex"), None);
        assert_eq!(decode("zz", "hex"), None);
    }

    #[test]
    fn dates_read_in_a_zone() {
        let at = parse_date("2026-12-19", "America/Sao_Paulo".parse().unwrap_or(Tz::UTC));
        assert_eq!(
            at.map(|a| a.to_rfc3339()),
            Some("2026-12-19T03:00:00+00:00".to_owned())
        );
        assert!(parse_date("19/12/2026", Tz::UTC).is_none());
    }
}
