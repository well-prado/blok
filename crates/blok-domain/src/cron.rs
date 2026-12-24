//! Crontab parser (five fields, or six with seconds first) and IANA timezone-aware schedule
//! calculator (`PATTERN.md`).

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

/// Parsed crontab schedule. A five-field expression runs at second 0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schedule {
    pub second: BTreeSet<u32>,
    pub minute: BTreeSet<u32>,
    pub hour: BTreeSet<u32>,
    pub day: BTreeSet<u32>,
    pub month: BTreeSet<u32>,
    /// 0 is Sunday.
    pub weekday: BTreeSet<u32>,
    pub any_day: bool,
    pub any_weekday: bool,
    /// `L` in the day of the month: the month's last day.
    pub last_day: bool,
    /// `5#3` (the third Friday) as `(5, 3)`, and `5L` (the last Friday) as `(5, 0)`.
    pub nth_weekday: BTreeSet<(u32, u32)>,
}

/// What a schedule does with the hour a clock change skips or repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClockChange {
    /// As the clock on the wall: a skipped time does not run, a repeated one runs twice.
    #[default]
    Wall,
    /// Once a day: a skipped hour's runs come an hour later, a repeated hour's run the first time
    /// only. A schedule for every hour goes on hour by hour.
    Once,
}

/// Parses an IANA timezone name (e.g. `"UTC"`, `"America/New_York"`).
pub fn parse_time_zone(name: &str) -> Result<Tz, ScheduleError> {
    Tz::from_str(name).map_err(|_| ScheduleError::InvalidTimeZone(name.to_owned()))
}

/// Parses a crontab expression or standard `@daily`/`@hourly`/etc. shorthand: five fields
/// (minute, hour, day of month, month, day of week), or six with the second first
/// (`*/15 * * * * *` runs every 15 seconds).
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
    let all: Vec<&str> = expanded.split_whitespace().collect();
    let (second, fields) = match all.as_slice() {
        [second, rest @ ..] if rest.len() == 5 => {
            (parse_field(second, "second", 0, 59, None)?, rest)
        }
        rest if rest.len() == 5 => (BTreeSet::from([0]), rest),
        _ => {
            let word = if all.len() == 1 { "part" } else { "parts" };
            return Err(ScheduleError::Syntax(format!(
                "it has {} {word}, and a schedule has five (minute, hour, day of month, month, day of week) or six, with the second first",
                all.len()
            )));
        }
    };
    let (day, last_day) = parse_days(fields[2])?;
    let (weekday, nth_weekday) = parse_weekdays(fields[4])?;
    Ok(Schedule {
        second,
        minute: parse_field(fields[0], "minute", 0, 59, None)?,
        hour: parse_field(fields[1], "hour", 0, 23, None)?,
        day,
        month: parse_field(fields[3], "month", 1, 12, Some(MONTHS))?,
        weekday,
        any_day: fields[2].starts_with(['*', '?']),
        any_weekday: fields[4].starts_with(['*', '?']),
        last_day,
        nth_weekday,
    })
}

/// `?` says "no particular day", which is what `*` does here.
fn any(text: &str) -> &str {
    if text == "?" { "*" } else { text }
}

/// The days of the month, and whether `L` (the last one) is among them.
fn parse_days(text: &str) -> Result<(BTreeSet<u32>, bool), ScheduleError> {
    let (mut days, mut last) = (BTreeSet::new(), false);
    for part in any(text).split(',') {
        if part.eq_ignore_ascii_case("l") {
            last = true;
        } else {
            days.append(&mut parse_field(part, "day of the month", 1, 31, None)?);
        }
    }
    Ok((days, last))
}

/// The days of the week (0 is Sunday, and so is 7), and the ones of one week of the month:
/// `5#3`, `5L`.
#[allow(clippy::type_complexity)] // the two sets of `Schedule`
fn parse_weekdays(text: &str) -> Result<(BTreeSet<u32>, BTreeSet<(u32, u32)>), ScheduleError> {
    let what = "day of the week";
    let (mut days, mut nth) = (BTreeSet::new(), BTreeSet::new());
    for part in any(text).split(',') {
        let (day, week) = match (part.split_once('#'), part.strip_suffix(['L', 'l'])) {
            (Some((day, week)), _) => (day, Some(parse_atom(week, "week", 1, 5, None)?)),
            (None, Some(day)) if !day.is_empty() => (day, Some(0)),
            _ => (part, None),
        };
        match week {
            Some(week) => {
                let day = parse_atom(day, what, 0, 7, Some(WEEKDAYS))?;
                nth.insert((day % 7, week));
            }
            None => days.extend(
                parse_field(day, what, 0, 7, Some(WEEKDAYS))?
                    .iter()
                    .map(|d| d % 7),
            ),
        }
    }
    Ok((days, nth))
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
    month_days: u32,
    weekday: u32,
    hour: u32,
    minute: u32,
    second: u32,
}

fn wall_clock(epoch_secs: i64, tz: Tz) -> Option<Wall> {
    let dt = DateTime::<Utc>::from_timestamp(epoch_secs, 0)?.with_timezone(&tz);
    Some(Wall {
        month: dt.month(),
        day: dt.day(),
        month_days: u32::from(dt.num_days_in_month()),
        weekday: dt.weekday().num_days_from_sunday(),
        hour: dt.hour(),
        minute: dt.minute(),
        second: dt.second(),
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
    next_run_with(schedule, after, zone, ClockChange::Wall)
}

/// [`next_run`], saying what a clock change does.
pub fn next_run_with(
    schedule: &Schedule,
    after: DateTime<Utc>,
    zone: &str,
    change: ClockChange,
) -> Result<DateTime<Utc>, ScheduleError> {
    let tz = parse_time_zone(zone)?;
    // Runs at every hour follow the hours that pass, whatever the clock calls them.
    let once = change == ClockChange::Once && schedule.hour.len() < 24;
    let mut at = after.timestamp() + 1;
    let end = at + 5 * 366 * 24 * 60 * MINUTE_SECS;

    while at < end {
        let Some(now) = wall_clock(at, tz) else {
            return Err(ScheduleError::NeverHappens);
        };
        let shifted = once.then(|| shifted(schedule, at, now, tz)).flatten();
        if let Some(Shift::Repeated(next)) = shifted {
            at = next;
            continue;
        }
        let now = match shifted {
            Some(Shift::Skipped(hour)) => Wall { hour, ..now },
            _ => now,
        };
        match advance(schedule, at, now, tz) {
            Some(next) => at = next,
            None => {
                return DateTime::<Utc>::from_timestamp(at, 0).ok_or(ScheduleError::NeverHappens);
            }
        }
    }
    Err(ScheduleError::NeverHappens)
}

/// The last moment strictly before `before` matching `schedule`, up to five years back.
pub fn previous_run(
    schedule: &Schedule,
    before: DateTime<Utc>,
    zone: &str,
    change: ClockChange,
) -> Result<DateTime<Utc>, ScheduleError> {
    // The first run after `t` is before `before` for every `t` up to the answer, and for none
    // from it on.
    let runs_before = |t: i64| -> Result<bool, ScheduleError> {
        let from = DateTime::<Utc>::from_timestamp(t, 0).ok_or(ScheduleError::NeverHappens)?;
        match next_run_with(schedule, from, zone, change) {
            Ok(next) => Ok(next < before),
            Err(ScheduleError::NeverHappens) => Ok(false),
            Err(e) => Err(e),
        }
    };
    let end = before.timestamp() + 1;
    let mut span = MINUTE_SECS;
    while !runs_before(end - span)? {
        if span > 5 * 366 * 24 * 60 * MINUTE_SECS {
            return Err(ScheduleError::NeverHappens);
        }
        span *= 2;
    }
    let (mut low, mut high) = (end - span, end);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if runs_before(middle)? {
            low = middle;
        } else {
            high = middle;
        }
    }
    DateTime::<Utc>::from_timestamp(low + 1, 0).ok_or(ScheduleError::NeverHappens)
}

/// How the hour at `at` stands beside a clock change.
enum Shift {
    /// The hour before it on the wall was skipped, and the schedule names that one and not this.
    Skipped(u32),
    /// The clock already showed this hour: look on from there.
    Repeated(i64),
}

fn shifted(schedule: &Schedule, at: i64, now: Wall, tz: Tz) -> Option<Shift> {
    let hour = 60 * MINUTE_SECS;
    let before = wall_clock(at - hour, tz)?;
    if before.day == now.day && before.hour == now.hour {
        let into = i64::from(now.minute) * MINUTE_SECS + i64::from(now.second);
        return Some(Shift::Repeated(at + hour - into));
    }
    let skipped = (now.hour + 23) % 24;
    let jumped = before.hour != skipped && before.minute == now.minute;
    let only_skipped = schedule.hour.contains(&skipped) && !schedule.hour.contains(&now.hour);
    (jumped && only_skipped).then_some(Shift::Skipped(skipped))
}

/// Whether the schedule names the day `now` is in.
fn on_day(schedule: &Schedule, now: Wall) -> bool {
    let last_week = now.day + 7 > now.month_days;
    let nth = &schedule.nth_weekday;
    let day = schedule.day.contains(&now.day) || schedule.last_day && now.day == now.month_days;
    let weekday = schedule.weekday.contains(&now.weekday)
        || nth.contains(&(now.weekday, (now.day - 1) / 7 + 1))
        || last_week && nth.contains(&(now.weekday, 0));
    schedule.month.contains(&now.month)
        && if schedule.any_day || schedule.any_weekday {
            day && weekday
        } else {
            day || weekday
        }
}

/// Where to look next from `at` (wall clock `now`), or `None` when `at` matches.
fn advance(schedule: &Schedule, at: i64, now: Wall, tz: Tz) -> Option<i64> {
    let into_minute = i64::from(now.second);
    if !on_day(schedule, now) {
        Some(jump_to_next_day_start(at, now, tz))
    } else if !schedule.hour.contains(&now.hour) {
        Some(at + i64::from(60 - now.minute) * MINUTE_SECS - into_minute)
    } else if !schedule.minute.contains(&now.minute) {
        Some(at + MINUTE_SECS - into_minute)
    } else if schedule.second.contains(&now.second) {
        None
    } else {
        // The next named second of this minute, else the start of the next minute.
        let next = schedule.second.range(now.second..).next().copied();
        Some(at + next.map_or(MINUTE_SECS - into_minute, |s| i64::from(s - now.second)))
    }
}

fn jump_to_next_day_start(at: i64, now: Wall, tz: Tz) -> i64 {
    let today = (now.month, now.day);
    let mut next = at + i64::from(24 * 60 - (now.hour * 60 + now.minute)) * MINUTE_SECS
        - i64::from(now.second);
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

#[cfg(test)]
mod seconds {
    use super::*;

    fn utc(text: &str) -> DateTime<Utc> {
        text.parse::<DateTime<Utc>>().unwrap_or_default()
    }

    fn runs(expr: &str, from: &str, count: usize) -> Vec<String> {
        let schedule = parse_schedule(expr).unwrap_or_else(|e| unreachable!("{expr}: {e}"));
        let mut at = utc(from);
        let mut out = Vec::new();
        for _ in 0..count {
            let Ok(next) = next_run(&schedule, at, "UTC") else {
                unreachable!("{expr} stopped after {at}");
            };
            out.push(next.format("%H:%M:%S").to_string());
            at = next;
        }
        out
    }

    #[test]
    fn six_fields_put_the_second_first() {
        assert_eq!(
            runs("*/15 * * * * *", "2026-12-21T10:00:00Z", 5),
            ["10:00:15", "10:00:30", "10:00:45", "10:01:00", "10:01:15"]
        );
        assert_eq!(
            runs("10,40 0 9 * * *", "2026-12-21T08:59:59.500Z", 3),
            ["09:00:10", "09:00:40", "09:00:10"]
        );
        // Strictly after, also inside a second.
        assert_eq!(
            runs("* * * * * *", "2026-12-21T10:00:00.250Z", 2),
            ["10:00:01", "10:00:02"]
        );
    }

    #[test]
    fn five_fields_keep_their_meaning() {
        let five = parse_schedule("*/5 * * * *").unwrap_or_else(|e| unreachable!("{e}"));
        let six = parse_schedule("0 */5 * * * *").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(five, six);
        assert_eq!(
            runs("*/5 * * * *", "2026-12-21T10:00:30Z", 2),
            ["10:05:00", "10:10:00"]
        );
        assert_eq!(runs("@hourly", "2026-12-21T10:59:59Z", 1), ["11:00:00"]);
    }

    #[test]
    fn a_bad_second_or_count_is_a_syntax_error() {
        for (expr, says) in [
            ("60 * * * * *", "second 60 is outside 0-59"),
            ("* * * *", "it has 4 parts"),
            ("* * * * * * *", "it has 7 parts"),
        ] {
            let Err(ScheduleError::Syntax(msg)) = parse_schedule(expr) else {
                unreachable!("{expr} parsed");
            };
            assert!(msg.contains(says), "{expr}: {msg}");
        }
    }

    /// New York's autumn change repeats 01:00-01:59 local: a seconds schedule fires in both.
    #[test]
    fn a_repeated_hour_fires_its_seconds_twice() {
        let schedule = parse_schedule("30 30 1 * * *").unwrap_or_else(|e| unreachable!("{e}"));
        let first = next_run(&schedule, utc("2026-11-01T04:00:00Z"), "America/New_York");
        let first = first.unwrap_or_else(|e| unreachable!("{e}"));
        let second = next_run(&schedule, first, "America/New_York");
        assert_eq!(first, utc("2026-11-01T05:30:30Z"));
        assert_eq!(second, Ok(utc("2026-11-01T06:30:30Z")));
    }
}

#[cfg(test)]
mod days_and_clock_changes {
    use super::*;

    fn utc(text: &str) -> DateTime<Utc> {
        text.parse::<DateTime<Utc>>().unwrap_or_default()
    }

    /// The next `count` runs as `MM-DD HH:MM` in UTC, each checked backwards too.
    fn runs(expr: &str, zone: &str, from: &str, count: usize, change: ClockChange) -> Vec<String> {
        let schedule = parse_schedule(expr).unwrap_or_else(|e| unreachable!("{expr}: {e}"));
        let mut at = utc(from);
        let mut out = Vec::new();
        for i in 0..count {
            let next = next_run_with(&schedule, at, zone, change);
            let next = next.unwrap_or_else(|e| unreachable!("{expr} after {at}: {e}"));
            if i > 0 {
                let back = previous_run(&schedule, next, zone, change);
                assert_eq!(back, Ok(at), "{expr}: the run before {next}");
            }
            out.push(next.format("%m-%d %H:%M").to_string());
            at = next;
        }
        out
    }

    #[test]
    fn the_last_day_and_the_nth_weekday() {
        let from = "2026-12-01T12:00:00Z";
        let runs = |expr| runs(expr, "UTC", from, 3, ClockChange::Wall);
        assert_eq!(
            runs("0 0 L * *"),
            ["12-31 00:00", "01-31 00:00", "02-28 00:00"]
        );
        assert_eq!(
            runs("0 0 * * 1#1"),
            ["12-07 00:00", "01-04 00:00", "02-01 00:00"]
        );
        assert_eq!(
            runs("0 0 * * friL"),
            ["12-25 00:00", "01-29 00:00", "02-26 00:00"]
        );
        assert_eq!(
            runs("0 0 ? * 7"),
            ["12-06 00:00", "12-13 00:00", "12-20 00:00"]
        );
        assert_eq!(
            runs("0 0 15,L * ?"),
            ["12-15 00:00", "12-31 00:00", "01-15 00:00"]
        );
        for expr in [
            "0 0 L-1 * *",
            "0 0 * * L",
            "0 0 * * 1#6",
            "0 0 * * 1-3#1",
            "? * * * *",
        ] {
            assert!(parse_schedule(expr).is_err(), "{expr} parsed");
        }
    }

    /// New York skips 02:00 on 8 March and repeats 01:00 on 1 November 2026.
    #[test]
    fn a_clock_change_runs_a_daily_schedule_once() {
        let ny = |expr, from, count, change| runs(expr, "America/New_York", from, count, change);
        let (spring, autumn) = ("2026-03-07T12:00:00Z", "2026-10-31T12:00:00Z");
        let (wall, once) = (ClockChange::Wall, ClockChange::Once);
        assert_eq!(
            ny("30 2 * * *", spring, 2, wall),
            ["03-09 06:30", "03-10 06:30"]
        );
        assert_eq!(
            ny("30 2 * * *", spring, 2, once),
            ["03-08 07:30", "03-09 06:30"]
        );
        assert_eq!(
            ny("0 2,3 * * *", spring, 2, once),
            ["03-08 07:00", "03-09 06:00"]
        );
        assert_eq!(
            ny("30 1 * * *", autumn, 3, wall),
            ["11-01 05:30", "11-01 06:30", "11-02 06:30"]
        );
        assert_eq!(
            ny("30 1 * * *", autumn, 2, once),
            ["11-01 05:30", "11-02 06:30"]
        );
        for change in [wall, once] {
            let hourly = ny("0 * * * *", "2026-11-01T04:30:00Z", 3, change);
            assert_eq!(hourly, ["11-01 05:00", "11-01 06:00", "11-01 07:00"]);
        }
    }

    #[test]
    fn nothing_before_a_schedule_that_never_happens() {
        let never = parse_schedule("0 0 30 2 *").unwrap_or_else(|e| unreachable!("{e}"));
        let back = previous_run(
            &never,
            utc("2026-12-24T00:00:00Z"),
            "UTC",
            ClockChange::Wall,
        );
        assert_eq!(back, Err(ScheduleError::NeverHappens));
    }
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

    /// The same for a second field: the next run is within a minute, on a named second.
    #[test]
    fn every_short_second_field_runs_next_on_a_named_second() {
        let after = "2026-12-20T23:59:59.500Z"
            .parse::<DateTime<Utc>>()
            .unwrap_or_default();
        for text in every_field() {
            let Ok(schedule) = parse_schedule(&format!("{text} * * * * *")) else {
                continue;
            };
            let next = next_run(&schedule, after, "UTC");
            let Ok(next) = next else {
                unreachable!("{text:?} never runs: {next:?}");
            };
            assert!(next > after, "{text:?}: {next}");
            assert!(
                next - after <= chrono::Duration::seconds(60),
                "{text:?}: {next}"
            );
            assert!(schedule.second.contains(&next.second()), "{text:?}: {next}");
        }
    }
}
