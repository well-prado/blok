//! What `serve --workers` sweeps (retention by time and size, compaction by key) and what
//! `blokctl stream ls | tail | reset` reads and moves (CLOUD-8). See [`crate::streams`].

use blok_domain::{BlokError, StreamTrigger};
use serde::Serialize;
use serde_json::{Value, json};

use crate::ports::{SqlGateway, SqlStatement};
use crate::stdlib_db::{cell, first_row, statement};
use crate::streams::{StreamRecord, int, records, text, u32_cell, u64_cell};
use crate::streams_source::{SourceState, list_sources};

/// How much a stream keeps. Several triggers on one stream keep the most any of them asks for:
/// the longest age, the most bytes, and compaction only when every one compacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Retention {
    pub max_age_ms: Option<u64>,
    pub max_bytes: Option<u64>,
    pub compact: bool,
}

impl Retention {
    /// What one trigger asks for.
    pub fn of(trigger: &StreamTrigger) -> Self {
        Self {
            max_age_ms: trigger.max_age_ms(),
            max_bytes: trigger.retention.as_ref().and_then(|r| r.max_bytes),
            compact: trigger.compact,
        }
    }

    /// What two triggers on one stream keep together: a bound only when both set one.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        let both = |a: Option<u64>, b: Option<u64>| a.zip(b).map(|(a, b)| a.max(b));
        Self {
            max_age_ms: both(self.max_age_ms, other.max_age_ms),
            max_bytes: both(self.max_bytes, other.max_bytes),
            compact: self.compact && other.compact,
        }
    }

    /// Whether it ever deletes anything.
    pub fn sweeps(&self) -> bool {
        self.max_age_ms.is_some() || self.max_bytes.is_some() || self.compact
    }
}

const BY_AGE: &str = "DELETE FROM blok_stream_records WHERE stream = $1 AND appended_at_ms < $2";

/// Every keyed record a newer record of its key in its partition replaces.
const COMPACT: &str = "DELETE FROM blok_stream_records
    WHERE stream = $1 AND record_key IS NOT NULL
      AND EXISTS (SELECT 1 FROM blok_stream_records newer
          WHERE newer.stream = blok_stream_records.stream
            AND newer.part = blok_stream_records.part
            AND newer.record_key = blok_stream_records.record_key
            AND newer.record_offset > blok_stream_records.record_offset)";

/// The oldest offset whose records, with every newer one, fit in `$3` bytes, and the newest.
const KEEP_FROM: &str = "SELECT
    (SELECT MIN(record_offset) FROM (
        SELECT record_offset,
               SUM(size_bytes) OVER (ORDER BY record_offset DESC) AS total
        FROM blok_stream_records WHERE stream = $1 AND part = $2) kept
     WHERE total <= $3) AS keep_from,
    (SELECT MAX(record_offset) FROM blok_stream_records WHERE stream = $1 AND part = $2) AS newest";

const BEFORE: &str =
    "DELETE FROM blok_stream_records WHERE stream = $1 AND part = $2 AND record_offset < $3";

/// Deletes what `retention` no longer keeps of `stream`; how many records it deleted. A group
/// whose next record was deleted goes on with the next one kept.
pub async fn sweep(
    db: &dyn SqlGateway,
    stream: &str,
    retention: &Retention,
    now_ms: u64,
) -> Result<u64, BlokError> {
    let mut deleted = 0;
    if let Some(age) = retention.max_age_ms {
        let cutoff = int(now_ms.saturating_sub(age));
        deleted += affected(db, BY_AGE, vec![json!(stream), json!(cutoff)]).await?;
    }
    if retention.compact {
        deleted += affected(db, COMPACT, vec![json!(stream)]).await?;
    }
    if let Some(bytes) = retention.max_bytes {
        let partitions = partitions(db, stream).await?;
        for part in 0..partitions {
            deleted += trim_partition(db, (stream, part), bytes).await?;
        }
    }
    Ok(deleted)
}

/// Deletes the oldest records of one partition until its values fit in `bytes` (the newest
/// record always stays).
async fn trim_partition(
    db: &dyn SqlGateway,
    (stream, part): (&str, u32),
    bytes: u64,
) -> Result<u64, BlokError> {
    let params = vec![json!(stream), json!(part), json!(int(bytes))];
    let done = db.run(&[statement(KEEP_FROM, params)]).await?;
    let Some(row) = first_row(&done, 0) else {
        return Ok(0);
    };
    let Some(keep) = cell(row, "keep_from").or_else(|| cell(row, "newest")) else {
        return Ok(0);
    };
    affected(db, BEFORE, vec![json!(stream), json!(part), json!(keep)]).await
}

async fn partitions(db: &dyn SqlGateway, stream: &str) -> Result<u32, BlokError> {
    let sql = "SELECT partitions FROM blok_streams WHERE name = $1";
    let done = db.run(&[statement(sql, vec![json!(stream)])]).await?;
    Ok(first_row(&done, 0).map_or(0, |row| u32_cell(row, "partitions")))
}

async fn affected(db: &dyn SqlGateway, sql: &str, params: Vec<Value>) -> Result<u64, BlokError> {
    let done = db.run(&[statement(sql, params)]).await?;
    Ok(done.first().map_or(0, |r| r.rows_affected))
}

/// One stream, as `blokctl stream ls` shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamState {
    pub name: String,
    pub partitions: u32,
    pub records: u64,
    pub bytes: u64,
    pub groups: Vec<GroupState>,
    /// The node that brings its records from a broker, if any (ADR 0061).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceState>,
}

/// One consumer group in one partition: where it is, how far behind, and who holds it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupState {
    pub group: String,
    pub partition: u32,
    pub next_offset: u64,
    /// The offset the partition's next append gets.
    pub head: u64,
    /// Records kept from `next_offset` on: what the group has still to run.
    pub lag: u64,
    pub owner: Option<String>,
    pub lease_until_ms: Option<u64>,
    /// Failed runs of the record at `next_offset`.
    pub attempts: u32,
    pub last_error: Option<Value>,
    /// How many times it was moved back: its records' runs since then are new ones.
    pub replays: u32,
}

const STREAMS: &str = "SELECT s.name, s.partitions, COUNT(r.record_offset) AS records,
        CAST(COALESCE(SUM(r.size_bytes), 0) AS BIGINT) AS bytes
    FROM blok_streams s LEFT JOIN blok_stream_records r ON r.stream = s.name
    GROUP BY s.name, s.partitions ORDER BY s.name";

const GROUPS: &str = "SELECT o.stream, o.grp, o.part, o.next_offset, o.owner, o.lease_until_ms,
        o.attempts, o.last_error_json, o.replays, COALESCE(h.next_offset, 0) AS head,
        (SELECT COUNT(*) FROM blok_stream_records r
         WHERE r.stream = o.stream AND r.part = o.part AND r.record_offset >= o.next_offset) AS lag
    FROM blok_stream_offsets o
    LEFT JOIN blok_stream_heads h ON h.stream = o.stream AND h.part = o.part
    ORDER BY o.stream, o.grp, o.part";

/// Every stream with its records, bytes and consumer groups.
pub async fn list(db: &dyn SqlGateway) -> Result<Vec<StreamState>, BlokError> {
    let done = db
        .run(&[
            statement(STREAMS, Vec::new()),
            statement(GROUPS, Vec::new()),
        ])
        .await?;
    let mut streams: Vec<StreamState> = done
        .first()
        .map(|r| r.rows.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|row| StreamState {
            name: text(row, "name").unwrap_or_default(),
            partitions: u32_cell(row, "partitions"),
            records: u64_cell(row, "records"),
            bytes: u64_cell(row, "bytes"),
            groups: Vec::new(),
            source: None,
        })
        .collect();
    let rows = done.get(1).map(|r| r.rows.as_slice()).unwrap_or_default();
    for row in rows {
        let stream = text(row, "stream").unwrap_or_default();
        let Some(state) = streams.iter_mut().find(|s| s.name == stream) else {
            continue;
        };
        state.groups.push(GroupState {
            group: text(row, "grp").unwrap_or_default(),
            partition: u32_cell(row, "part"),
            next_offset: u64_cell(row, "next_offset"),
            head: u64_cell(row, "head"),
            lag: u64_cell(row, "lag"),
            owner: text(row, "owner"),
            lease_until_ms: cell(row, "lease_until_ms").and_then(|n| u64::try_from(n).ok()),
            attempts: u32_cell(row, "attempts"),
            last_error: text(row, "last_error_json").and_then(|e| serde_json::from_str(&e).ok()),
            replays: u32_cell(row, "replays"),
        });
    }
    let mut sources = list_sources(db).await?;
    for state in &mut streams {
        state.source = sources.remove(&state.name);
    }
    Ok(streams)
}

const TAIL: &str = "SELECT part, record_offset, record_id, record_key, value_json, appended_at_ms
    FROM blok_stream_records
    WHERE stream = $1 AND ($2 < 0 OR part = $2)
    ORDER BY appended_at_ms DESC, record_offset DESC LIMIT $3";

/// The newest `limit` records of the stream (of one partition, when given), oldest first.
pub async fn tail(
    db: &dyn SqlGateway,
    stream: &str,
    partition: Option<u32>,
    limit: u32,
) -> Result<Vec<StreamRecord>, BlokError> {
    let part = partition.map_or(-1, i64::from);
    let params = vec![json!(stream), json!(part), json!(limit)];
    let done = db.run(&[statement(TAIL, params)]).await?;
    let mut found = records(stream, None, &done)?;
    found.reverse();
    Ok(found)
}

/// Where `blokctl stream reset` moves a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamReset {
    /// The oldest record kept: the group runs every record again.
    Earliest,
    /// The next record appended: the group skips everything there is.
    Latest,
    /// This offset (in each partition reset).
    Offset(u64),
    /// The first record appended at or after this time (ms since 1970).
    Time(u64),
}

const HEAD_OF_ROW: &str = "(SELECT h.next_offset FROM blok_stream_heads h
    WHERE h.stream = blok_stream_offsets.stream AND h.part = blok_stream_offsets.part)";

/// Moves `group` of `stream` (one partition, or all) and drops its holder, so the worker that
/// held it reads the new offset; moved back, its records run as new runs (BLOK-496). How many partitions moved (0: the group has no offset yet).
pub async fn reset(
    db: &dyn SqlGateway,
    (stream, group): (&str, &str),
    to: StreamReset,
    partition: Option<u32>,
    now_ms: u64,
) -> Result<u64, BlokError> {
    let (target, extra) = match to {
        StreamReset::Earliest => ("0".to_owned(), None),
        StreamReset::Latest => (format!("COALESCE({HEAD_OF_ROW}, 0)"), None),
        StreamReset::Offset(n) => ("$5".to_owned(), Some(int(n))),
        StreamReset::Time(at) => (
            format!(
                "COALESCE((SELECT MIN(r.record_offset) FROM blok_stream_records r
                    WHERE r.stream = blok_stream_offsets.stream
                      AND r.part = blok_stream_offsets.part AND r.appended_at_ms >= $5),
                  {HEAD_OF_ROW}, 0)"
            ),
            Some(int(at)),
        ),
    };
    let sql = format!(
        "UPDATE blok_stream_offsets SET next_offset = {target}, owner = NULL,
            replays = replays + CASE WHEN {target} < next_offset THEN 1 ELSE 0 END,
            lease_until_ms = NULL, attempts = 0, last_error_json = NULL, updated_at_ms = $3
         WHERE stream = $1 AND grp = $2 AND ($4 < 0 OR part = $4)"
    );
    let mut params = vec![
        json!(stream),
        json!(group),
        json!(int(now_ms)),
        json!(partition.map_or(-1, i64::from)),
    ];
    params.extend(extra.map(|n| json!(n)));
    let done = db
        .run(&[SqlStatement {
            sql,
            params,
            expect: None,
        }])
        .await?;
    Ok(done.first().map_or(0, |r| r.rows_affected))
}
