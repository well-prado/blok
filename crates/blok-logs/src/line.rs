//! One log line, as ingested and as returned by a search.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The longest label key or value kept, in bytes; longer ones are cut at a character boundary.
pub const LABEL_MAX_BYTES: usize = 256;

/// The most labels kept per line; past it the rest are dropped (sorted by key, so the same ones).
pub const LABELS_MAX: usize = 64;

/// A normalized log line: what the index holds, whatever format it arrived in.
///
/// Empty strings mean "not set" for every keyword field.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LogLine {
    /// When the line was written, in nanoseconds since the Unix epoch (UTC).
    pub time_ns: i64,
    /// Lowercase level: `trace`, `debug`, `info`, `warn`, `error`, `fatal`, or what the line said.
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub message: String,
    /// The app or service that wrote the line (`app`, `service`, `project`, OTLP `service.name`).
    #[serde(default)]
    pub app: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub replica: String,
    /// Where the line came from (`console`, `system`, a drain's `source`).
    #[serde(default)]
    pub source: String,
    /// Lowercase hex.
    #[serde(default)]
    pub trace_id: String,
    #[serde(default)]
    pub span_id: String,
    #[serde(default)]
    pub run_id: String,
    /// Every other scalar field of the line (or OTLP attribute), searchable as `label:"k=v"`.
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// The line as it arrived (an NDJSON line, or an OTLP log record as JSON); empty when it
    /// arrived as protobuf.
    #[serde(default)]
    pub raw: String,
}

/// A line found by a search, with the ingest sequence number that orders it within its team.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    pub seq: u64,
    pub line: LogLine,
}

/// Lowercases a level and folds the common spellings onto the six names.
pub fn normalize_level(level: &str) -> String {
    let lower = level.trim().to_ascii_lowercase();
    match lower.as_str() {
        "warning" => "warn".to_owned(),
        "err" | "critical" | "crit" | "alert" | "emerg" => "error".to_owned(),
        "panic" | "fatal" => "fatal".to_owned(),
        "information" | "notice" => "info".to_owned(),
        "verbose" => "trace".to_owned(),
        _ => lower,
    }
}

/// The level of an OTLP `severityNumber` (1-4 trace, 5-8 debug, 9-12 info, 13-16 warn,
/// 17-20 error, 21-24 fatal).
pub fn level_of_severity(number: i64) -> &'static str {
    match number {
        1..=4 => "trace",
        5..=8 => "debug",
        9..=12 => "info",
        13..=16 => "warn",
        17..=20 => "error",
        21..=24 => "fatal",
        _ => "",
    }
}

/// Cuts `text` to at most `max` bytes at a character boundary.
pub fn clip(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl LogLine {
    /// Adds a label, clipped to [`LABEL_MAX_BYTES`]; a line keeps at most [`LABELS_MAX`].
    pub fn add_label(&mut self, key: &str, value: &str) {
        if self.labels.len() >= LABELS_MAX || key.is_empty() {
            return;
        }
        self.labels.insert(
            clip(key, LABEL_MAX_BYTES).to_owned(),
            clip(value, LABEL_MAX_BYTES).to_owned(),
        );
    }
}
