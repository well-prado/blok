//! `time/diff@1`: how far `to` is from `from` (negative when it is earlier), in whole
//! milliseconds, seconds, minutes, hours and days (each truncated toward zero), plus the
//! calendar days between their dates in a time zone: whether a link expired, a boleto is late,
//! a trial has days left.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, date, node, timezone};

pub const ID: &str = "time/diff@1";

/// Input `{from, to, timezone?}`; output `{ms, seconds, minutes, hours, days, calendarDays}`.
pub fn contract() -> NodeContract {
    let n = json!({ "type": "integer" });
    let day = json!({ "type": ["string", "integer"], "description": "ISO 8601, YYYY-MM-DD, or ms since 1970." });
    parse(
        ID,
        json!({
            "description": "Measures the time from one date to another (ms, seconds, minutes, hours, days, calendar days).",
            "input": { "type": "object", "additionalProperties": false, "required": ["from", "to"],
                "properties": { "from": day, "to": day, "timezone": { "type": "string" } } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["ms", "seconds", "minutes", "hours", "days", "calendarDays"],
                "properties": { "ms": n, "seconds": n, "minutes": n, "hours": n, "days": n,
                    "calendarDays": { "type": "integer", "description": "Dates apart in the time zone, whatever the hour." } } },
            "errors": ["invalid_date", "unknown_timezone"],
            "errorInputs": { "unknown_timezone": ["timezone"] },
            "errorMeanings": {
                "invalid_date": "`from` or `to` is not a date.",
                "unknown_timezone": "`timezone` is not an IANA time zone name."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let tz = timezone(input, call)?;
    let (from, to) = (date(input, "from", tz, call)?, date(input, "to", tz, call)?);
    let ms = to.timestamp_millis() - from.timestamp_millis();
    let calendar = to.with_timezone(&tz).date_naive() - from.with_timezone(&tz).date_naive();
    Ok(json!({
        "ms": ms, "seconds": ms / 1000, "minutes": ms / 60_000, "hours": ms / 3_600_000,
        "days": ms / 86_400_000, "calendarDays": calendar.num_days()
    }))
}
