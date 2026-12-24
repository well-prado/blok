//! `serve --workers` (and `dev --workers`) for workflows with a `stream` trigger (CLOUD-8): one
//! task per partition of each stream and group, which holds the partition while it can and runs
//! its records in order, and one task that sweeps the streams' retention every minute.
//!
//! With `BLOK_STREAM_SEGMENTS_DIR` set, the file-segment tier (CLOUD-9) is on: one more task
//! moves each partition's older records from the database into segment files there every few
//! seconds, the consumers read both, and retention deletes whole segments. See
//! [`segment_tier_from_env`] for its settings.

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use blok_domain::Workflow;
use blok_engine::streams::Retention;
use blok_engine::streams_tier::{SegmentTier, TierPolicy, partitions, sweep_spanning, tier_out};
use blok_engine::{Clock, Engine, SqlGateway, freeze};
use blok_store_sql::{FsyncPolicy, SegmentConfig, SegmentStore};
use blok_triggers::{PartitionPoll, StreamWorker, retry_after_ms};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// How often the streams' retention is swept.
const SWEEP_EVERY: Duration = Duration::from_mins(1);
/// How often records move from the database into the segment tier.
const TIER_EVERY: Duration = Duration::from_secs(5);
/// How long to wait for a record whose run another worker still holds.
const BUSY_WAIT: Duration = Duration::from_secs(1);

/// Starts every stream consumer of `workflows` and the retention sweep; the handle ends once
/// all of them stopped after `shutdown`, each partition let go for another replica.
pub fn spawn_stream_workers(
    engine: &Arc<Engine>,
    db: Arc<dyn SqlGateway>,
    workflows: &[(String, Workflow)],
    poll_ms: u64,
    shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    let worker_id = worker_id();
    let clock = Arc::clone(engine.clock());
    let period = Duration::from_millis(poll_ms.max(50));
    let has_streams = workflows
        .iter()
        .any(|(_, wf)| wf.trigger.as_ref().is_some_and(|t| t.stream.is_some()));
    let tier = if has_streams {
        match segment_tier_from_env() {
            Ok(tier) => tier,
            Err(why) => {
                // Without the tier its records would be skipped: consume nothing rather.
                eprintln!("[blok-worker] streams not consumed: {why}");
                return tokio::spawn(async {});
            }
        }
    } else {
        None
    };
    let shared: Option<Arc<dyn SegmentTier>> = tier
        .as_ref()
        .map(|(store, _)| Arc::clone(store) as Arc<dyn SegmentTier>);
    let workers: Vec<StreamWorker> = workflows
        .iter()
        .filter_map(|(id, wf)| {
            let trigger = wf.trigger.as_ref()?.stream.clone()?;
            Some(
                StreamWorker::new(
                    Arc::clone(engine),
                    Arc::clone(&db),
                    Arc::clone(&clock),
                    trigger,
                    id.clone(),
                    worker_id.clone(),
                )
                .with_tier(shared.clone()),
            )
        })
        .collect();
    let retention = retention_by_stream(&workers);
    let names: Vec<String> = workers
        .iter()
        .map(|w| w.trigger().name.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    tokio::spawn(async move {
        let mut tasks = Vec::new();
        for worker in workers {
            tasks.extend(start(worker, period, &shutdown).await);
        }
        if let Some((store, policy)) = tier {
            let mover = (Arc::clone(&db), Arc::clone(&clock), store, policy);
            tasks.push(spawn_tierer(mover, names, shutdown.clone()));
        }
        if !retention.is_empty() {
            tasks.push(spawn_sweeper((db, clock, shared), retention, shutdown));
        }
        for task in tasks {
            let _ = task.await;
        }
    })
}

/// A worker id unique across replicas (container PIDs are often all 1), ending in the PID.
fn worker_id() -> String {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    format!(
        "blok-stream-{:08x}-{}",
        hasher.finish() & 0xffff_ffff,
        std::process::id()
    )
}

/// What each stream keeps, merged over the triggers that read it.
fn retention_by_stream(workers: &[StreamWorker]) -> BTreeMap<String, Retention> {
    let mut by: BTreeMap<String, Retention> = BTreeMap::new();
    for worker in workers {
        let trigger = worker.trigger();
        let own = Retention::of(trigger);
        by.entry(trigger.name.clone())
            .and_modify(|r| *r = r.merge(own))
            .or_insert(own);
    }
    by.retain(|_, r| r.sweeps());
    by
}

/// Declares the worker's stream and group, then one task per partition.
async fn start(
    worker: StreamWorker,
    period: Duration,
    shutdown: &watch::Receiver<bool>,
) -> Vec<JoinHandle<()>> {
    let partitions = match worker.start().await {
        Ok(n) => n,
        Err(err) => {
            let t = worker.trigger();
            eprintln!(
                "[blok-worker] stream {} group {} did not start: {}",
                t.name, t.group, err.message
            );
            return Vec::new();
        }
    };
    let worker = Arc::new(worker);
    (0..partitions)
        .map(|p| tokio::spawn(consume(Arc::clone(&worker), p, period, shutdown.clone())))
        .collect()
}

/// Polls one partition until shutdown: at once again after progress, after `period` when caught
/// up or held elsewhere (or at once on a wake-up), after the backoff when a record failed.
async fn consume(
    worker: Arc<StreamWorker>,
    partition: u32,
    period: Duration,
    mut shutdown: watch::Receiver<bool>,
) {
    // Subscribed before the first poll, so a record appended from then on is never slept through.
    let mut wake = blok_engine::wakeups().streams();
    let mut retry_at: Option<Instant> = None;
    while !*shutdown.borrow() {
        let mut pause = period;
        if retry_at.is_none_or(|at| Instant::now() >= at) {
            retry_at = None;
            let _work = freeze().background().await;
            match worker.poll(partition).await {
                Ok(PartitionPoll::CaughtUp { delivered }) if delivered > 0 => continue,
                Ok(PartitionPoll::DeadLettered {
                    offset,
                    attempts,
                    error,
                    ..
                }) => {
                    log_dead(&worker, (partition, offset, attempts), &error);
                    continue;
                }
                Ok(PartitionPoll::Failed {
                    offset,
                    attempts,
                    error,
                    ..
                }) => {
                    log_failure(&worker, (partition, offset, attempts), &error);
                    // At least what the error asked to wait (a 429's Retry-After), up to a day.
                    let asked = error.retry_after_ms().unwrap_or(0).min(86_400_000);
                    let wait = Duration::from_millis(retry_after_ms(attempts).max(asked));
                    retry_at = Some(Instant::now() + wait);
                    pause = wait.min(period);
                }
                Ok(PartitionPoll::Busy { .. }) => pause = BUSY_WAIT.min(period),
                Ok(_) => {}
                Err(err) => eprintln!("[blok-worker] stream poll error: {}", err.message),
            }
        }
        tokio::select! {
            () = tokio::time::sleep(pause) => {},
            Ok(()) = wake.changed(), if retry_at.is_none() => {},
            _ = shutdown.changed() => {},
        }
    }
    if let Err(err) = worker.release(partition).await {
        eprintln!("[blok-worker] stream release error: {}", err.message);
    }
}

fn log_failure(
    worker: &StreamWorker,
    (partition, offset, attempts): (u32, u64, u32),
    error: &blok_domain::BlokError,
) {
    let t = worker.trigger();
    eprintln!(
        "[blok-worker] stream {} group {} partition {partition} offset {offset} failed (attempt {attempts}) with \"{}\": {}; it runs again before any later record (blokctl stream reset skips it; the trigger's maxAttempts gives up on it)",
        t.name, t.group, error.code, error.message
    );
}

fn log_dead(
    worker: &StreamWorker,
    (partition, offset, attempts): (u32, u64, u32),
    error: &blok_domain::BlokError,
) {
    let t = worker.trigger();
    eprintln!(
        "[blok-worker] stream {} group {} partition {partition} offset {offset} failed for good (attempt {attempts}) with \"{}\": {}; it is in stream {} now (blokctl stream tail) and the group goes on",
        t.name,
        t.group,
        error.code,
        error.message,
        t.dead_stream()
    );
}

/// What the sweeper works with: the database, the clock and the segment tier, if on.
type Sweeping = (
    Arc<dyn SqlGateway>,
    Arc<dyn Clock>,
    Option<Arc<dyn SegmentTier>>,
);

/// Sweeps every stream's retention every [`SWEEP_EVERY`], from the first minute on.
fn spawn_sweeper(
    (db, clock, tier): Sweeping,
    retention: BTreeMap<String, Retention>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = tokio::time::sleep(SWEEP_EVERY) => {},
                _ = shutdown.changed() => break,
            }
            for (stream, kept) in &retention {
                let now = clock.now_ms();
                let swept = sweep_spanning(db.as_ref(), tier.as_deref(), stream, kept, now).await;
                if let Err(err) = swept {
                    eprintln!(
                        "[blok-worker] stream {stream} retention error: {}",
                        err.message
                    );
                }
            }
        }
    })
}

/// The file-segment tier the environment asks for (CLOUD-9), if any:
///
/// - `BLOK_STREAM_SEGMENTS_DIR`: the directory (turns the tier on); one process writes it.
/// - `BLOK_STREAM_TIER_KEEP_RECORDS` (default 10000): records of a partition kept in the
///   database; older ones move.
/// - `BLOK_STREAM_TIER_KEEP_AGE` (a duration like `1h`; unset: no bound): records older move too.
/// - `BLOK_STREAM_SEGMENT_BYTES` (default 64 MiB): the size a segment file grows to.
/// - `BLOK_STREAM_FSYNC` (`always`, the default; `never`; or an interval like `200ms`).
pub fn segment_tier_from_env() -> Result<Option<(Arc<SegmentStore>, TierPolicy)>, String> {
    let Some(dir) = std::env::var_os("BLOK_STREAM_SEGMENTS_DIR").filter(|d| !d.is_empty()) else {
        return Ok(None);
    };
    let number = |name: &str| -> Result<Option<u64>, String> {
        match std::env::var(name) {
            Ok(raw) if !raw.trim().is_empty() => raw
                .trim()
                .parse()
                .map(Some)
                .map_err(|_| format!("{name}=\"{raw}\" is not a whole number")),
            _ => Ok(None),
        }
    };
    let mut policy = TierPolicy::default();
    if let Some(n) = number("BLOK_STREAM_TIER_KEEP_RECORDS")? {
        policy.keep_records = n;
    }
    if let Ok(raw) = std::env::var("BLOK_STREAM_TIER_KEEP_AGE")
        && !raw.trim().is_empty()
    {
        let age = blok_domain::parse_duration_ms(raw.trim())
            .map_err(|e| format!("BLOK_STREAM_TIER_KEEP_AGE: {e}"))?;
        policy.keep_age_ms = Some(age);
    }
    let mut config = SegmentConfig::default();
    if let Some(n) = number("BLOK_STREAM_SEGMENT_BYTES")? {
        config.max_segment_bytes = n.max(4_096);
    }
    if let Ok(raw) = std::env::var("BLOK_STREAM_FSYNC") {
        config.fsync = FsyncPolicy::parse(&raw).map_err(|e| format!("BLOK_STREAM_FSYNC: {e}"))?;
    }
    let store = SegmentStore::open(std::path::PathBuf::from(dir), config).map_err(|e| e.message)?;
    Ok(Some((Arc::new(store), policy)))
}

/// Moves the streams' older records into the segment tier every [`TIER_EVERY`].
fn spawn_tierer(
    (db, clock, store, policy): (
        Arc<dyn SqlGateway>,
        Arc<dyn Clock>,
        Arc<SegmentStore>,
        TierPolicy,
    ),
    streams: Vec<String>,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            for stream in &streams {
                let count = match partitions(db.as_ref(), stream).await {
                    Ok(n) => n,
                    Err(err) => {
                        eprintln!(
                            "[blok-worker] stream {stream} tiering error: {}",
                            err.message
                        );
                        continue;
                    }
                };
                for part in 0..count {
                    let now = clock.now_ms();
                    let moved = tier_out(db.as_ref(), store.as_ref(), (stream, part), &policy, now);
                    if let Err(err) = moved.await {
                        eprintln!(
                            "[blok-worker] stream {stream} partition {part} tiering error: {}",
                            err.message
                        );
                    }
                }
            }
            tokio::select! {
                () = tokio::time::sleep(TIER_EVERY) => {},
                _ = shutdown.changed() => break,
            }
        }
    })
}
