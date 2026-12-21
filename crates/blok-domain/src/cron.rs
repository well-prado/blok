//! Five-field crontab parser and IANA timezone-aware schedule calculator (`PATTERN.md`).

use std::collections::BTreeSet;
use std::str::FromStr;

use chrono::{DateTime, Datelike, Timelike, Utc};
use chrono_tz::Tz;
use thiserror::Error;

const MONTHS: &[&str] = &[
    "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
];
const WEEKDAYS: &[&str] = &["sun", "mon", "tue", "wed", "thu", "fri", "sat"];
const MINUTE_SECS: i64 = 60;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ScheduleError {
    #[error("{0}")]
    Syntax(String),
    #[error("it never happens")]
    NeverHappens,
    #[error("\"{0}\" is not a time zone")]
    InvalidTimeZone(String),
}

/// Parsed 5-field crontab schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    pub minute: BTreeSet<u32>,
    pub hour: BTreeSet<u32>,
    pub day: BTreeSet<u32>,
    pub month: BTreeSet<u32>,
    /// 0 is Sunday.
    pub weekday: BTreeSet<u32>,
    pub any_day: bool,
    pub any_weekday: bool,
}

/// Parses an IANA timezone name (e.g. `"UTC"`, `"America/New_York"`).
pub fn parse_time_zone(name: &str) -> Result<Tz, ScheduleError> {
    Tz::from_str(name).map_err(|_| ScheduleError::InvalidTimeZone(name.to_owned()))
}

/// Parses a 5-field crontab expression or standard `@daily`/`@hourly`/etc. shorthand.
pub fn parse_schedule(text: &str) -> Result<Schedule, ScheduleError> {
    let trimmed = text.trim();
    let expanded = match trimmed.to_ascii_lowercase().as_str() {
        "@yearly" | "@annually" => "0 0 1 1 *",
        "@monthly" => "0 0 1 * *",
        "@weekly" => "0 0 * * 0",
        "@daily" | "@midnight" => "0 0 * * *",
        "@hourly" => "0 * * * *",
        _ => trimmed,
    };
    let fields: Vec<&str> = expanded.split_whitespace().collect();
    if fields.len() != 5 {
        let word = if fields.len() == 1 { "part" } else { "parts" };
        return Err(ScheduleError::Syntax(format!(
            "it has {} {word}, and a schedule has five: minute, hour, day of month, month, day of week",
            fields.len()
        )));
    }
    let mut weekday = parse_field(fields[4], "day of the week", 0, 7, Some(WEEKDAYS))?;
    if weekday.remove(&7) {
        weekday.insert(0);
    }
    Ok(Schedule {
        minute: parse_field(fields[0], "minute", 0, 59, None)?,
        hour: parse_field(fields[1], "hour", 0, 23, None)?,
        day: parse_field(fields[2], "day of the month", 1, 31, None)?,
        month: parse_field(fields[3], "month", 1, 12, Some(MONTHS))?,
        weekday,
        any_day: fields[2].starts_with('*'),
        any_weekday: fields[4].starts_with('*'),
    })
}

fn parse_field(
    text: &str,
    what: &str,
    min: u32,
    max: u32,
    names: Option<&[&str]>,
) -> Result<BTreeSet<u32>, ScheduleError> {
    let mut out = BTreeSet::new();
    for part in text.split(',') {
        let mut slash = part.split('/');
        let range = slash.next().unwrap_or("");
        let every = slash.next();
        if range.is_empty() || slash.next().is_some() {
            return Err(ScheduleError::Syntax(format!("\"{part}\" is not a {what}")));
        }
        let step = match every {
            None => 1,
            Some(raw) => parse_positive_step(raw, part)?,
        };
        let (start, end) = parse_range(range, every.is_some(), part, what, min, max, names)?;
        let mut value = start;
        while value <= end {
            out.insert(value);
            value = value.saturating_add(step);
        }
    }
    Ok(out)
}

fn parse_positive_step(raw: &str, part: &str) -> Result<u32, ScheduleError> {
    if raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ScheduleError::Syntax(format!(
            "\"{part}\" has a step that is not a number above 0"
        )));
    }
    raw.parse::<u32>().ok().filter(|&n| n > 0).ok_or_else(|| {
        ScheduleError::Syntax(format!(
            "\"{part}\" has a step that is not a number above 0"
        ))
    })
}

fn parse_range(
    range: &str,
    has_step: bool,
    part: &str,
    what: &str,
    min: u32,
    max: u32,
    names: Option<&[&str]>,
) -> Result<(u32, u32), ScheduleError> {
    if range == "*" {
        return Ok((min, max));
    }
    let mut dash = range.split('-');
    let from = dash.next().unwrap_or("");
    let to = dash.next();
    if dash.next().is_some() || to == Some("") {
        return Err(ScheduleError::Syntax(format!("\"{part}\" is not a {what}")));
    }
    let start = parse_atom(from, what, min, max, names)?;
    let end = match to {
        None => {
            if has_step {
                max
            } else {
                start
            }
        }
        Some(raw) => parse_atom(raw, what, min, max, names)?,
    };
    if end < start {
        return Err(ScheduleError::Syntax(format!("\"{part}\" runs backwards")));
    }
    Ok((start, end))
}

fn parse_atom(
    raw: &str,
    what: &str,
    min: u32,
    max: u32,
    names: Option<&[&str]>,
) -> Result<u32, ScheduleError> {
    let lower = raw.to_ascii_lowercase();
    let value = if let Some(list) = names
        && let Some(pos) = list.iter().position(|item| *item == lower)
    {
        let offset = u32::from(std::ptr::eq(list, MONTHS));
        u32::try_from(pos).unwrap_or(0) + offset
    } else if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
        raw.parse::<u32>()
            .map_err(|_| ScheduleError::Syntax(format!("{what} {raw} is outside {min}-{max}")))?
    } else {
        return Err(ScheduleError::Syntax(format!("\"{raw}\" is not a {what}")));
    };
    if value < min || value > max {
        return Err(ScheduleError::Syntax(format!(
            "{what} {raw} is outside {min}-{max}"
        )));
    }
    Ok(value)
}

#[derive(Debug, Clone, Copy)]
struct Wall {
    month: u32,
    day: u32,
    weekday: u32,
    hour: u32,
    minute: u32,
}

fn wall_clock(epoch_secs: i64, tz: Tz) -> Option<Wall> {
    let dt = DateTime::<Utc>::from_timestamp(epoch_secs, 0)?.with_timezone(&tz);
    Some(Wall {
        month: dt.month(),
        day: dt.day(),
        weekday: dt.weekday().num_days_from_sunday(),
        hour: dt.hour(),
        minute: dt.minute(),
    })
}

/// Computes the first moment strictly after `after` matching `schedule` in IANA timezone `zone`.
///
/// Follows crontab DST rules: skipped wall-clock times do not fire; repeated wall-clock times fire twice.
pub fn next_run(
    schedule: &Schedule,
    after: DateTime<Utc>,
    zone: &str,
) -> Result<DateTime<Utc>, ScheduleError> {
    let tz = parse_time_zone(zone)?;
    let mut at = after.timestamp().div_euclid(MINUTE_SECS) * MINUTE_SECS + MINUTE_SECS;
    let end = at + 5 * 366 * 24 * 60 * MINUTE_SECS;

    while at < end {
        let Some(now) = wall_clock(at, tz) else {
            return Err(ScheduleError::NeverHappens);
        };
        let day_ok = schedule.day.contains(&now.day);
        let weekday_ok = schedule.weekday.contains(&now.weekday);
        let date_ok = schedule.month.contains(&now.month)
            && if schedule.any_day || schedule.any_weekday {
                day_ok && weekday_ok
            } else {
                day_ok || weekday_ok
            };

        if !date_ok {
            at = jump_to_next_day_start(at, now, tz);
        } else if !schedule.hour.contains(&now.hour) {
            at += i64::from(60 - now.minute) * MINUTE_SECS;
        } else if !schedule.minute.contains(&now.minute) {
            at += MINUTE_SECS;
        } else if let Some(found) = DateTime::<Utc>::from_timestamp(at, 0) {
            return Ok(found);
        } else {
            return Err(ScheduleError::NeverHappens);
        }
    }
    Err(ScheduleError::NeverHappens)
}

fn jump_to_next_day_start(at: i64, now: Wall, tz: Tz) -> i64 {
    let today = (now.month, now.day);
    let mut next = at + i64::from(24 * 60 - (now.hour * 60 + now.minute)) * MINUTE_SECS;
    if let Some(landed) = wall_clock(next, tz)
        && (landed.month, landed.day) != today
        && landed.hour * 60 + landed.minute > 0
    {
        let target_day = (landed.month, landed.day);
        while let Some(prev) = wall_clock(next - MINUTE_SECS, tz) {
            if (prev.month, prev.day) == target_day {
                next -= MINUTE_SECS;
            } else {
                break;
            }
        }
    }
    next
}

/// Exhaustive checks (BLOK-101, `scripts/verify-kani.sh` runs them with the Kani proofs): every
/// field of up to four characters drawn from the characters that matter, and the next run of
/// every such schedule, in UTC and across a daylight-saving change.
#[cfg(test)]
mod exhaustive {
    use super::*;

    const ALPHABET: &[u8] = b"0159*-/,";
    const MAX_LEN: u32 = 4;

    fn every_field() -> Vec<String> {
        let mut out = vec![String::new()];
        let base = ALPHABET.len();
        for len in 1..=MAX_LEN {
            for mut n in 0..base.pow(len) {
                let mut text = String::new();
                for _ in 0..len {
                    text.push(char::from(ALPHABET[n % base]));
                    n /= base;
                }
                out.push(text);
            }
        }
        out
    }

    /// A field either fails with a syntax error or yields a non-empty set inside its bounds.
    #[test]
    fn every_short_field_stays_inside_its_bounds() {
        let fields = [
            ("minute", 0, 59, None),
            ("hour", 0, 23, None),
            ("day of the month", 1, 31, None),
            ("month", 1, 12, Some(MONTHS)),
            ("day of the week", 0, 7, Some(WEEKDAYS)),
        ];
        let mut accepted = 0;
        for text in every_field() {
            for (what, min, max, names) in fields {
                if let Ok(set) = parse_field(&text, what, min, max, names) {
                    accepted += 1;
                    assert!(!set.is_empty(), "{what} {text:?} gave no value");
                    assert!(
                        set.iter().all(|v| (min..=max).contains(v)),
                        "{what} {text:?} gave {set:?}"
                    );
                }
            }
        }
        assert!(
            accepted > 1000,
            "only {accepted} fields parsed: the alphabet lost its point"
        );
    }

    /// The next run is strictly later, at most a day after (every minute field has a minute in
    /// each hour), and on a minute the schedule names, in UTC and across New York's spring and
    /// autumn changes.
    #[test]
    fn every_short_minute_field_runs_next_on_a_named_minute() {
        let starts = [
            ("UTC", "2026-12-20T23:59:30Z"),
            ("America/New_York", "2026-03-08T06:58:00Z"),
            ("America/New_York", "2026-11-01T05:58:00Z"),
        ];
        for text in every_field() {
            let Ok(schedule) = parse_schedule(&format!("{text} * * * *")) else {
                continue;
            };
            for (zone, start) in starts {
                let after = start.parse::<DateTime<Utc>>().unwrap_or_default();
                let next = next_run(&schedule, after, zone);
                let Ok(next) = next else {
                    unreachable!("{text:?} in {zone} never runs: {next:?}");
                };
                assert!(
                    next > after,
                    "{text:?} in {zone}: {next} is not after {after}"
                );
                assert!(
                    next - after <= chrono::Duration::hours(2),
                    "{text:?}: {next}"
                );
                assert!(schedule.minute.contains(&next.minute()), "{text:?}: {next}");
            }
        }
    }
}
