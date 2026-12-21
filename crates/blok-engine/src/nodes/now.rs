//! `time/now@1`: the current instant (from the engine's clock) as RFC 3339 in a time zone,
//! milliseconds and seconds since 1970, and the calendar date there: a `created_at`, today's
//! date in São Paulo, an expiry base for `time/add@1`. A durable run journals it, so a replay
//! sees the time of the first run.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use chrono::DateTime;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, iso, node, timezone};

pub const ID: &str = "time/now@1";

/// Input `{timezone?}`; output `{iso, unixMs, unix, date}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Gives the current time: ISO 8601 in a time zone, unix seconds and ms, and the local date.",
            "input": { "type": "object", "additionalProperties": false, "properties": {
                "timezone": { "type": "string", "description": "An IANA zone like America/Sao_Paulo; UTC by default." }
            } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["iso", "unixMs", "unix", "date"],
                "properties": {
                    "iso": { "type": "string" },
                    "unixMs": { "type": "integer" },
                    "unix": { "type": "integer" },
                    "date": { "type": "string", "description": "YYYY-MM-DD in the time zone." }
                } },
            "errors": ["unknown_timezone"],
            "errorInputs": { "unknown_timezone": ["timezone"] },
            "errorMeanings": { "unknown_timezone": "`timezone` is not an IANA time zone name." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let tz = timezone(input, call)?;
    let ms = i64::try_from(call.now_ms).unwrap_or(i64::MAX);
    let at = DateTime::from_timestamp_millis(ms).unwrap_or_default();
    let date = at.with_timezone(&tz).format("%Y-%m-%d").to_string();
    Ok(json!({ "iso": iso(&at, tz), "unixMs": ms, "unix": ms.div_euclid(1000), "date": date }))
}
