//! The file-segment tier of streams (CLOUD-9): records past a count or older than an age move
//! from the database into append-only segment files, and reads by offset span both. This module
//! holds the port ([`SegmentTier`]) and the moves that use it; the files themselves live in an
//! adapter (`blok-store-sql`'s `segments`), so this ring stays free of file IO.
//!
//! A partition's records are always one run of offsets split in two: the tier holds every record
//! below its `next_offset` it still keeps, the database every record from there on. The mover
//! appends a prefix of the database's records to the tier first and deletes them from the
//! database after, so a crash between the two leaves copies in the database below the tier's
//! `next_offset`, which every read skips and the next move deletes.

use blok_domain::BlokError;
use serde::Serialize;
use serde_json::{Value, json};

use crate::ports::SqlGateway;
use crate::stdlib_db::{cell, first_row, statement};
use crate::streams::{StreamRecord, fetch, int};
use crate::streams_admin::{Retention, sweep};

/// The port of the segment files: one directory of append-only files per partition. Calls are
/// short blocking file operations (an fsync at most), made from the stream workers.
pub trait SegmentTier: Send + Sync {
    /// One past the newest offset the tier holds of the partition; 0 when it holds none.
    fn next_offset(&self, stream: &str, partition: u32) -> Result<u64, BlokError>;
    /// Appends records of one partition in offset order, skipping any below
    /// [`Self::next_offset`]; answers how many it wrote. They are durable when it returns, as
    /// far as the tier's fsync policy makes them.
    fn append(&self, records: &[StreamRecord]) -> Result<u64, BlokError>;
    /// Up to `limit` records of the partition from `from` on, in offset order.
    fn read(
        &self,
        stream: &str,
        partition: u32,
        from: u64,
        limit: usize,
    ) -> Result<Vec<StreamRecord>, BlokError>;
    /// Deletes whole segments: each whose newest record is older than `older_than_ms`, then the
    /// oldest while the partition's segments hold more than `max_bytes`.
    fn retain(
        &self,
        stream: &str,
        partition: u32,
        older_than_ms: Option<u64>,
        max_bytes: Option<u64>,
    ) -> Result<TierSwept, BlokError>;
    /// What the tier holds of the partition.
    fn stats(&self, stream: &str, partition: u32) -> Result<TierStats, BlokError>;
    /// The first offset appended at or after `at_ms`, when the tier holds one.
    fn offset_at_time(
        &self,
        stream: &str,
        partition: u32,
        at_ms: u64,
    ) -> Result<Option<u64>, BlokError>;
}

/// What a retention pass deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TierSwept {
    pub segments: u64,
    pub bytes: u64,
}

/// One partition's segments.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TierStats {
    pub segments: u64,
    pub bytes: u64,
    /// The oldest offset kept (none: no segment).
    pub first_offset: Option<u64>,
    pub next_offset: u64,
}

/// When records leave the database: past the newest `keep_records` of their partition, or once
/// older than `keep_age_ms`, whichever comes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierPolicy {
    pub keep_records: u64,
    pub keep_age_ms: Option<u64>,
    /// Records moved per statement.
    pub batch: u32,
}

impl Default for TierPolicy {
    fn default() -> Self {
        Self {
            keep_records: 10_000,
            keep_age_ms: None,
            batch: 1_000,
        }
    }
}

const HEAD_OF: &str = "SELECT next_offset FROM blok_stream_heads WHERE stream = $1 AND part = $2";

const MOVABLE: &str = "SELECT record_offset, record_id, record_key, value_json, appended_at_ms
    FROM blok_stream_records
    WHERE stream = $1 AND part = $2 AND record_offset >= $3
    ORDER BY record_offset ASC LIMIT $4";

const MOVED: &str = "DELETE FROM blok_stream_records
    WHERE stream = $1 AND part = $2 AND record_offset < $3";

/// Moves what `policy` no longer keeps in the database of one partition into the tier; how many
/// records it moved. Only a prefix moves (it stops at the first record the database keeps), so
/// the tier's offsets never pass one the database still holds.
pub async fn tier_out(
    db: &dyn SqlGateway,
    tier: &dyn SegmentTier,
    (stream, partition): (&str, u32),
    policy: &TierPolicy,
    now_ms: u64,
) -> Result<u64, BlokError> {
    let at = (json!(stream), json!(partition));
    let done = db
        .run(&[statement(HEAD_OF, vec![at.0.clone(), at.1.clone()])])
        .await?;
    let head = first_row(&done, 0)
        .and_then(|row| cell(row, "next_offset"))
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or(0);
    let by_count = head.saturating_sub(policy.keep_records);
    let cutoff = policy.keep_age_ms.map(|age| now_ms.saturating_sub(age));
    let mut moved = 0;
    loop {
        let next = tier.next_offset(stream, partition)?;
        drop_copies(db, (stream, partition), next).await?;
        let params = vec![
            at.0.clone(),
            at.1.clone(),
            json!(int(next)),
            json!(policy.batch.max(1)),
        ];
        let rows = db.run(&[statement(MOVABLE, params)]).await?;
        let found = crate::streams::records(stream, Some(partition), &rows)?;
        let take: Vec<StreamRecord> = found
            .iter()
            .take_while(|r| r.offset < by_count || cutoff.is_some_and(|c| r.appended_at_ms < c))
            .cloned()
            .collect();
        if take.is_empty() {
            return Ok(moved);
        }
        moved += tier.append(&take)?;
        if take.len() < found.len() || found.len() < policy.batch.max(1) as usize {
            let next = tier.next_offset(stream, partition)?;
            drop_copies(db, (stream, partition), next).await?;
            return Ok(moved);
        }
    }
}

/// Deletes the database's copies of what the tier already holds.
async fn drop_copies(
    db: &dyn SqlGateway,
    (stream, partition): (&str, u32),
    below: u64,
) -> Result<(), BlokError> {
    if below == 0 {
        return Ok(());
    }
    let params = vec![json!(stream), json!(partition), json!(int(below))];
    db.run(&[statement(MOVED, params)]).await?;
    Ok(())
}

/// Up to `limit` records of the partition from `from` on, from the tier and then the database.
/// A move between the two reads is caught: the database part is read again past it.
pub async fn fetch_spanning(
    db: &dyn SqlGateway,
    tier: Option<&dyn SegmentTier>,
    (stream, partition): (&str, u32),
    from: u64,
    limit: u32,
) -> Result<Vec<StreamRecord>, BlokError> {
    let Some(tier) = tier else {
        return fetch(db, (stream, partition), from, limit).await;
    };
    let want = limit as usize;
    for _ in 0..4 {
        let split = tier.next_offset(stream, partition)?;
        let mut found = if from < split {
            tier.read(stream, partition, from, want)?
        } else {
            Vec::new()
        };
        if found.len() >= want {
            return Ok(found);
        }
        let start = from.max(split);
        let left = u32::try_from(want - found.len()).unwrap_or(limit);
        let newer = fetch(db, (stream, partition), start, left).await?;
        if tier.next_offset(stream, partition)? <= start {
            found.extend(newer);
            return Ok(found);
        }
        if !found.is_empty() {
            return Ok(found);
        }
    }
    // Moves kept racing the reads: answer what the tier holds now; the caller polls again.
    tier.read(stream, partition, from, want)
}

const DB_BYTES: &str = "SELECT CAST(COALESCE(SUM(size_bytes), 0) AS BIGINT) AS bytes
    FROM blok_stream_records WHERE stream = $1 AND part = $2";

/// Retention over both tiers: the tier deletes whole segments older than `maxAge`, then the
/// oldest while segments and database together pass `maxBytes`; the database part is then swept
/// as without a tier (compaction touches the database only). How many records the database lost
/// and what the tier lost.
pub async fn sweep_spanning(
    db: &dyn SqlGateway,
    tier: Option<&dyn SegmentTier>,
    stream: &str,
    retention: &Retention,
    now_ms: u64,
) -> Result<(u64, TierSwept), BlokError> {
    let mut swept = TierSwept::default();
    if let Some(tier) = tier {
        let cutoff = retention.max_age_ms.map(|age| now_ms.saturating_sub(age));
        for partition in 0..partitions(db, stream).await? {
            let budget = match retention.max_bytes {
                Some(max) => Some(max.saturating_sub(db_bytes(db, stream, partition).await?)),
                None => None,
            };
            let one = tier.retain(stream, partition, cutoff, budget)?;
            swept.segments += one.segments;
            swept.bytes += one.bytes;
        }
    }
    let deleted = sweep(db, stream, retention, now_ms).await?;
    Ok((deleted, swept))
}

async fn db_bytes(db: &dyn SqlGateway, stream: &str, partition: u32) -> Result<u64, BlokError> {
    let params = vec![json!(stream), json!(partition)];
    let done = db.run(&[statement(DB_BYTES, params)]).await?;
    Ok(first_row(&done, 0)
        .and_then(|row| cell(row, "bytes"))
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or(0))
}

/// The stream's partitions (0 when it is not declared).
pub async fn partitions(db: &dyn SqlGateway, stream: &str) -> Result<u32, BlokError> {
    let sql = "SELECT partitions FROM blok_streams WHERE name = $1";
    let done = db.run(&[statement(sql, vec![json!(stream)])]).await?;
    Ok(first_row(&done, 0)
        .and_then(|row| cell(row, "partitions"))
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0))
}

/// The tier's part of `blokctl stream ls`: per partition, what its segments hold.
pub fn tier_state(
    tier: &dyn SegmentTier,
    stream: &str,
    partitions: u32,
) -> Result<Value, BlokError> {
    let mut parts = Vec::new();
    for p in 0..partitions {
        parts.push(json!({ "partition": p, "segments": tier.stats(stream, p)? }));
    }
    Ok(Value::Array(parts))
}
