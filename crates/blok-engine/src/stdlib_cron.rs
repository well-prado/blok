//! What the `cron/` nodes share: a schedule read from an input or a table's row, and its runs.

use blok_domain::{
    ClockChange, Schedule, ScheduleError, next_run_with, parse_schedule, parse_time_zone,
    previous_run,
};
use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

use crate::stdlib::{iso, opt_text, text};

pub(crate) struct Cron {
    schedule: Schedule,
    pub(crate) tz: Tz,
    change: ClockChange,
}

/// What is wrong with a schedule: an error code of the `cron/` nodes and what to say.
pub(crate) type Wrong = (&'static str, String);

fn wrong(e: &ScheduleError) -> Wrong {
    match e {
        ScheduleError::Syntax(why) => ("invalid_schedule", format!("Not a schedule: {why}.")),
        ScheduleError::NeverHappens => ("never_happens", "The schedule never happens.".to_owned()),
        ScheduleError::InvalidTimeZone(name) => (
            "unknown_timezone",
            format!("\"{name}\" is not an IANA time zone (like America/Sao_Paulo)."),
        ),
    }
}

impl Cron {
    /// The fields `cron`, `timezone` (UTC when absent) and `clockChange` of `from`.
    pub(crate) fn read(from: &Value) -> Result<Self, Wrong> {
        let zone = opt_text(from, "timezone").filter(|name| !name.is_empty());
        Ok(Self {
            schedule: parse_schedule(text(from, "cron")).map_err(|e| wrong(&e))?,
            tz: parse_time_zone(zone.unwrap_or("UTC")).map_err(|e| wrong(&e))?,
            change: match opt_text(from, "clockChange") {
                Some("wall") => ClockChange::Wall,
                _ => ClockChange::Once,
            },
        })
    }

    /// The first run strictly after `at`.
    pub(crate) fn next(&self, at: DateTime<Utc>) -> Result<DateTime<Utc>, Wrong> {
        next_run_with(&self.schedule, at, self.tz.name(), self.change).map_err(|e| wrong(&e))
    }

    /// The last run at `at` or before it, if there was one.
    pub(crate) fn last(&self, at: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let after = at.checked_add_signed(TimeDelta::milliseconds(1))?;
        previous_run(&self.schedule, after, self.tz.name(), self.change).ok()
    }

    /// A run as `{iso, unixMs}`, on the schedule's own clock.
    pub(crate) fn run(&self, at: DateTime<Utc>) -> Value {
        json!({ "iso": iso(&at, self.tz), "unixMs": at.timestamp_millis() })
    }
}

/// The schema of a run.
pub(crate) fn run_schema() -> Value {
    json!({ "type": "object", "additionalProperties": false, "required": ["iso", "unixMs"],
        "properties": { "iso": { "type": "string" }, "unixMs": { "type": "integer" } } })
}

/// The schemas of the fields [`Cron::read`] reads.
pub(crate) fn fields() -> [(&'static str, Value); 3] {
    [
        (
            "cron",
            json!({ "type": "string", "description": "Five fields (minute, hour, day of month, month, day of week), six with the second first, or @hourly, @daily, ... L is the last day, 5L the last Friday, 1#2 the second Monday." }),
        ),
        (
            "timezone",
            json!({ "type": ["string", "null"], "description": "IANA name; UTC when absent." }),
        ),
        (
            "clockChange",
            json!({ "type": "string", "enum": ["once", "wall"], "default": "once", "description": "When clocks change: once runs a skipped hour's jobs an hour later and a repeated hour's jobs one time; wall follows the clock, as a cron trigger does." }),
        ),
    ]
}
