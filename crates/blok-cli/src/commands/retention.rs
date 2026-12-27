//! How long `serve --workers` keeps finished runs, their traces and unused plans (ADR 0029):
//! `"retention": { "age": "30d" }` in `blok.json`, overridden by `BLOK_RETENTION_AGE`. An age is
//! `<n>d` or `<n>h`, at least one hour; `off` keeps everything. `"traces": "3d"`
//! (`BLOK_TRACE_RETENTION_AGE`) deletes traces before their runs (BLOK-242);
//! without it, those of runs that kept no journal and succeeded go after a week (BLOK-384).

use std::path::Path;
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use blok_store_sql::RetentionAges;

/// A month of history: a monthly billing cycle can be compared with the one before it, while the
/// journal stays bounded. Money records live in the app's own tables, which retention never reads.
const DEFAULT_AGE: Duration = Duration::from_hours(30 * 24);

/// The history of a plain run (no journal, no failure) is for looking at what happened lately, and of
/// a small steady app it was most of the disk (BLOK-384). A week: the counts of runs left out
/// (`KEPT_MS` in blok-store-sql's `run_counts`) reach that far too.
const PLAIN_AGE: Duration = Duration::from_hours(7 * 24);

const HOUR: u64 = 3_600;

fn invalid(source: &str, raw: &str) -> BlokError {
    BlokError::new(
        "invalid_retention",
        format!(
            "{source} is \"{raw}\": a retention age is <n>d or <n>h, at least 1h (e.g. \"30d\"), \
             or \"off\" to keep everything"
        ),
        "cli.retention",
        ErrorCategory::Configuration,
    )
}

/// What `serve --workers` deletes and when. Traces no older than their runs' age: they go with them.
pub(crate) fn ages(project_dir: &Path) -> Result<RetentionAges, BlokError> {
    let runs = age(project_dir)?;
    let traces = trace_age(project_dir)?;
    // What the project says about its traces counts for every one of them.
    let plain = match traces {
        Setting::Absent => runs.filter(|runs| *runs > PLAIN_AGE).map(|_| PLAIN_AGE),
        Setting::Age(_) => None,
    };
    let traces = match traces {
        Setting::Absent => None,
        Setting::Age(age) => age.filter(|age| runs.is_none_or(|runs| *age < runs)),
    };
    Ok(RetentionAges {
        runs,
        traces,
        plain,
    })
}

/// How long every run is in the database, when nothing but `manifest` says it: failures stay longer
/// than what went well, and numbers of both are true only while both are there.
pub(crate) fn every_run_for(manifest: &serde_json::Value) -> Duration {
    let said = |key: &str| {
        let raw = manifest.pointer(key)?.as_str()?;
        parse(raw, key).ok()?
    };
    let ages = ["/retention/age", "/retention/traces"].map(said);
    ages.into_iter().flatten().fold(PLAIN_AGE, Duration::min)
}

/// Whether the ages blok.json gives can be read, whatever the environment says.
pub(crate) fn written(project_dir: &Path) -> Result<(), BlokError> {
    let retention = manifest(project_dir)["retention"].clone();
    for key in ["age", "traces"] {
        match &retention[key] {
            serde_json::Value::Null => {}
            serde_json::Value::String(raw) => {
                parse(raw, &format!("blok.json retention.{key}"))?;
            }
            other => {
                let source = format!("blok.json retention.{key}");
                return Err(invalid(&source, &other.to_string()));
            }
        }
    }
    Ok(())
}

fn manifest(project_dir: &Path) -> serde_json::Value {
    let manifest = std::fs::read_to_string(project_dir.join("blok.json")).unwrap_or_default();
    serde_json::from_str(&manifest).unwrap_or_default()
}

/// An age the project may leave out; `Age(None)` is `off`.
enum Setting {
    Absent,
    Age(Option<Duration>),
}

fn trace_age(project_dir: &Path) -> Result<Setting, BlokError> {
    if let Ok(raw) = std::env::var("BLOK_TRACE_RETENTION_AGE") {
        return parse(&raw, "BLOK_TRACE_RETENTION_AGE").map(Setting::Age);
    }
    let source = "blok.json retention.traces";
    match manifest(project_dir).pointer("/retention/traces") {
        None => Ok(Setting::Absent),
        Some(serde_json::Value::String(raw)) => parse(raw, source).map(Setting::Age),
        Some(other) => Err(invalid(source, &other.to_string())),
    }
}

/// The retention age, `None` when retention is off.
fn age(project_dir: &Path) -> Result<Option<Duration>, BlokError> {
    if let Ok(raw) = std::env::var("BLOK_RETENTION_AGE") {
        return parse(&raw, "BLOK_RETENTION_AGE");
    }
    let manifest = manifest(project_dir);
    let Some(retention) = manifest.get("retention") else {
        return Ok(Some(DEFAULT_AGE));
    };
    match retention.get("age").and_then(serde_json::Value::as_str) {
        Some(raw) => parse(raw, "blok.json retention.age"),
        None => Err(invalid("blok.json retention", &retention.to_string())),
    }
}

/// One line for the boot log.
pub(crate) fn describe(ages: RetentionAges) -> String {
    let text = |age: Duration| {
        let hours = age.as_secs() / HOUR;
        if hours.is_multiple_of(24) {
            format!("{}d", hours / 24)
        } else {
            format!("{hours}h")
        }
    };
    let runs = match ages.runs {
        Some(age) => format!(
            "retention deletes finished runs, their traces and unused plans after {}",
            text(age)
        ),
        None => "retention off: finished runs are kept forever".to_owned(),
    };
    match (ages.traces, ages.plain) {
        (Some(age), _) => format!("{runs}; traces after {}", text(age)),
        (None, Some(age)) => format!(
            "{runs}; traces of plain runs that succeeded after {}",
            text(age)
        ),
        (None, None) => runs,
    }
}

fn parse(raw: &str, source: &str) -> Result<Option<Duration>, BlokError> {
    let raw = raw.trim();
    if raw == "off" {
        return Ok(None);
    }
    let hours = if let Some(days) = raw.strip_suffix('d') {
        days.parse::<u64>().ok().and_then(|n| n.checked_mul(24))
    } else {
        raw.strip_suffix('h').and_then(|n| n.parse::<u64>().ok())
    };
    match hours {
        Some(h) if h >= 1 => Ok(Some(Duration::from_secs(h.saturating_mul(HOUR)))),
        _ => Err(invalid(source, raw)),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use super::{DEFAULT_AGE, age, ages, describe, parse};

    #[test]
    fn ages_parse_in_days_or_hours_and_nothing_under_an_hour() {
        let src = "test";
        assert_eq!(parse("30d", src).unwrap(), Some(DEFAULT_AGE));
        assert_eq!(parse(" 12h ", src).unwrap(), Some(Duration::from_hours(12)));
        assert_eq!(parse("off", src).unwrap(), None);
        for bad in ["0h", "0d", "30", "30m", "d", "-1d", "1.5d", "", "3€"] {
            assert_eq!(
                parse(bad, src).unwrap_err().code,
                "invalid_retention",
                "{bad}"
            );
        }
    }

    #[test]
    fn blok_json_sets_the_age_and_defaults_to_thirty_days() {
        let dir = std::env::temp_dir().join(format!("blok-retention-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let manifest = |body: &str| std::fs::write(dir.join("blok.json"), body).unwrap();
        manifest(r#"{"name":"a","version":"1"}"#);
        assert_eq!(age(&dir).unwrap(), Some(DEFAULT_AGE));
        manifest(r#"{"name":"a","version":"1","retention":{"age":"7d"}}"#);
        assert_eq!(age(&dir).unwrap(), Some(Duration::from_hours(7 * 24)));
        manifest(r#"{"name":"a","version":"1","retention":{"age":"off"}}"#);
        assert_eq!(age(&dir).unwrap(), None);
        manifest(r#"{"name":"a","version":"1","retention":{"days":7}}"#);
        assert!(age(&dir).is_err());
    }

    #[test]
    fn traces_get_an_age_of_their_own_only_when_shorter() {
        let dir = std::env::temp_dir().join(format!("blok-trace-age-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |retention: &str| {
            let body = format!(r#"{{"name":"a","version":"1","retention":{retention}}}"#);
            std::fs::write(dir.join("blok.json"), body).unwrap();
            ages(&dir)
        };
        let three_days = Some(Duration::from_hours(3 * 24));
        let both = read(r#"{"age":"30d","traces":"3d"}"#).unwrap();
        assert_eq!((both.runs, both.traces), (Some(DEFAULT_AGE), three_days));
        assert!(describe(both).ends_with("after 30d; traces after 3d"));
        // Kept forever, but not their traces.
        let kept = read(r#"{"age":"off","traces":"3d"}"#).unwrap();
        assert_eq!((kept.runs, kept.traces), (None, three_days));
        for same in [
            r#"{"age":"3d"}"#,
            r#"{"age":"3d","traces":"3d"}"#,
            r#"{"age":"3d","traces":"off"}"#,
        ] {
            assert_eq!(read(same).unwrap().traces, None, "{same}");
        }
        let week = Some(Duration::from_hours(7 * 24));
        let plain = read(r#"{"age":"30d"}"#).unwrap();
        assert_eq!((plain.traces, plain.plain), (None, week));
        assert!(describe(plain).ends_with("traces of plain runs that succeeded after 7d"));
        for no_age_of_their_own in [
            r#"{"age":"7d"}"#,
            r#"{"age":"off"}"#,
            r#"{"age":"30d","traces":"off"}"#,
            r#"{"age":"30d","traces":"3d"}"#,
        ] {
            let ages = read(no_age_of_their_own).unwrap();
            assert_eq!(ages.plain, None, "{no_age_of_their_own}");
        }
        assert!(read(r#"{"age":"3d","traces":3}"#).is_err());
        assert!(read(r#"{"age":"3d","traces":"3m"}"#).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
