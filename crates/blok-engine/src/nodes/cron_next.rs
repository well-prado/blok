//! `cron/next@1`: when a schedule runs, in its time zone: the next times and the last one. For
//! schedules people write at run time (kept in a table); a workflow with a schedule of its own has
//! a cron trigger.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use chrono_tz::Tz;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, date, int, node};
use crate::stdlib_cron::{Cron, fields, run_schema};

pub const ID: &str = "cron/next@1";

/// Input `{cron, timezone?, clockChange?, after?, count?}`; output `{next, previous, runs}`.
pub fn contract() -> NodeContract {
    let [cron, timezone, change] = fields();
    let mut previous = run_schema();
    previous["type"] = json!(["object", "null"]);
    parse(
        ID,
        json!({
            "description": "Says when a cron schedule runs next in a time zone, the next times and the last one; refuses a schedule that is wrong or never happens.",
            "input": { "type": "object", "additionalProperties": false, "required": ["cron"],
                "properties": {
                    cron.0: cron.1, timezone.0: timezone.1, change.0: change.1,
                    "after": { "type": ["string", "integer"], "description": "Runs strictly after this date (now when absent)." },
                    "count": { "type": "integer", "minimum": 1, "maximum": 100, "default": 1, "description": "How many runs to list." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["next", "previous", "runs"],
                "properties": {
                    "next": run_schema(),
                    "previous": previous,
                    "runs": { "type": "array", "items": run_schema() }
                } },
            "errors": ["invalid_schedule", "unknown_timezone", "never_happens", "invalid_date"],
            "errorInputs": { "unknown_timezone": ["timezone"], "invalid_date": ["after"] },
            "errorMeanings": {
                "invalid_schedule": "`cron` is not a schedule; the message says which part.",
                "unknown_timezone": "`timezone` is not an IANA time zone name.",
                "never_happens": "The schedule names no day in the next five years (30 February).",
                "invalid_date": "`after` is not a date."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let fail = |(code, why): (&'static str, String)| call.fail(code, why);
    let cron = Cron::read(input).map_err(fail)?;
    let after = if input.get("after").is_some() {
        date(input, "after", cron.tz, call)?
    } else {
        date(&json!({ "now": call.now_ms }), "now", Tz::UTC, call)?
    };
    let (mut at, mut runs) = (after, Vec::new());
    for _ in 0..int(input, "count", 1) {
        match cron.next(at) {
            Ok(next) => at = next,
            // It ran out of days to look at.
            Err(_) if !runs.is_empty() => break,
            Err(e) => return Err(fail(e)),
        }
        runs.push(cron.run(at));
    }
    let previous = cron.last(after).map(|at| cron.run(at));
    Ok(json!({ "next": runs.first(), "previous": previous, "runs": runs }))
}
