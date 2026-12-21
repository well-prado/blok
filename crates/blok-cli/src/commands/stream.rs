//! `blokctl stream ls | tail | reset` (CLOUD-8): the app's streams with each consumer group's
//! offset and lag, the newest records of a stream, and moving a group (replay from the start, an
//! offset or a time, or skip to the end). They read the database `migrate` reads: `--db`, else
//! `DATABASE_URL`, else `.blok/dev.sqlite`.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::{BlokError, parse_rfc3339_ms};
use blok_engine::SqlGateway;
use blok_engine::streams::{StreamReset, StreamState, list, reset, tail};
use serde_json::json;

use super::migrate::open;

/// How many records `stream tail` shows when not told.
pub const TAIL_LIMIT: u32 = 20;

/// `blokctl stream ls [--db <url>] [--json]`.
pub async fn cmd_stream_ls(
    project_dir: &Path,
    db: Option<&str>,
    as_json: bool,
) -> Result<String, BlokError> {
    let (store, label) = open(project_dir, db).await?;
    let streams = list(&store as &dyn SqlGateway).await;
    store.close().await;
    let streams = streams?;
    if as_json {
        return Ok(format!("{}\n", json!({ "streams": streams })));
    }
    Ok(render_streams(&label, &streams))
}

fn render_streams(label: &str, streams: &[StreamState]) -> String {
    if streams.is_empty() {
        return format!("No streams ({label}).\n");
    }
    let mut out = format!("Streams ({label}):\n");
    for s in streams {
        let _ = writeln!(
            out,
            "  {}  {} partition(s)  {} record(s)  {} byte(s)",
            s.name, s.partitions, s.records, s.bytes
        );
        for g in &s.groups {
            let error = g
                .last_error
                .as_ref()
                .and_then(|e| e.get("code"))
                .and_then(|c| c.as_str())
                .map_or_else(String::new, |code| {
                    format!("  failing: {code} ({} attempt(s))", g.attempts)
                });
            let _ = writeln!(
                out,
                "    group {:<20} partition {:>3}  offset {:>8}  head {:>8}  lag {:>6}  {}{error}",
                g.group,
                g.partition,
                g.next_offset,
                g.head,
                g.lag,
                g.owner.as_deref().unwrap_or("-"),
            );
        }
    }
    out
}

/// `blokctl stream tail <stream> [--partition N] [--limit N] [--db <url>] [--json]`.
pub async fn cmd_stream_tail(
    project_dir: &Path,
    stream: &str,
    (partition, limit): (Option<u32>, u32),
    (db, as_json): (Option<&str>, bool),
) -> Result<String, BlokError> {
    let (store, label) = open(project_dir, db).await?;
    let records = tail(&store as &dyn SqlGateway, stream, partition, limit.max(1)).await;
    store.close().await;
    let records = records?;
    if as_json {
        return Ok(format!("{}\n", json!({ "records": records })));
    }
    if records.is_empty() {
        return Ok(format!("No records in stream \"{stream}\" ({label}).\n"));
    }
    let mut out = format!("Stream \"{stream}\" ({label}), oldest first:\n");
    for r in &records {
        let key = r.key.as_deref().unwrap_or("-");
        let _ = writeln!(
            out,
            "  {}:{}  key {key}  {}",
            r.partition, r.offset, r.value
        );
    }
    Ok(out)
}

/// Where `stream reset` moves a group: exactly one of these.
#[derive(Debug, Clone, Default)]
pub struct ResetTarget {
    pub earliest: bool,
    pub latest: bool,
    pub offset: Option<u64>,
    /// RFC 3339.
    pub time: Option<String>,
}

impl ResetTarget {
    fn parse(&self) -> Result<StreamReset, BlokError> {
        let bad = |msg: &str| BlokError::invalid_input(msg, "cli.stream");
        let given = [
            self.earliest,
            self.latest,
            self.offset.is_some(),
            self.time.is_some(),
        ];
        if given.iter().filter(|g| **g).count() != 1 {
            return Err(bad(
                "Say where to move the group: one of --earliest, --latest, --to-offset N or --to-time <RFC 3339>.",
            ));
        }
        if let Some(at) = &self.time {
            return parse_rfc3339_ms(at)
                .map(StreamReset::Time)
                .map_err(|e| bad(&e));
        }
        Ok(match self.offset {
            Some(n) => StreamReset::Offset(n),
            None if self.latest => StreamReset::Latest,
            None => StreamReset::Earliest,
        })
    }
}

/// `blokctl stream reset <stream> <group> (--earliest | --latest | --to-offset N | --to-time T)
/// [--partition N] [--db <url>]`.
pub async fn cmd_stream_reset(
    project_dir: &Path,
    (stream, group): (&str, &str),
    target: &ResetTarget,
    (partition, db): (Option<u32>, Option<&str>),
) -> Result<String, BlokError> {
    let to = target.parse()?;
    let (store, label) = open(project_dir, db).await?;
    let now = super::queue::now_ms();
    let moved = reset(
        &store as &dyn SqlGateway,
        (stream, group),
        to,
        partition,
        now,
    )
    .await;
    store.close().await;
    let moved = moved?;
    if moved == 0 {
        return Err(BlokError::invalid_input(
            format!(
                "Group \"{group}\" of stream \"{stream}\" has no offset{} ({label}); it gets one when its workflow's worker starts (serve --workers).",
                partition.map_or_else(String::new, |p| format!(" in partition {p}"))
            ),
            "cli.stream",
        ));
    }
    Ok(format!(
        "Moved group \"{group}\" of stream \"{stream}\" in {moved} partition(s) ({label}); its workers read from there at their next poll, and the record in flight, if any, may still finish.\n"
    ))
}
