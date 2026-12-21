//! `time/add@1`: a date moved by years, months, days, hours, minutes and seconds (negative to go
//! back): a trial's end, a boleto's due date, a token's expiry. Calendar parts move in the given
//! time zone, so "1 day" across a daylight-saving change keeps the wall-clock hour, and a month
//! from 31 January ends on the last day of February.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use chrono::{DateTime, Days, Months, TimeDelta, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, date, int, iso, node, timezone};

pub const ID: &str = "time/add@1";

/// Input `{date, years?, months?, days?, hours?, minutes?, seconds?, timezone?}`; output
/// `{iso, unixMs, date}`.
pub fn contract() -> NodeContract {
    let n = json!({ "type": "integer", "default": 0 });
    parse(
        ID,
        json!({
            "description": "Adds (or subtracts) years, months, days, hours, minutes, seconds to a date, in a time zone.",
            "input": { "type": "object", "additionalProperties": false, "required": ["date"],
                "properties": {
                    "date": { "type": ["string", "integer"], "description": "ISO 8601, YYYY-MM-DD, or ms since 1970." },
                    "years": n, "months": n, "days": n, "hours": n, "minutes": n, "seconds": n,
                    "timezone": { "type": "string" }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["iso", "unixMs", "date"],
                "properties": {
                    "iso": { "type": "string" }, "unixMs": { "type": "integer" },
                    "date": { "type": "string", "description": "YYYY-MM-DD in the time zone." }
                } },
            "errors": ["invalid_date", "unknown_timezone"],
            "errorInputs": { "unknown_timezone": ["timezone"] },
            "errorMeanings": {
                "invalid_date": "`date` is not a date, or the result is out of range.",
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
    let start = date(input, "date", tz, call)?;
    let out = shift(start, input, tz)
        .ok_or_else(|| call.fail("invalid_date", "The result is out of range."))?;
    let day = out.with_timezone(&tz).format("%Y-%m-%d").to_string();
    Ok(json!({ "iso": iso(&out, tz), "unixMs": out.timestamp_millis(), "date": day }))
}

/// Calendar parts on the local date and time, then the clock parts on the instant.
fn shift(start: DateTime<Utc>, input: &Value, tz: Tz) -> Option<DateTime<Utc>> {
    let months = int(input, "years", 0)
        .checked_mul(12)?
        .checked_add(int(input, "months", 0))?;
    let days = int(input, "days", 0);
    let mut local = start.with_timezone(&tz).naive_local();
    let by_months = Months::new(u32::try_from(months.unsigned_abs()).ok()?);
    local = if months >= 0 {
        local.checked_add_months(by_months)?
    } else {
        local.checked_sub_months(by_months)?
    };
    let by_days = Days::new(days.unsigned_abs());
    local = if days >= 0 {
        local.checked_add_days(by_days)?
    } else {
        local.checked_sub_days(by_days)?
    };
    let moved = local.and_local_timezone(tz).earliest()?.with_timezone(&Utc);
    let secs = int(input, "hours", 0)
        .checked_mul(3600)?
        .checked_add(int(input, "minutes", 0).checked_mul(60)?)?
        .checked_add(int(input, "seconds", 0))?;
    moved.checked_add_signed(TimeDelta::try_seconds(secs)?)
}
