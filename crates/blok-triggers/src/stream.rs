//! The `stream` trigger's consumer (CLOUD-8): one run per record, in offset order per partition,
//! for one consumer group. A worker holds a partition by a lease on the group's offset row, runs
//! each record as the run `stream:<stream>:<group>:<partition>:<offset>`, and moves the offset
//! past the record only once that run succeeded. A failed run keeps the offset where it is: the
//! record runs again after a backoff, and nothing after it runs before it does. With the
//! trigger's `maxAttempts` that ends (BLOK-251): the record goes to the stream `<name>.dead`, with
//! its error, and the offset moves past it.
//!
//! A record that kills the process fails without a word (BLOK-252). So the first record a worker
//! runs on a partition it just took is counted before it runs: after a crash that is the record
//! the crash cut short. One write per takeover, none per record.
//!
//! After a crash (`kill -9`) the offset row still names the record in flight; once the lease runs
//! out another worker (or the restarted one) runs that record again, as the same run, so the
//! steps it had finished replay from the journal instead of running twice. Every record before
//! it was committed, none after it was started: none is lost, at most that one is redelivered.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use blok_domain::{BlokError, CODE_LEASE_LOST, StreamStart, StreamTrigger};
use blok_engine::streams::{
    Append, Held, Holder, StreamRecord, append, claim, commit, join_group, record_failure,
    record_start, register, release,
};
use blok_engine::streams_tier::{SegmentTier, fetch_spanning};
use blok_engine::{
    CODE_RUN_RETRYING, CallOptions, Clock, Engine, NextAttempt, RUN_MAX_ATTEMPTS, SqlGateway,
    jitter_permille, next_attempt, run_never_ended,
};
use serde_json::{Value, json};

/// How long a worker holds a partition without renewing it: a crashed holder's partition is
/// taken over after this.
pub const STREAM_LEASE_MS: u64 = 20_000;
/// Records read from a partition at a time.
const BATCH: u32 = 64;
/// The longest wait before a failed record runs again.
const BACKOFF_CAP_MS: u64 = 300_000;

/// What one poll of one partition did.
#[derive(Debug)]
pub enum PartitionPoll {
    /// Another worker holds the partition.
    NotHeld,
    /// Every record was delivered (`delivered` of them this poll, maybe 0).
    CaughtUp { delivered: usize },
    /// The record at `offset` failed (its `attempts`th failure): it runs again after
    /// [`retry_after_ms`], before any record after it.
    Failed {
        delivered: usize,
        offset: u64,
        attempts: u32,
        error: BlokError,
    },
    /// The record at `offset` failed for good (its `attempts`th failure) and is now in the dead
    /// stream (`maxAttempts`); the records after it run next.
    DeadLettered {
        delivered: usize,
        offset: u64,
        attempts: u32,
        error: BlokError,
    },
    /// The record's run is still held by a worker that stopped: try again shortly.
    Busy { delivered: usize },
    /// The partition went to another worker (lease ran out, or `blokctl stream reset`).
    Lost { delivered: usize },
}

/// Consumes one stream for one consumer group into one workflow.
pub struct StreamWorker {
    engine: Arc<Engine>,
    db: Arc<dyn SqlGateway>,
    clock: Arc<dyn Clock>,
    trigger: StreamTrigger,
    workflow_id: String,
    worker_id: String,
    lease_ms: u64,
    /// The file-segment tier (CLOUD-9): reads span it and the database.
    tier: Option<Arc<dyn SegmentTier>>,
    /// The partitions this worker holds and has run a record of, each with the offset it counted
    /// at its start and has not settled.
    counted: Mutex<BTreeMap<u32, Option<u64>>>,
}

impl std::fmt::Debug for StreamWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamWorker")
            .field("stream", &self.trigger.name)
            .field("group", &self.trigger.group)
            .field("workflow_id", &self.workflow_id)
            .finish_non_exhaustive()
    }
}

enum Delivery {
    Done,
    Failed(BlokError),
    Dead(BlokError),
    Busy,
    Lost,
}

impl StreamWorker {
    pub fn new(
        engine: Arc<Engine>,
        db: Arc<dyn SqlGateway>,
        clock: Arc<dyn Clock>,
        trigger: StreamTrigger,
        workflow_id: impl Into<String>,
        worker_id: impl Into<String>,
    ) -> Self {
        Self {
            engine,
            db,
            clock,
            trigger,
            workflow_id: workflow_id.into(),
            worker_id: worker_id.into(),
            lease_ms: STREAM_LEASE_MS,
            tier: None,
            counted: Mutex::default(),
        }
    }

    #[must_use]
    pub fn with_lease_ms(mut self, lease_ms: u64) -> Self {
        self.lease_ms = lease_ms.max(30);
        self
    }

    /// Reads the stream's older records from the file-segment tier too (CLOUD-9).
    #[must_use]
    pub fn with_tier(mut self, tier: Option<Arc<dyn SegmentTier>>) -> Self {
        self.tier = tier;
        self
    }

    pub fn trigger(&self) -> &StreamTrigger {
        &self.trigger
    }

    /// Declares the stream (its partitions) and the group's offsets; answers the stream's
    /// partitions, which may be more than the trigger asks for.
    pub async fn start(&self) -> Result<u32, BlokError> {
        let now = self.clock.now_ms();
        let t = &self.trigger;
        let partitions = register(self.db.as_ref(), &t.name, t.partition_count(), now).await?;
        let from = t.from.unwrap_or(StreamStart::Earliest);
        join_group(self.db.as_ref(), (&t.name, &t.group), partitions, from, now).await?;
        Ok(partitions)
    }

    fn holder(&self, partition: u32) -> Holder<'_> {
        Holder {
            stream: &self.trigger.name,
            group: &self.trigger.group,
            partition,
            owner: &self.worker_id,
            replays: 0,
        }
    }

    /// Takes (or renews) the partition for this worker; None when another holds it, or the
    /// workflow is paused.
    async fn take(&self, h: &Holder<'_>, now: u64) -> Result<Option<Held>, BlokError> {
        if self.engine.is_paused(&self.workflow_id).await {
            return Ok(None);
        }
        claim(self.db.as_ref(), h, self.lease_ms, now).await
    }

    /// Takes (or renews) the partition and runs its records in order, until it is caught up, a
    /// record fails, or the partition is lost.
    pub async fn poll(&self, partition: u32) -> Result<PartitionPoll, BlokError> {
        let mut h = self.holder(partition);
        let now = self.clock.now_ms();
        let Some(held) = self.take(&h, now).await? else {
            self.settled(partition, None);
            return Ok(PartitionPoll::NotHeld);
        };
        h.replays = held.replays;
        let records = fetch_spanning(
            self.db.as_ref(),
            self.tier.as_deref(),
            (h.stream, partition),
            held.next_offset,
            BATCH,
        )
        .await?;
        let mut renewed = now;
        let mut delivered = 0;
        for record in records {
            if delivered > 0 && self.engine.is_paused(&self.workflow_id).await {
                break;
            }
            let now = self.clock.now_ms();
            if now.saturating_sub(renewed) >= self.lease_ms / 3 {
                if claim(self.db.as_ref(), &h, self.lease_ms, now)
                    .await?
                    .is_none()
                {
                    self.settled(partition, None);
                    return Ok(PartitionPoll::Lost { delivered });
                }
                renewed = now;
            }
            // The count the claim read is that of the first record left.
            let before = if delivered == 0 { held.attempts } else { 0 };
            let offset = record.offset;
            let Some(attempts) = self.count_start(&h, offset, before).await? else {
                return Ok(PartitionPoll::Lost { delivered });
            };
            let delivery = self.deliver(&h, &record, attempts).await?;
            self.settled(partition, Some(&delivery));
            match delivery {
                Delivery::Done => delivered += 1,
                Delivery::Busy => return Ok(PartitionPoll::Busy { delivered }),
                Delivery::Lost => return Ok(PartitionPoll::Lost { delivered }),
                Delivery::Failed(error) => {
                    return Ok(PartitionPoll::Failed {
                        delivered,
                        offset,
                        attempts,
                        error,
                    });
                }
                Delivery::Dead(error) => {
                    return Ok(PartitionPoll::DeadLettered {
                        delivered,
                        offset,
                        attempts,
                        error,
                    });
                }
            }
        }
        Ok(PartitionPoll::CaughtUp { delivered })
    }

    /// Which attempt of the record at `offset` comes now, `before` being the count in the
    /// database. On a partition this worker just took, the count is written first; None when the
    /// partition went to another worker.
    async fn count_start(
        &self,
        h: &Holder<'_>,
        offset: u64,
        before: u32,
    ) -> Result<Option<u32>, BlokError> {
        let known = self.counted().get(&h.partition).copied();
        let attempts = before.saturating_add(1);
        match known {
            // Counted by an earlier poll that found its run still held.
            Some(Some(at)) if at == offset => return Ok(Some(before)),
            Some(_) => return Ok(Some(attempts)),
            None => {}
        }
        if !record_start(self.db.as_ref(), h, attempts, self.clock.now_ms()).await? {
            return Ok(None);
        }
        self.counted().insert(h.partition, Some(offset));
        Ok(Some(attempts))
    }

    /// Notes how a record's delivery ended; None when the partition is not held.
    fn settled(&self, partition: u32, delivery: Option<&Delivery>) {
        match delivery {
            None | Some(Delivery::Lost) => self.counted().remove(&partition),
            Some(Delivery::Busy) => None,
            Some(_) => self.counted().insert(partition, None),
        };
    }

    fn counted(&self) -> std::sync::MutexGuard<'_, BTreeMap<u32, Option<u64>>> {
        self.counted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs one record and settles the group's offset by how its run ended.
    /// `attempts` counts this one.
    async fn deliver(
        &self,
        h: &Holder<'_>,
        record: &StreamRecord,
        attempts: u32,
    ) -> Result<Delivery, BlokError> {
        let payload = request_of(h, record);
        let run_id = run_id(h, record.offset);
        let never_ended = || run_never_ended(&run_id, attempts.into(), None);
        // A step's own `retries` may allow the run more (BLOK-377).
        let starts = self.engine.step_attempts(&self.workflow_id);
        let next = |max: u32| next_attempt(attempts.into(), max.max(starts).into());
        let unwinding = match self.trigger.max_attempts.map_or(NextAttempt::Run, next) {
            NextAttempt::Run => None,
            NextAttempt::Unwind => Some(never_ended().to_string()),
            NextAttempt::GiveUp => {
                let error = never_ended();
                self.note_stuck(h, record, attempts, &error).await;
                return self.give_up(h, record, attempts, error).await;
            }
        };
        // One run per record: a retry replays it, so the steps it finished do not run again. The
        // worker retries it itself, so the engine never hands it to the run claimer.
        let opts = CallOptions {
            run_id: Some(run_id),
            unwinding,
            caller_retries: Some(self.trigger.max_attempts.unwrap_or(u32::MAX)),
            started_by: Some("stream"),
            ..CallOptions::default()
        };
        let call = self
            .engine
            .call_with_options(&self.workflow_id, payload, opts);
        let outcome = tokio::select! {
            out = call => out,
            () = self.keep_partition(h) => return Ok(Delivery::Lost),
        };
        let now = self.clock.now_ms();
        // A record whose run somebody stopped is behind the group, like one that succeeded.
        let settled = outcome
            .as_ref()
            .map_or_else(BlokError::cancels_run, |_| true);
        let (false, Err(error)) = (settled, outcome) else {
            let moved = commit(self.db.as_ref(), h, record.offset, now).await?;
            return Ok(if moved {
                Delivery::Done
            } else {
                Delivery::Lost
            });
        };
        if held_elsewhere(&error) {
            return Ok(Delivery::Busy);
        }
        // `run_retrying`: the engine gave the run back for another try, past the last attempt too
        // when only the stop of this process cut it (BLOK-308).
        let ended = error.code != CODE_RUN_RETRYING;
        let given_up = |max: u32| !error.retryable || (ended && attempts >= max);
        if self.trigger.max_attempts.is_some_and(given_up) {
            return self.give_up(h, record, attempts, error).await;
        }
        // Without `maxAttempts` it is tried without end, so nobody would ever hear.
        if self.trigger.max_attempts.is_none() && u64::from(attempts) == RUN_MAX_ATTEMPTS {
            self.note_stuck(h, record, attempts, &error).await;
        }
        let detail =
            json!({ "code": error.code, "message": error.message, "offset": record.offset });
        if !record_failure(self.db.as_ref(), h, attempts, &detail, now).await? {
            return Ok(Delivery::Lost);
        }
        Ok(Delivery::Failed(error))
    }

    /// Moves a record that failed for good to the dead stream, then the offset past it. The copy
    /// has its run's id, so a crash between the two writes it once.
    async fn give_up(
        &self,
        h: &Holder<'_>,
        record: &StreamRecord,
        attempts: u32,
        error: BlokError,
    ) -> Result<Delivery, BlokError> {
        let now = self.clock.now_ms();
        let value = json!({
            "stream": record.stream,
            "group": h.group,
            "partition": record.partition,
            "offset": record.offset,
            "recordId": record.id,
            "key": record.key,
            "value": record.value,
            "attempts": attempts,
            "error": { "code": error.code, "message": error.message },
        });
        let dead = Append {
            stream: &self.trigger.dead_stream(),
            id: &run_id(h, record.offset),
            key: record.key.as_deref(),
            partition: None,
            value: &value,
            now_ms: now,
        };
        append(self.db.as_ref(), &dead).await?;
        let moved = commit(self.db.as_ref(), h, record.offset, now).await?;
        Ok(if moved {
            Delivery::Dead(error)
        } else {
            Delivery::Lost
        })
    }

    /// A workflow that hears of failures starts (ADR 0075).
    async fn note_stuck(
        &self,
        h: &Holder<'_>,
        record: &StreamRecord,
        attempts: u32,
        error: &BlokError,
    ) {
        let run_id = run_id(h, record.offset);
        self.engine
            .note_stuck(&run_id, &self.workflow_id, error, attempts)
            .await;
    }

    /// Renews the partition every third of its lease while a record runs; returns when the
    /// partition is lost, which stops the record's run.
    async fn keep_partition(&self, h: &Holder<'_>) {
        let every = std::time::Duration::from_millis((self.lease_ms / 3).max(10));
        loop {
            tokio::time::sleep(every).await;
            let now = self.clock.now_ms();
            if let Ok(None) = claim(self.db.as_ref(), h, self.lease_ms, now).await {
                return;
            }
        }
    }

    /// Lets the partition go (a worker that stops), so another takes it at once.
    pub async fn release(&self, partition: u32) -> Result<(), BlokError> {
        release(self.db.as_ref(), &self.holder(partition)).await
    }
}

/// The run of the record at `offset`: the same one each time it is tried, and a new one after the
/// group was moved back.
pub fn run_id(h: &Holder<'_>, offset: u64) -> String {
    let id = format!("stream:{}:{}:{}:{offset}", h.stream, h.group, h.partition);
    match h.replays {
        0 => id,
        n => format!("{id}:replay-{n}"),
    }
}

/// How long to wait before a record that failed `attempts` times runs again:
/// `min(2^(attempts-1) × 500 ms, 5 min)`, times a random half to whole.
pub fn retry_after_ms(attempts: u32) -> u64 {
    let base = 500_u64
        .saturating_mul(1_u64 << attempts.saturating_sub(1).min(20))
        .min(BACKOFF_CAP_MS);
    base.saturating_mul(jitter_permille()) / 1_000
}

/// The request a record's run reads.
fn request_of(h: &Holder<'_>, record: &StreamRecord) -> Value {
    json!({
        "body": record.value,
        "params": {
            "stream": record.stream,
            "group": h.group,
            "partition": record.partition,
            "offset": record.offset,
            "key": record.key,
            "recordId": record.id,
            "appendedAt": record.appended_at_ms,
        }
    })
}

/// The record's run is held by another execution (a worker that stopped, until its lease runs
/// out): refused at its start, or stopped when its lease went elsewhere.
fn held_elsewhere(error: &BlokError) -> bool {
    let cause = || -> Option<Value> {
        let details = error.extra.as_ref()?.details.as_ref()?;
        details.get("cause").cloned()
    };
    error.code == CODE_LEASE_LOST
        || (error.code == CODE_RUN_RETRYING
            && cause().as_ref().and_then(Value::as_str) == Some(CODE_LEASE_LOST))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
