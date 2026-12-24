//! `cron/due@1`: what schedules kept in a table fire now. It takes the rows whose time came and
//! answers one fire for each time that passed, and when each schedule is due next. Claim the rows,
//! write the new times and queue the fires in one `transaction` block, and no time is fired twice
//! or skipped, whatever dies in between.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, int, node, opt_text, text};
use crate::stdlib_cron::{Cron, Wrong, fields};

pub const ID: &str = "cron/due@1";

/// Input `{schedules: [{id, cron, timezone?, clockChange?, missed?, dueMs, data?}], max?}`; output
/// `{fires: [{id, iso, unixMs, data}], schedules: [{id, dueMs, error}]}`.
pub fn contract() -> NodeContract {
    let [cron, timezone, change] = fields();
    parse(
        ID,
        json!({
            "description": "Says which times of a table's schedules came since they were last looked at, and when each is due next. A wrong schedule is answered with its error and does not stop the others.",
            "input": { "type": "object", "additionalProperties": false, "required": ["schedules"],
                "properties": {
                    "schedules": { "type": "array", "maxItems": 10000, "items": {
                        "type": "object", "additionalProperties": false, "required": ["id", "cron", "dueMs"],
                        "properties": {
                            "id": { "type": "string" },
                            cron.0: cron.1, timezone.0: timezone.1, change.0: change.1,
                            "missed": { "type": "string", "enum": ["all", "latest"], "default": "all", "description": "When several times passed: fire each, or only the latest one." },
                            "dueMs": { "type": "integer", "description": "The time it was due (a run of the schedule), in ms since 1970." },
                            "data": { "description": "Comes back with each fire." }
                        } } },
                    "max": { "type": "integer", "minimum": 1, "maximum": 10000, "default": 100, "description": "Fires of one schedule at a time: past it the schedule stays due, for the next look." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["fires", "schedules"],
                "properties": {
                    "fires": { "type": "array", "items": {
                        "type": "object", "additionalProperties": false, "required": ["id", "iso", "unixMs", "data"],
                        "properties": {
                            "id": { "type": "string" },
                            "iso": { "type": "string", "description": "The time it was due, on the schedule's clock." },
                            "unixMs": { "type": "integer" },
                            "data": {}
                        } } },
                    "schedules": { "type": "array", "items": {
                        "type": "object", "additionalProperties": false, "required": ["id", "dueMs", "error"],
                        "properties": {
                            "id": { "type": "string" },
                            "dueMs": { "type": ["integer", "null"], "description": "When it is due next; null when it never is again." },
                            "error": { "type": ["string", "null"], "description": "Why it is not: a wrong schedule or time zone." }
                        } } }
                } }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

#[allow(clippy::unnecessary_wraps)] // the signature of a standard node
fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let now = i64::try_from(call.now_ms).unwrap_or(i64::MAX);
    let max = usize::try_from(int(input, "max", 100)).unwrap_or(1);
    let rows = input.get("schedules").and_then(Value::as_array);
    let (mut fires, mut schedules) = (Vec::new(), Vec::new());
    for row in rows.into_iter().flatten() {
        let id = text(row, "id");
        match times(row, now, max) {
            Ok((cron, times, next)) => {
                fires.extend(times.into_iter().map(|at| {
                    let mut fire = cron.run(at);
                    fire["id"] = json!(id);
                    fire["data"] = row.get("data").cloned().unwrap_or_default();
                    fire
                }));
                let (due, error) = match next {
                    Ok(at) => (Some(at.timestamp_millis()), None),
                    Err((_, why)) => (None, Some(why)),
                };
                schedules.push(json!({ "id": id, "dueMs": due, "error": error }));
            }
            Err((_, why)) => schedules.push(json!({ "id": id, "dueMs": null, "error": why })),
        }
    }
    Ok(json!({ "fires": fires, "schedules": schedules }))
}

/// The times one schedule fires, from the one it was due at, and the one after them.
type Times = (Cron, Vec<DateTime<Utc>>, Result<DateTime<Utc>, Wrong>);

fn times(row: &Value, now: i64, max: usize) -> Result<Times, Wrong> {
    let cron = Cron::read(row)?;
    let bad = || ("invalid_date", "dueMs is out of range.".to_owned());
    let at = |ms: i64| DateTime::<Utc>::from_timestamp_millis(ms).ok_or_else(bad);
    let (due, now) = (at(int(row, "dueMs", 0))?, at(now)?);
    if due > now {
        return Ok((cron, Vec::new(), Ok(due)));
    }
    if opt_text(row, "missed") == Some("latest") {
        let latest = cron.last(now).filter(|at| *at > due).unwrap_or(due);
        let next = cron.next(latest);
        return Ok((cron, vec![latest], next));
    }
    let mut out = vec![due];
    let mut next = cron.next(due);
    while let Ok(at) = next
        && at <= now
        && out.len() < max
    {
        out.push(at);
        next = cron.next(at);
    }
    Ok((cron, out, next))
}
