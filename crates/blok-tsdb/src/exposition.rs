//! Parser of the Prometheus text exposition format (version 0.0.4, and the sample lines of
//! `OpenMetrics` text).
//!
//! `# HELP`, `# TYPE`, other comments and `# EOF` are skipped: a histogram's `_bucket` (with
//! its `le` label), `_sum` and `_count`, and a summary's quantiles and `_sum`/`_count` are plain
//! series, as Prometheus stores them. Label values unescape `\\`, `\"` and `\n`. Values accept
//! `NaN`, `+Inf`, `-Inf` and any float; an optional integer timestamp (ms) follows the value; an
//! `OpenMetrics` exemplar (`# {..} v`) after them is ignored. One bad line fails the whole parse,
//! as a failed scrape stores nothing in Prometheus.

use crate::error::TsdbError;
use crate::model::{Labels, METRIC_NAME};

/// One parsed sample: labels (with `__name__`), value and the exposed timestamp, if any.
pub type ExpositionSample = (Labels, f64, Option<i64>);

/// Parses a whole exposition body.
pub fn parse_exposition(text: &str) -> Result<Vec<ExpositionSample>, TsdbError> {
    let mut out = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let sample = parse_line(line).map_err(|reason| TsdbError::Parse {
            line: index + 1,
            reason,
        })?;
        out.push(sample);
    }
    Ok(out)
}

fn parse_line(line: &str) -> Result<ExpositionSample, String> {
    let name_end = line
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':'))
        .unwrap_or(line.len());
    let name = &line[..name_end];
    if !is_metric_name(name) {
        return Err(format!("invalid metric name `{name}`"));
    }
    let mut labels = Labels::new();
    labels.insert(METRIC_NAME.to_owned(), name.to_owned());
    let mut rest = line[name_end..].trim_start();
    if let Some(after) = rest.strip_prefix('{') {
        rest = parse_labels(after, &mut labels)?.trim_start();
    }
    // Labels are parsed, so a `#` left here starts an `OpenMetrics` exemplar: ignore it.
    let sample_part = rest.split('#').next().unwrap_or("");
    let mut fields = sample_part.split_whitespace();
    let value = fields
        .next()
        .ok_or_else(|| "missing value".to_owned())
        .and_then(parse_value)?;
    let timestamp = fields.next().map(parse_timestamp).transpose()?;
    match fields.next() {
        None => Ok((labels, value, timestamp)),
        Some(tok) => Err(format!("unexpected `{tok}` after the sample")),
    }
}

/// Parses `name="value",...}` and returns what follows the closing brace.
fn parse_labels<'a>(mut s: &'a str, labels: &mut Labels) -> Result<&'a str, String> {
    loop {
        s = s.trim_start();
        if let Some(after) = s.strip_prefix('}') {
            return Ok(after);
        }
        let name_end = s
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .ok_or_else(|| "unterminated label set".to_owned())?;
        let name = &s[..name_end];
        if !is_label_name(name) {
            return Err(format!("invalid label name `{name}`"));
        }
        s = s[name_end..].trim_start();
        s = s
            .strip_prefix('=')
            .ok_or_else(|| format!("expected `=` after label `{name}`"))?
            .trim_start();
        s = s
            .strip_prefix('"')
            .ok_or_else(|| format!("expected `\"` to open label `{name}`"))?;
        let (value, after) = parse_quoted(s)?;
        if name == METRIC_NAME || labels.insert(name.to_owned(), value).is_some() {
            return Err(format!("duplicate label `{name}`"));
        }
        s = after.trim_start();
        if let Some(after) = s.strip_prefix(',') {
            s = after;
        } else if !s.starts_with('}') {
            return Err("expected `,` or `}` in the label set".to_owned());
        }
    }
}

/// Reads an escaped label value up to its closing quote.
fn parse_quoted(s: &str) -> Result<(String, &str), String> {
    let mut value = String::new();
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Ok((value, &s[i + 1..])),
            '\\' => match chars.next() {
                Some((_, 'n')) => value.push('\n'),
                Some((_, '\\')) => value.push('\\'),
                Some((_, '"')) => value.push('"'),
                Some((_, other)) => {
                    value.push('\\');
                    value.push(other);
                }
                None => break,
            },
            other => value.push(other),
        }
    }
    Err("unterminated label value".to_owned())
}

fn parse_value(tok: &str) -> Result<f64, String> {
    match tok {
        "NaN" => Ok(f64::NAN),
        "+Inf" | "Inf" => Ok(f64::INFINITY),
        "-Inf" => Ok(f64::NEG_INFINITY),
        _ => tok
            .parse::<f64>()
            .map_err(|_| format!("invalid value `{tok}`")),
    }
}

fn parse_timestamp(tok: &str) -> Result<i64, String> {
    tok.parse::<i64>()
        .map_err(|_| format!("invalid timestamp `{tok}`"))
}

fn is_metric_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == ':')
}

fn is_label_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
}
