//! How long `serve --workers` keeps finished runs, their traces and unused plans (ADR 0029):
//! `"retention": { "age": "30d" }` in `blok.json`, overridden by `BLOK_RETENTION_AGE`. An age is
//! `<n>d` or `<n>h`, at least one hour; `off` keeps everything.

use std::path::Path;
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};

/// A month of history: a monthly billing cycle can be compared with the one before it, while the
/// journal stays bounded. Money records live in the app's own tables, which retention never reads.
const DEFAULT_AGE: Duration = Duration::from_secs(30 * 86_400);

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

/// The retention age, `None` when retention is off.
pub(crate) fn age(project_dir: &Path) -> Result<Option<Duration>, BlokError> {
    if let Ok(raw) = std::env::var("BLOK_RETENTION_AGE") {
        return parse(&raw, "BLOK_RETENTION_AGE");
    }
    let manifest = std::fs::read_to_string(project_dir.join("blok.json")).unwrap_or_default();
    let manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap_or_default();
    let Some(retention) = manifest.get("retention") else {
        return Ok(Some(DEFAULT_AGE));
    };
    match retention.get("age").and_then(serde_json::Value::as_str) {
        Some(raw) => parse(raw, "blok.json retention.age"),
        None => Err(invalid("blok.json retention", &retention.to_string())),
    }
}

/// One line for the boot log.
pub(crate) fn describe(age: Option<Duration>) -> String {
    let Some(age) = age else {
        return "retention off: finished runs are kept forever".to_owned();
    };
    let hours = age.as_secs() / HOUR;
    let age = if hours % 24 == 0 {
        format!("{}d", hours / 24)
    } else {
        format!("{hours}h")
    };
    format!("retention deletes finished runs, their traces and unused plans after {age}")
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

    use super::{DEFAULT_AGE, age, parse};

    #[test]
    fn ages_parse_in_days_or_hours_and_nothing_under_an_hour() {
        let src = "test";
        assert_eq!(parse("30d", src).unwrap(), Some(DEFAULT_AGE));
        assert_eq!(
            parse(" 12h ", src).unwrap(),
            Some(Duration::from_secs(12 * 3600))
        );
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
        assert_eq!(age(&dir).unwrap(), Some(Duration::from_secs(7 * 86_400)));
        manifest(r#"{"name":"a","version":"1","retention":{"age":"off"}}"#);
        assert_eq!(age(&dir).unwrap(), None);
        manifest(r#"{"name":"a","version":"1","retention":{"days":7}}"#);
        assert!(age(&dir).is_err());
    }
}
