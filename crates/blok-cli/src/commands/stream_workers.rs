//! `serve --workers` (and `dev --workers`) for workflows with a `stream` trigger (CLOUD-8): one
//! task per partition of each stream and group, which holds the partition while it can and runs
//! its records in order, and one task that sweeps the streams' retention every minute.

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use blok_domain::Workflow;
use blok_engine::streams::{Retention, sweep};
use blok_engine::{Clock, Engine, SqlGateway};
use blok_triggers::{PartitionPoll, StreamWorker, retry_after_ms};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// How often the streams' retention is swept.
const SWEEP_EVERY: Duration = Duration::from_mins(1);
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
    let workers: Vec<StreamWorker> = workflows
        .iter()
        .filter_map(|(id, wf)| {
            let trigger = wf.trigger.as_ref()?.stream.clone()?;
            Some(StreamWorker::new(
                Arc::clone(engine),
                Arc::clone(&db),
                Arc::clone(&clock),
                trigger,
                id.clone(),
                worker_id.clone(),
            ))
        })
        .collect();
    let retention = retention_by_stream(&workers);
    tokio::spawn(async move {
        let mut tasks = Vec::new();
        for worker in workers {
            tasks.extend(start(worker, period, &shutdown).await);
        }
        if !retention.is_empty() {
            tasks.push(spawn_sweeper(db, clock, retention, shutdown));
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
            match worker.poll(partition).await {
                Ok(PartitionPoll::CaughtUp { delivered }) if delivered > 0 => continue,
                Ok(PartitionPoll::Failed {
                    offset,
                    attempts,
                    error,
                    ..
                }) => {
                    log_failure(&worker, (partition, offset, attempts), &error);
                    let wait = Duration::from_millis(retry_after_ms(attempts));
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
        "[blok-worker] stream {} group {} partition {partition} offset {offset} failed (attempt {attempts}) with \"{}\": {}; it runs again before any later record (blokctl stream reset skips it)",
        t.name, t.group, error.code, error.message
    );
}

/// Sweeps every stream's retention every [`SWEEP_EVERY`], from the first minute on.
fn spawn_sweeper(
    db: Arc<dyn SqlGateway>,
    clock: Arc<dyn Clock>,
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
                if let Err(err) = sweep(db.as_ref(), stream, kept, now).await {
                    eprintln!(
                        "[blok-worker] stream {stream} retention error: {}",
                        err.message
                    );
                }
            }
        }
    })
}
