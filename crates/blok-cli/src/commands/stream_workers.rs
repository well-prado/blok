//! `serve --workers` (and `dev --workers`) for workflows with a `stream` trigger (CLOUD-8): one
//! task per partition of each stream and group, which holds the partition while it can and runs
//! its records in order, and one task that sweeps the streams' retention every minute.
//!
//! A stream with a `source` (ADR 0061) has one more task, which keeps its node listening to the
//! broker while this replica holds the source.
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

use blok_domain::{StreamTrigger, Workflow};
use blok_engine::streams::Retention;
use blok_engine::streams_source::{forget_other_calls, sweep_read};
use blok_engine::streams_tier::{SegmentTier, TierPolicy, partitions, sweep_spanning, tier_out};
use blok_engine::{Clock, Engine, SqlGateway, freeze, rest};
use blok_store_sql::{FsyncPolicy, SegmentConfig, SegmentStore};
use blok_triggers::{PartitionPoll, SourcePoll, SourceWorker, StreamWorker, retry_after_ms};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// How often the streams' retention is swept.
const SWEEP_EVERY: Duration = Duration::from_mins(1);
/// How often records move from the database into the segment tier.
const TIER_EVERY: Duration = Duration::from_secs(5);
/// How long to wait for a record whose run another worker still holds.
const BUSY_WAIT: Duration = Duration::from_secs(1);
/// The longest wait before a source whose broker does not answer listens again.
const SOURCE_BACKOFF_CAP: Duration = Duration::from_mins(1);
/// How long a source's stream keeps the records every group has run, when its triggers set no
/// `retention`: the broker's queue empties, so the copy must not grow without end.
const KEEP_READ: Duration = Duration::from_hours(7 * 24);

/// A consumer for each workflow with a `stream` trigger.
fn consumers(
    (engine, db): (&Arc<Engine>, &Arc<dyn SqlGateway>),
    workflows: &[(String, Workflow)],
    worker_id: &str,
    tier: Option<&Arc<dyn SegmentTier>>,
) -> Vec<StreamWorker> {
    let consumer = |(id, wf): &(String, Workflow)| {
        let trigger = wf.trigger.as_ref()?.stream.clone()?;
        let worker = StreamWorker::new(
            Arc::clone(engine),
            Arc::clone(db),
            Arc::clone(engine.clock()),
            trigger,
            id.clone(),
            worker_id.to_owned(),
        );
        Some(worker.with_tier(tier.cloned()))
    };
    workflows.iter().filter_map(consumer).collect()
}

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
    let workers = consumers((engine, &db), workflows, &worker_id, shared.as_ref());
    let sources = source_workers(engine, &db, &workers, &worker_id);
    let retention = retention_by_stream(&workers);
    let called: Vec<String> = sources.iter().map(|(s, _)| s.stream().to_owned()).collect();
    let names: Vec<String> = workers
        .iter()
        .map(|w| w.trigger().name.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    tokio::spawn(async move {
        let mut tasks = Vec::new();
        let kept: Vec<&str> = called.iter().map(String::as_str).collect();
        if let Err(err) = forget_other_calls(db.as_ref(), &kept).await {
            eprintln!("[blok-worker] stream sources: {}", err.message);
        }
        for worker in workers {
            tasks.extend(start(worker, period, &shutdown).await);
        }
        // After the groups have their offsets, so the first message finds them.
        for (source, sweeps) in sources {
            if sweeps {
                let parts = (Arc::clone(&db), Arc::clone(&clock));
                tasks.push(spawn_read_sweeper(
                    parts,
                    (source.stream().to_owned(), source.groups().to_vec()),
                    shutdown.clone(),
                ));
            }
            tasks.push(tokio::spawn(listen(source, period, shutdown.clone())));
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

/// A listener per stream with a `source`, and whether what its groups have run is swept by
/// default (no trigger of the stream sets a retention).
fn source_workers(
    engine: &Arc<Engine>,
    db: &Arc<dyn SqlGateway>,
    workers: &[StreamWorker],
    worker_id: &str,
) -> Vec<(SourceWorker, bool)> {
    let readers = |name: &str| -> Vec<&StreamTrigger> {
        let all = workers.iter().map(StreamWorker::trigger);
        all.filter(|t| t.name == name).collect()
    };
    workers
        .iter()
        .filter_map(|w| {
            let trigger = w.trigger();
            let source = trigger.source.clone()?;
            let readers = readers(&trigger.name);
            let groups = readers.iter().map(|t| t.group.clone()).collect();
            let partitions = readers.iter().map(|t| t.partition_count()).max();
            let stream = (trigger.name.clone(), partitions.unwrap_or(1), source);
            let (engine, db) = (Arc::clone(engine), Arc::clone(db));
            let sweeps = readers.iter().all(|t| t.retention.is_none() && !t.compact);
            Some((
                SourceWorker::new(engine, db, stream, groups, worker_id),
                sweeps,
            ))
        })
        .collect()
}

/// Keeps a source's node listening until shutdown: at once again after messages, after `period`
/// when it brought none or another replica listens, after a growing wait when it failed, and one
/// that polls when it said.
async fn listen(source: SourceWorker, period: Duration, mut shutdown: watch::Receiver<bool>) {
    let mut started = false;
    let mut failures = 0;
    while !*shutdown.borrow() {
        let turn = async {
            if !started {
                source.start().await?;
            }
            let _work = freeze().background().await;
            source.poll().await
        };
        let polled = tokio::select! {
            polled = turn => polled,
            _ = shutdown.changed() => break,
        };
        started = started || polled.is_ok();
        let pause = match polled {
            Ok(SourcePoll::Ended {
                next_at_ms: Some(at),
                ..
            }) => {
                tokio::select! {
                    () = next_call(at) => {},
                    _ = shutdown.changed() => {},
                }
                continue;
            }
            Ok(SourcePoll::Ended { delivered, .. }) if delivered > 0 => Duration::ZERO,
            Ok(SourcePoll::Failed {
                attempts,
                error,
                retry_ms,
            }) => {
                let wait = Duration::from_millis(retry_ms);
                eprintln!(
                    "[blok-worker] stream {} source {} failed (attempt {attempts}) with \"{}\": {}; it listens again in {:.1} s, and the broker keeps its messages",
                    source.stream(),
                    source.node(),
                    error.code,
                    error.message,
                    wait.as_secs_f64()
                );
                wait
            }
            Ok(_) => period,
            Err(err) => {
                failures += 1;
                eprintln!(
                    "[blok-worker] stream {} source error: {}",
                    source.stream(),
                    err.message
                );
                Duration::from_millis(retry_after_ms(failures)).min(SOURCE_BACKOFF_CAP)
            }
        };
        tokio::select! {
            () = tokio::time::sleep(pause) => {},
            _ = shutdown.changed() => {},
        }
    }
    if let Err(err) = source.release().await {
        eprintln!("[blok-worker] stream source release error: {}", err.message);
    }
}

/// Waits until a source that polls is due, or for a thaw: this process may have been frozen past
/// it. At least a moment, so one that names a time gone by does not spin.
async fn next_call(at_ms: u64) {
    let thaws = freeze().thaws();
    let mut phase = freeze().watch();
    tokio::time::sleep(Duration::from_millis(200)).await;
    tokio::select! {
        () = super::db_rest::clock_reaches(at_ms) => {},
        _ = phase.wait_for(|phase| phase.thaws != thaws) => {},
    }
}

/// Deletes, every [`SWEEP_EVERY`], what every group of a source's stream ran over [`KEEP_READ`]
/// ago.
fn spawn_read_sweeper(
    (db, clock): (Arc<dyn SqlGateway>, Arc<dyn Clock>),
    (stream, groups): (String, Vec<String>),
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    let keep_ms = u64::try_from(KEEP_READ.as_millis()).unwrap_or(u64::MAX);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = rest().pause(SWEEP_EVERY) => {},
                _ = shutdown.changed() => break,
            }
            let before = clock.now_ms().saturating_sub(keep_ms);
            let sweep = sweep_read(db.as_ref(), &stream, &groups, before);
            if let Err(err) = rest().looking(sweep).await {
                eprintln!(
                    "[blok-worker] stream {stream} retention error: {}",
                    err.message
                );
            }
        }
    })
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
            let polled = rest().looking(worker.poll(partition)).await;
            // Only a partition with nothing to run is no use of the database.
            if !matches!(polled, Ok(PartitionPoll::CaughtUp { delivered: 0 })) {
                rest().wake();
            }
            match polled {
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
        let waited = async {
            tokio::time::sleep(pause).await;
            // A record waiting for its next try is work this process knows of.
            if retry_at.is_none() {
                rest().over().await;
            }
        };
        tokio::select! {
            () = waited => {},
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
                () = rest().pause(SWEEP_EVERY) => {},
                _ = shutdown.changed() => break,
            }
            for (stream, kept) in &retention {
                let now = clock.now_ms();
                let swept = sweep_spanning(db.as_ref(), tier.as_deref(), stream, kept, now);
                if let Err(err) = rest().looking(swept).await {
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
                let count = match rest().looking(partitions(db.as_ref(), stream)).await {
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
                    if let Err(err) = rest().looking(moved).await {
                        eprintln!(
                            "[blok-worker] stream {stream} partition {part} tiering error: {}",
                            err.message
                        );
                    }
                }
            }
            tokio::select! {
                () = rest().pause(TIER_EVERY) => {},
                _ = shutdown.changed() => break,
            }
        }
    })
}
