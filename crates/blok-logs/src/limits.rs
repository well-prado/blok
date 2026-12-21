//! Retention and the disk cap of a team, and the events their enforcement records.

use serde::{Deserialize, Serialize};

/// A team's limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// Days of logs kept: a day index older than `today - retention_days` is deleted.
    pub retention_days: u32,
    /// Bytes on disk (raw log and indexes); past it the oldest closed day is deleted first.
    pub disk_cap_bytes: u64,
}

impl Default for Limits {
    /// ADR 0048's proposed free tier: 7 days and 5 GB.
    fn default() -> Self {
        Limits {
            retention_days: 7,
            disk_cap_bytes: 5 * 1024 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitKind {
    /// A day older than the retention was deleted.
    Retention,
    /// A closed day was deleted to get under the disk cap.
    DiskCap,
    /// The team is over its cap with only today's index left: ingest refuses until it is under.
    OverCap,
}

/// One enforcement event. Each is also logged (tracing `warn`) and ingested into the team's own
/// logs (`app:blok-logs`), so it shows in Studio next to the lines it is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitEvent {
    pub team: String,
    pub kind: LimitKind,
    /// The day deleted (`YYYY-MM-DD`); empty for [`LimitKind::OverCap`].
    pub day: String,
    /// Bytes freed by the deletion, or the team's usage for [`LimitKind::OverCap`].
    pub bytes: u64,
    /// When it happened (ns).
    pub at_ns: i64,
}

impl LimitKind {
    /// The `snake_case` name, as serialized and as the `event` label of the recorded line.
    pub fn as_str(self) -> &'static str {
        match self {
            LimitKind::Retention => "retention",
            LimitKind::DiskCap => "disk_cap",
            LimitKind::OverCap => "over_cap",
        }
    }
}

impl LimitEvent {
    pub fn message(&self) -> String {
        match self.kind {
            LimitKind::Retention => {
                format!(
                    "deleted logs of {} (older than the retention), {} bytes",
                    self.day, self.bytes
                )
            }
            LimitKind::DiskCap => {
                format!(
                    "deleted logs of {} to stay under the disk cap, {} bytes",
                    self.day, self.bytes
                )
            }
            LimitKind::OverCap => {
                format!(
                    "over the disk cap with {} bytes and no closed day to delete: ingest refused",
                    self.bytes
                )
            }
        }
    }
}
