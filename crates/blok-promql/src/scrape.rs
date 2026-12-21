//! Scraping other services: the target list and the Prometheus text exposition parser. Fetching
//! the body over HTTP is the server's part; this module turns a body into labelled samples the way
//! Prometheus does (`job`/`instance` labels, `exported_` on a clash, `up`, staleness markers).

use std::collections::BTreeSet;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Error;
use crate::eval::parse_go_float;
use crate::lexer::parse_duration;
use crate::model::{Labels, METRIC_NAME, stale_nan};

/// One service to scrape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScrapeTarget {
    /// The `job` label of every sample.
    pub job: String,
    /// The `/metrics` URL; its `host:port` is the `instance` label.
    pub url: String,
    /// Extra labels added to every sample.
    #[serde(default)]
    pub labels: Labels,
    /// How often to scrape (`"15s"` in JSON).
    #[serde(serialize_with = "ser_duration", deserialize_with = "de_duration")]
    pub interval: Duration,
}

fn ser_duration<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&format!("{}ms", d.as_millis()))
}

fn de_duration<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
    let text = String::deserialize(d)?;
    let ms = parse_duration(&text).map_err(serde::de::Error::custom)?;
    u64::try_from(ms)
        .map(Duration::from_millis)
        .map_err(serde::de::Error::custom)
}

/// One sample of an exposition body, its labels including `__name__`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScrapedSample {
    /// Labels, `__name__` included.
    pub labels: Labels,
    /// The value.
    pub value: f64,
    /// The timestamp the body gave, unix ms.
    pub timestamp_ms: Option<i64>,
}

/// A sample ready to store.
#[derive(Debug, Clone, PartialEq)]
pub struct TargetSample {
    /// Final labels (target labels applied).
    pub labels: Labels,
    /// Time, unix ms.
    pub t_ms: i64,
    /// Value (a staleness marker for a series gone since the last scrape).
    pub value: f64,
}

impl ScrapeTarget {
    /// The `instance` label: the URL's `host:port`.
    pub fn instance(&self) -> String {
        let rest = self
            .url
            .split_once("://")
            .map_or(self.url.as_str(), |(_, r)| r);
        let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
        let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
        if host.contains(':') && !host.ends_with(']') {
            return host.to_string();
        }
        let port = if self.url.starts_with("https://") {
            443
        } else {
            80
        };
        format!("{host}:{port}")
    }

    /// `job`, `instance` and the target's own labels.
    pub fn target_labels(&self) -> Labels {
        let mut l = self.labels.clone();
        l.insert("job".into(), self.job.clone());
        l.insert("instance".into(), self.instance());
        l.retain(|_, v| !v.is_empty());
        l
    }

    /// The scraped samples with the target labels applied (`honor_labels: false`: a scraped label
    /// that clashes becomes `exported_<name>`), timestamped `scrape_ms` unless the body set one.
    pub fn apply(&self, samples: Vec<ScrapedSample>, scrape_ms: i64) -> Vec<TargetSample> {
        let target = self.target_labels();
        samples
            .into_iter()
            .map(|s| {
                let mut labels = Labels::new();
                for (k, v) in s.labels {
                    if target.contains_key(&k) {
                        let mut name = format!("exported_{k}");
                        while target.contains_key(&name) {
                            name = format!("exported_{name}");
                        }
                        labels.insert(name, v);
                    } else {
                        labels.insert(k, v);
                    }
                }
                labels.extend(target.iter().map(|(k, v)| (k.clone(), v.clone())));
                TargetSample {
                    labels,
                    t_ms: s.timestamp_ms.unwrap_or(scrape_ms),
                    value: s.value,
                }
            })
            .collect()
    }

    /// The samples Prometheus writes about each scrape: `up`, `scrape_duration_seconds` and
    /// `scrape_samples_scraped`.
    pub fn report(
        &self,
        scrape_ms: i64,
        up: bool,
        duration: Duration,
        scraped: usize,
    ) -> Vec<TargetSample> {
        #[allow(clippy::cast_precision_loss)]
        let rows = [
            ("up", if up { 1.0 } else { 0.0 }),
            ("scrape_duration_seconds", duration.as_secs_f64()),
            ("scrape_samples_scraped", scraped as f64),
        ];
        rows.into_iter()
            .map(|(name, value)| {
                let mut labels = self.target_labels();
                labels.insert(METRIC_NAME.into(), name.into());
                TargetSample {
                    labels,
                    t_ms: scrape_ms,
                    value,
                }
            })
            .collect()
    }
}

/// Staleness markers for every series of the previous scrape missing from this one, as Prometheus
/// writes them so a vanished series stops answering at once instead of after the lookback delta.
pub fn stale_markers(previous: &[Labels], current: &[Labels], scrape_ms: i64) -> Vec<TargetSample> {
    let now: BTreeSet<&Labels> = current.iter().collect();
    previous
        .iter()
        .filter(|l| !now.contains(l))
        .map(|l| TargetSample {
            labels: l.clone(),
            t_ms: scrape_ms,
            value: stale_nan(),
        })
        .collect()
}

/// Parses a Prometheus text exposition (format 0.0.4) body. `# HELP`/`# TYPE` and other comments
/// are skipped.
pub fn parse_exposition(body: &str) -> Result<Vec<ScrapedSample>, Error> {
    body.lines()
        .enumerate()
        .filter(|(_, l)| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .map(|(n, l)| {
            parse_line(l.trim()).map_err(|e| Error::Scrape(format!("line {}: {e}", n + 1)))
        })
        .collect()
}

fn is_name_char(c: char, first: bool) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == ':' || (!first && c.is_ascii_digit())
}

fn parse_line(line: &str) -> Result<ScrapedSample, String> {
    let name_end = line
        .char_indices()
        .find(|&(i, c)| !is_name_char(c, i == 0))
        .map_or(line.len(), |(i, _)| i);
    let name = line.get(..name_end).unwrap_or_default();
    if name.is_empty() {
        return Err("expected a metric name".into());
    }
    let mut labels = Labels::new();
    labels.insert(METRIC_NAME.into(), name.to_string());
    let mut rest = line.get(name_end..).unwrap_or_default();
    if rest.starts_with('{') {
        rest = parse_labels(rest.get(1..).unwrap_or_default(), &mut labels)?;
    }
    let mut parts = rest.split_whitespace();
    let value = parts.next().ok_or("expected a value")?;
    let value = parse_go_float(value).ok_or_else(|| format!("bad value {value:?}"))?;
    let timestamp_ms = match parts.next() {
        Some(t) => Some(
            t.parse::<i64>()
                .map_err(|_| format!("bad timestamp {t:?}"))?,
        ),
        None => None,
    };
    if parts.next().is_some() {
        return Err("unexpected text after the timestamp".into());
    }
    labels.retain(|_, v| !v.is_empty());
    Ok(ScrapedSample {
        labels,
        value,
        timestamp_ms,
    })
}

/// Reads `name="value",...}` and returns what follows the `}`.
fn parse_labels<'a>(mut s: &'a str, labels: &mut Labels) -> Result<&'a str, String> {
    loop {
        s = s.trim_start();
        if let Some(after) = s.strip_prefix('}') {
            return Ok(after);
        }
        let end = s.find('=').ok_or("expected `=` in a label")?;
        let name = s.get(..end).unwrap_or_default().trim();
        if name.is_empty()
            || !name
                .chars()
                .enumerate()
                .all(|(i, c)| c != ':' && is_name_char(c, i == 0))
        {
            return Err(format!("bad label name {name:?}"));
        }
        s = s.get(end + 1..).unwrap_or_default().trim_start();
        let body = s
            .strip_prefix('"')
            .ok_or("expected `\"` to open a label value")?;
        let (value, after) = read_quoted(body)?;
        if labels.insert(name.to_string(), value).is_some() {
            return Err(format!("label {name:?} repeated"));
        }
        s = after.trim_start();
        if let Some(after) = s.strip_prefix(',') {
            s = after;
        } else if !s.starts_with('}') {
            return Err("expected `,` or `}` after a label".into());
        }
    }
}

fn read_quoted(s: &str) -> Result<(String, &str), String> {
    let mut out = String::new();
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Ok((out, s.get(i + 1..).unwrap_or_default())),
            '\\' => match chars.next() {
                Some((_, 'n')) => out.push('\n'),
                Some((_, '\\')) => out.push('\\'),
                Some((_, '"')) => out.push('"'),
                Some((_, other)) => {
                    out.push('\\');
                    out.push(other);
                }
                None => break,
            },
            c => out.push(c),
        }
    }
    Err("unterminated label value".into())
}

#[allow(unknown_lints, clippy::assert_is_empty)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_blok_metrics() {
        let body = "# HELP blok_workflow_runs_total Runs.\n# TYPE blok_workflow_runs_total counter\n\
            blok_workflow_runs_total{service=\"gw\",workflow=\"pay\",status=\"ok\"} 1\n\
            blok_step_duration_ms_bucket{service=\"gw\",le=\"+Inf\"} 3 1700000000000\n\
            blok_x{a=\"b\\\"c\\n\",} NaN\nup 1\n";
        let s = parse_exposition(body).unwrap();
        assert_eq!(s.len(), 4);
        assert_eq!(s[0].labels["status"], "ok");
        assert_eq!(s[1].labels["le"], "+Inf");
        assert_eq!(s[1].timestamp_ms, Some(1_700_000_000_000));
        assert_eq!(s[2].labels["a"], "b\"c\n");
        assert!(s[2].value.is_nan());
        assert_eq!(s[3].labels[METRIC_NAME], "up");
        assert!(parse_exposition("x{a=b} 1").is_err());
        assert!(parse_exposition("x 1 2 3").is_err());
        assert!(parse_exposition("{a=\"b\"} 1").is_err());
    }

    #[test]
    fn applies_target_labels() {
        let t: ScrapeTarget = serde_json::from_str(
            r#"{"job":"api","url":"http://api.internal:8080/metrics","labels":{"env":"prod"},"interval":"15s"}"#,
        )
        .unwrap();
        assert_eq!(t.interval, Duration::from_secs(15));
        assert_eq!(t.instance(), "api.internal:8080");
        let s = parse_exposition("m{job=\"x\",a=\"1\"} 2").unwrap();
        let out = t.apply(s, 1000);
        assert_eq!(out[0].labels["job"], "api");
        assert_eq!(out[0].labels["exported_job"], "x");
        assert_eq!(out[0].labels["env"], "prod");
        assert_eq!(out[0].t_ms, 1000);
        let r = t.report(1000, true, Duration::from_millis(250), 1);
        assert_eq!(r[0].labels[METRIC_NAME], "up");
        assert_eq!(r[1].value, 0.25);
        let gone = stale_markers(&[out[0].labels.clone()], &[], 2000);
        assert!(crate::model::is_stale(gone[0].value));
    }
}
