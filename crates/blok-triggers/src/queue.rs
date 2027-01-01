//! Durable Queue / Outbox worker consuming `DispatchStore` with lease release on retryable failure.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use blok_domain::{BlokError, CODE_LEASE_LOST, CODE_WORKFLOW_SUSPENDED};
use blok_engine::{
    CODE_RUN_RETRYING, CallOptions, Clock, DeadReason, DispatchItem, DispatchStore, Engine,
    NextAttempt, freeze, jitter_permille, next_attempt, run_never_ended,
};
use serde_json::{Value, json};

/// Result of processing a single claimed queue job.
#[derive(Debug)]
pub enum QueueJobOutcome {
    Completed {
        job_id: String,
        output: Value,
    },
    Retried {
        job_id: String,
        error: BlokError,
    },
    /// Its run waits and goes on by itself (`wait`, a child run); the job ends when it does.
    Waiting {
        job_id: String,
    },
    /// Its run was stopped on purpose (BLOK-416).
    Cancelled {
        job_id: String,
    },
    FailedPermanent {
        job_id: String,
        error: BlokError,
    },
    /// Queue model 2: the message went to the dead letters.
    DeadLettered {
        job_id: String,
        reason: DeadReason,
        error: BlokError,
    },
}

/// What [`QueueWorker::claim_many`] took.
#[derive(Debug)]
pub struct Claimed {
    /// To run now, first to last.
    pub jobs: Vec<DispatchItem>,
    /// Others may be ready: the claim filled up. When `false` the queue had nothing else, so
    /// claiming again before a wake-up or the next poll finds nothing.
    pub more: bool,
}

/// The most messages one claim takes.
const MAX_BATCH: usize = 32;

/// The largest power of two within `free` slots, so a queue uses a handful of different claim
/// statements, each prepared once per connection.
fn batch_size(free: usize) -> usize {
    1 << free.clamp(1, MAX_BATCH).ilog2()
}

/// How often a queue with dead letters moves its expired messages there, and ends the jobs it put
/// aside whose run ended.
const EXPIRE_EVERY_MS: u64 = 5_000;
/// The same for jobs another process put aside.
const SETTLE_EVERY_MS: u64 = 60_000;
/// The longest a retry waits (ADR 0051: `min(2^attempt × 1 s, 5 min)`, with jitter).
const BACKOFF_CAP_MS: u64 = 300_000;

/// Pull-based durable worker bridging `DispatchStore` into `blok_engine::Engine`.
pub struct QueueWorker {
    engine: Arc<Engine>,
    dispatch: Arc<dyn DispatchStore>,
    clock: Arc<dyn Clock>,
    queue: String,
    workflow_id: String,
    worker_id: String,
    lease_ms: u64,
    max_attempts: u32,
    /// Queue model 2 (ADR 0051): priority, TTL, backoff and dead letters.
    dead_letter: bool,
    /// Fair claims (ADR 0063), over queue model 2.
    fair: bool,
    /// Runs the queue's jobs one after the other: none goes ahead of one waiting for its next try.
    in_order: bool,
    /// In a queue in order, when the job that waits for its next try is due.
    paused_until_ms: AtomicU64,
    last_expire_ms: AtomicU64,
    /// Jobs of this queue wait with their runs.
    has_waiting: AtomicBool,
    last_settle_ms: AtomicU64,
    /// The jobs under way here, and until when each one's claim lasts.
    holding: Mutex<BTreeMap<String, u64>>,
}

impl std::fmt::Debug for QueueWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueueWorker")
            .field("queue", &self.queue)
            .field("workflow_id", &self.workflow_id)
            .field("worker_id", &self.worker_id)
            .finish_non_exhaustive()
    }
}

impl QueueWorker {
    /// The queue it takes jobs from.
    pub fn queue(&self) -> &str {
        &self.queue
    }

    pub fn new(
        engine: Arc<Engine>,
        dispatch: Arc<dyn DispatchStore>,
        clock: Arc<dyn Clock>,
        queue: impl Into<String>,
        workflow_id: impl Into<String>,
        worker_id: impl Into<String>,
    ) -> Self {
        Self {
            engine,
            dispatch,
            clock,
            queue: queue.into(),
            workflow_id: workflow_id.into(),
            worker_id: worker_id.into(),
            lease_ms: 30_000,
            max_attempts: 3,
            dead_letter: false,
            fair: false,
            in_order: false,
            paused_until_ms: AtomicU64::new(0),
            last_expire_ms: AtomicU64::new(0),
            has_waiting: AtomicBool::new(false),
            last_settle_ms: AtomicU64::new(0),
            holding: Mutex::default(),
        }
    }

    /// Turns on queue model 2 for this queue: claims by priority and skips expired messages, a
    /// retryable failure waits for its backoff, and a failure that ends moves to the dead letters.
    pub fn with_dead_letter(mut self, on: bool) -> Self {
        self.dead_letter = on;
        self
    }

    /// Claims in turns between the queue's groups, lanes and keys, under their limits (ADR 0063),
    /// with queue model 2 for retries and dead letters.
    pub fn with_fair(mut self, on: bool) -> Self {
        self.fair = on;
        self.dead_letter |= on;
        self
    }

    /// Runs one job at a time in the order they were queued: while one waits for its next try,
    /// this worker claims none behind it. Has no effect on a queue with dead letters.
    pub fn with_in_order(mut self, on: bool) -> Self {
        self.in_order = on;
        self
    }

    pub fn with_lease_ms(mut self, lease_ms: u64) -> Self {
        self.lease_ms = lease_ms;
        self
    }

    pub fn with_max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts.max(1);
        self
    }

    /// Renews the job's claim every third of its lease while it runs, so no worker claims it
    /// twice; returns when the claim is lost, which stops the job.
    async fn keep_claim(&self, job_id: &str) -> BlokError {
        let every = std::time::Duration::from_millis((self.lease_ms / 3).max(1));
        let mut phase = freeze().watch();
        phase.mark_unchanged();
        loop {
            tokio::select! {
                () = tokio::time::sleep(every) => {},
                Ok(()) = phase.changed() => {},
            }
            if let Ok(false) = self.renew(job_id).await {
                return BlokError::lease_lost(job_id, "queue");
            }
        }
    }

    /// Renews the claim of a job under way here; false when it is another worker's.
    async fn renew(&self, job_id: &str) -> Result<bool, BlokError> {
        let now = self.clock.now_ms();
        let kept = self
            .dispatch
            .heartbeat(job_id, &self.worker_id, self.lease_ms, now)
            .await?;
        if let (true, Some(until)) = (kept, self.holding().get_mut(job_id)) {
            *until = now.saturating_add(self.lease_ms);
        }
        Ok(kept)
    }

    /// Claims and executes at most one pending job from `queue`.
    pub async fn poll_once(&self) -> Result<Option<QueueJobOutcome>, BlokError> {
        let Some(item) = self.claim().await? else {
            return Ok(None);
        };
        self.run(item).await.map(Some)
    }

    /// Claims the oldest pending job of `queue` for this worker, if there is one.
    pub async fn claim(&self) -> Result<Option<DispatchItem>, BlokError> {
        Ok(self.claim_many(1).await?.jobs.pop())
    }

    /// Claims jobs for up to `free` slots: a queue with dead letters takes several in one go
    /// (CLOUD-221), any other one at a time.
    pub async fn claim_many(&self, free: usize) -> Result<Claimed, BlokError> {
        // Read first: what runs here is renewed past this moment, so the claim cannot take it.
        let now = self.clock.now_ms();
        self.renew_held(now).await?;
        if self.engine.is_paused(&self.workflow_id).await {
            return Ok(Claimed {
                jobs: Vec::new(),
                more: false,
            });
        }
        let (queue, worker_id) = (&self.queue, &self.worker_id);
        if !self.dead_letter {
            if now < self.paused_until_ms.load(Ordering::Relaxed) {
                let jobs = Vec::new();
                return Ok(Claimed { jobs, more: false });
            }
            let next = self
                .dispatch
                .claim_next(queue, worker_id, self.lease_ms, now);
            let jobs: Vec<_> = next.await?.into_iter().collect();
            let more = !jobs.is_empty();
            return Ok(Claimed { jobs, more });
        }
        let last = self.last_expire_ms.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= EXPIRE_EVERY_MS || last > now {
            self.last_expire_ms.store(now, Ordering::Relaxed);
            self.dispatch.expire(queue, now).await?;
            self.settle_waiting(now).await?;
            if self.fair {
                self.dispatch.adopt_fair(queue).await?;
            }
        }
        let max = batch_size(free);
        if self.fair {
            let (jobs, more) = self
                .dispatch
                .claim_fair(queue, worker_id, self.lease_ms, now, max)
                .await?;
            return Ok(Claimed { jobs, more });
        }
        let jobs = self
            .dispatch
            .claim_ranked_many(queue, worker_id, self.lease_ms, now, max)
            .await?;
        let more = jobs.len() == max;
        Ok(Claimed { jobs, more })
    }

    /// Ends the jobs whose run waited and has ended since (BLOK-382).
    async fn settle_waiting(&self, now: u64) -> Result<(), BlokError> {
        let last = self.last_settle_ms.load(Ordering::Relaxed);
        let due = now.saturating_sub(last) >= SETTLE_EVERY_MS || last > now;
        if due || self.has_waiting.load(Ordering::Relaxed) {
            self.last_settle_ms.store(now, Ordering::Relaxed);
            // Cleared first: a job put aside meanwhile sets it again.
            self.has_waiting.store(false, Ordering::Relaxed);
            if self.dispatch.settle_waiting(&self.queue, now).await? > 0 {
                self.has_waiting.store(true, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    /// The claims held here may have run out by the clock while their jobs are under way (a pause,
    /// a computer that slept, a busy database): they are renewed first, or this worker would claim
    /// its own jobs again (BLOK-241, BLOK-765).
    async fn renew_held(&self, now: u64) -> Result<(), BlokError> {
        let soon = now.saturating_add(self.lease_ms / 6);
        let held = self.holding().clone();
        for (job_id, _) in held.iter().filter(|(_, until)| **until <= soon) {
            self.renew(job_id).await?;
        }
        Ok(())
    }

    fn holding(&self) -> MutexGuard<'_, BTreeMap<String, u64>> {
        self.holding.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Executes a job `claim` returned; a job that loses its claim while it runs stops with
    /// `lease_lost`.
    pub async fn run(&self, item: DispatchItem) -> Result<QueueJobOutcome, BlokError> {
        let payload = json!({
            "body": item.payload,
            "params": {
                "queue": item.queue,
                "jobId": item.id,
                "attempt": item.attempts,
            }
        });
        // A job whose deliveries keep dying without a word (BLOK-250) undoes what it did and
        // fails; one that dies undoing too is not run again.
        let max = item.max_attempts.unwrap_or(self.max_attempts).max(1);
        // A step's own `retries` may allow the run more (BLOK-377).
        let starts = max.max(self.engine.step_attempts(&self.workflow_id));
        let never_ended = || run_never_ended(&item.id, item.attempts.into(), None);
        let unwinding = match next_attempt(item.attempts.into(), starts.into()) {
            NextAttempt::Run => None,
            NextAttempt::Unwind => Some(never_ended().to_string()),
            NextAttempt::GiveUp => {
                let (error, run_id) = (never_ended(), format!("job:{}", item.id));
                let engine = &self.engine;
                engine
                    .note_stuck(&run_id, &self.workflow_id, &error, item.attempts)
                    .await;
                return self.settle(item, Err(error)).await;
            }
        };
        // One run per job: a retry replays it, so the steps it finished do not run again.
        let opts = CallOptions {
            run_id: Some(format!("job:{}", item.id)),
            caller_retries: Some(max),
            unwinding,
            started_by: Some("queue"),
            ..CallOptions::default()
        };

        let _held = HeldJob::new(self, &item.id);
        let call = self
            .engine
            .call_with_options(&self.workflow_id, payload, opts);
        let outcome = tokio::select! {
            out = call => out,
            lost = self.keep_claim(&item.id) => return Err(lost),
        };
        self.settle(item, outcome).await
    }

    /// Completes, releases or keeps the job by how its run ended.
    async fn settle(
        &self,
        item: DispatchItem,
        outcome: Result<Value, BlokError>,
    ) -> Result<QueueJobOutcome, BlokError> {
        let error = match outcome {
            Ok(output) => {
                self.dispatch.complete(&item.id, &self.worker_id).await?;
                return Ok(QueueJobOutcome::Completed {
                    job_id: item.id,
                    output,
                });
            }
            Err(error) => error,
        };
        // Another replica holds the job's run: the job keeps its claim until it runs out, then
        // comes back to a free run. Released now, it would be claimed again at once, over and over.
        if held_elsewhere(&error) {
            return Ok(QueueJobOutcome::Retried {
                job_id: item.id,
                error,
            });
        }
        // Somebody stopped the run: the job is over, and no dead letter to try again.
        if error.cancels_run() {
            self.dispatch.complete(&item.id, &self.worker_id).await?;
            return Ok(QueueJobOutcome::Cancelled { job_id: item.id });
        }
        // The run was put aside and the workers go on with it: nothing failed yet. Without dead
        // letters there is nothing left for its job to say.
        if error.code == CODE_WORKFLOW_SUSPENDED {
            if self.dead_letter {
                self.dispatch
                    .wait_for_run(&item.id, &self.worker_id)
                    .await?;
                self.has_waiting.store(true, Ordering::Relaxed);
            } else {
                self.dispatch.complete(&item.id, &self.worker_id).await?;
            }
            return Ok(QueueJobOutcome::Waiting { job_id: item.id });
        }
        if self.dead_letter && error.code != CODE_RUN_RETRYING {
            return self.settle_model_2(item, error).await;
        }
        // `run_retrying`: the engine released the run for another try, which it counts by the
        // run's own attempts (ADR 0022), so a claim that only waited above never uses one up.
        if error.code == CODE_RUN_RETRYING || (error.retryable && item.attempts < self.max_attempts)
        {
            self.give_back(&item, &error).await?;
            return Ok(QueueJobOutcome::Retried {
                job_id: item.id,
                error,
            });
        }
        self.dispatch.complete(&item.id, &self.worker_id).await?;
        Ok(QueueJobOutcome::FailedPermanent {
            job_id: item.id,
            error,
        })
    }

    /// Gives the job back for its next try, after a wait that grows with each one (BLOK-377), or
    /// the one its error asked for when that is longer (a 429's Retry-After, a spent budget), so
    /// the tries are not spent while the service is still down or refuses (BLOK-262).
    async fn give_back(&self, item: &DispatchItem, error: &BlokError) -> Result<(), BlokError> {
        let at = self.next_try(item, error);
        let detail = serde_json::json!({ "code": error.code, "message": error.told() });
        self.dispatch
            .retry_later(&item.id, &self.worker_id, at, &detail)
            .await?;
        // A longer wait, one the service asked for, holds nobody else: it may be hours.
        if self.in_order && error.retry_after_ms().is_none() {
            self.paused_until_ms.store(at, Ordering::Relaxed);
        }
        Ok(())
    }

    /// When the job runs again.
    fn next_try(&self, item: &DispatchItem, error: &BlokError) -> u64 {
        let asked = error.retry_after_ms().unwrap_or(0).min(MAX_WAIT_MS);
        self.clock
            .now_ms()
            .saturating_add(backoff_ms(item.attempts).max(asked))
    }

    /// Queue model 2: a retryable error with attempts left waits for its backoff; any other
    /// failure moves the message to the dead letters with the error.
    async fn settle_model_2(
        &self,
        item: DispatchItem,
        error: BlokError,
    ) -> Result<QueueJobOutcome, BlokError> {
        let now = self.clock.now_ms();
        let detail = serde_json::json!({ "code": error.code, "message": error.told() });
        let max = item.max_attempts.unwrap_or(self.max_attempts).max(1);
        if error.retryable && item.attempts < max {
            let at = self.next_try(&item, &error);
            self.dispatch
                .retry_later(&item.id, &self.worker_id, at, &detail)
                .await?;
            return Ok(QueueJobOutcome::Retried {
                job_id: item.id,
                error,
            });
        }
        let reason = if error.retryable {
            DeadReason::AttemptsExhausted
        } else {
            DeadReason::Failed
        };
        self.dispatch
            .dead_letter(&item.id, &self.worker_id, reason, &detail, now)
            .await?;
        Ok(QueueJobOutcome::DeadLettered {
            job_id: item.id,
            reason,
            error,
        })
    }
}

/// A job in its worker's `holding` until dropped.
struct HeldJob<'a>(&'a QueueWorker, String);

impl<'a> HeldJob<'a> {
    fn new(worker: &'a QueueWorker, job_id: &str) -> Self {
        let until = worker.clock.now_ms().saturating_add(worker.lease_ms);
        worker.holding().insert(job_id.to_owned(), until);
        Self(worker, job_id.to_owned())
    }
}

impl Drop for HeldJob<'_> {
    fn drop(&mut self) {
        self.0.holding().remove(&self.1);
    }
}

/// The longest a job waits because its error asked it to: a day.
const MAX_WAIT_MS: u64 = 86_400_000;

/// `min(2^attempt × 1 s, 5 min)`, times a random half to whole so retries of one outage spread.
fn backoff_ms(attempt: u32) -> u64 {
    let base = 1_000_u64
        .saturating_mul(1_u64 << attempt.min(20))
        .min(BACKOFF_CAP_MS);
    base.saturating_mul(jitter_permille()) / 1_000
}

/// The job's run is held by another replica: refused at its start (`lease_lost`), or stopped
/// mid-run when its lease went to another (`run_retrying` caused by `lease_lost`).
fn held_elsewhere(error: &BlokError) -> bool {
    let cause = || {
        let details = error.extra.as_ref()?.details.as_ref()?;
        details.get("cause")?.as_str().map(ToOwned::to_owned)
    };
    error.code == CODE_LEASE_LOST
        || (error.code == CODE_RUN_RETRYING && cause().as_deref() == Some(CODE_LEASE_LOST))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use async_trait::async_trait;
    use blok_domain::{ErrorCategory, JsonSchema, NodeContract};
    use blok_engine::{
        DispatchStatus, EngineBuilder, FixedClock, NodeContext, NodeHandler, RunJournal,
    };
    use blok_store_memory::MemoryStore;

    use super::*;

    const LEASE_MS: u64 = 30_000;

    fn job() -> DispatchItem {
        DispatchItem {
            id: "job_1".to_owned(),
            queue: "q".to_owned(),
            payload: json!({}),
            status: DispatchStatus::Pending,
            claimed_by: None,
            lease_until_ms: None,
            attempts: 0,
            created_at_ms: 1_000,
            ..DispatchItem::default()
        }
    }

    /// A job claimed on its last attempt, and the worker that holds it.
    async fn claimed(store: &Arc<MemoryStore>) -> (QueueWorker, DispatchItem) {
        let (engine, _) = EngineBuilder::new().build().unwrap();
        let clock = Arc::new(FixedClock::new(1_000));
        let dispatch = Arc::clone(store) as Arc<dyn DispatchStore>;
        let worker = QueueWorker::new(Arc::new(engine), dispatch, clock, "q", "wf", "w1")
            .with_lease_ms(LEASE_MS)
            .with_max_attempts(1);
        store.enqueue(&job()).await.unwrap();
        let item = store.claim_next("q", "w1", LEASE_MS, 1_000).await.unwrap();
        (worker, item.unwrap())
    }

    /// A4: a job whose run another replica holds (its claim ran out first) was completed as
    /// failed and never ran again. It keeps its claim, even on its last attempt, and comes back
    /// once the claim runs out.
    #[tokio::test]
    async fn a_job_whose_run_another_replica_holds_comes_back() {
        let store = Arc::new(MemoryStore::new());
        let (worker, item) = claimed(&store).await;
        let error = BlokError::lease_lost("job:job_1", "engine");
        let outcome = worker.settle(item, Err(error)).await.unwrap();
        assert!(
            matches!(outcome, QueueJobOutcome::Retried { .. }),
            "{outcome:?}"
        );
        let early = store.claim_next("q", "w2", LEASE_MS, 2_000).await.unwrap();
        assert!(early.is_none(), "the claim holds until it runs out");
        let back = store.claim_next("q", "w2", LEASE_MS, 31_000).await.unwrap();
        assert_eq!(back.map(|j| j.id).as_deref(), Some("job_1"));
    }

    /// BLOK-262: a job whose run was released after a 429 that asked to wait is not handed out
    /// again before that, so its tries are not spent while the service still refuses.
    #[tokio::test]
    async fn a_job_refused_with_a_wait_comes_back_after_it() {
        let store = Arc::new(MemoryStore::new());
        let (worker, item) = claimed(&store).await;
        let error = BlokError::new(CODE_RUN_RETRYING, "busy", "engine", ErrorCategory::Conflict)
            .with_details(json!({ "runId": "job:job_1", "cause": "rate_limited" }))
            .with_retry_after_ms(120_000);
        let outcome = worker.settle(item, Err(error)).await.unwrap();
        assert!(
            matches!(outcome, QueueJobOutcome::Retried { .. }),
            "{outcome:?}"
        );
        let early = store
            .claim_next("q", "w1", LEASE_MS, 120_999)
            .await
            .unwrap();
        assert!(early.is_none(), "not before the wait is over");
        let back = store
            .claim_next("q", "w1", LEASE_MS, 121_000)
            .await
            .unwrap();
        assert_eq!(back.map(|j| j.id).as_deref(), Some("job_1"));
    }

    /// A run stopped because another replica took its lease (`run_retrying` caused by
    /// `lease_lost`) keeps its job's claim too.
    #[tokio::test]
    async fn a_run_whose_lease_went_elsewhere_keeps_its_claim() {
        let store = Arc::new(MemoryStore::new());
        let (worker, item) = claimed(&store).await;
        let error = BlokError::new(CODE_RUN_RETRYING, "lost", "engine", ErrorCategory::Conflict)
            .with_details(json!({ "runId": "job:job_1", "cause": CODE_LEASE_LOST }));
        let outcome = worker.settle(item, Err(error)).await.unwrap();
        assert!(
            matches!(outcome, QueueJobOutcome::Retried { .. }),
            "{outcome:?}"
        );
        let early = store.claim_next("q", "w2", LEASE_MS, 2_000).await.unwrap();
        assert!(early.is_none(), "the claim holds until it runs out");
    }

    /// A run its engine released for a retry (`run_retrying`) gives its job back, even on the
    /// job's last attempt: the engine counts the tries. It is free after a wait (BLOK-377).
    #[tokio::test]
    async fn a_run_the_engine_retries_gives_its_job_back() {
        let store = Arc::new(MemoryStore::new());
        let (worker, item) = claimed(&store).await;
        let error = BlokError::new(
            CODE_RUN_RETRYING,
            "again",
            "engine",
            ErrorCategory::Dependency,
        )
        .with_details(json!({ "runId": "job:job_1", "cause": "timeout" }));
        let outcome = worker.settle(item, Err(error)).await.unwrap();
        assert!(
            matches!(outcome, QueueJobOutcome::Retried { .. }),
            "{outcome:?}"
        );
        let back = store.claim_next("q", "w2", LEASE_MS, 3_000).await.unwrap();
        assert_eq!(back.map(|j| j.id).as_deref(), Some("job_1"));
    }

    /// Any other failure on the last attempt still ends the job.
    #[tokio::test]
    async fn a_failure_on_the_last_attempt_ends_the_job() {
        let store = Arc::new(MemoryStore::new());
        let (worker, item) = claimed(&store).await;
        let error = BlokError::new("boom", "failed", "node", ErrorCategory::Dependency);
        let outcome = worker.settle(item, Err(error)).await.unwrap();
        assert!(matches!(outcome, QueueJobOutcome::FailedPermanent { .. }));
        let again = store.claim_next("q", "w2", LEASE_MS, 31_000).await.unwrap();
        assert!(again.is_none(), "completed");
    }

    const MAX: u32 = 3;

    /// Hangs on its first call (the replica running it dies), then fails retryably every time.
    struct Flaky(AtomicU32, NodeContract);

    #[async_trait]
    impl NodeHandler for Flaky {
        fn contract(&self) -> &NodeContract {
            &self.1
        }

        async fn run(&self, _: Value, _: &NodeContext) -> Result<Value, BlokError> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                std::future::pending::<()>().await;
            }
            Err(BlokError::new(
                "flaky",
                "down",
                "q/flaky@1",
                ErrorCategory::Dependency,
            ))
        }
    }

    fn engine(
        flaky: &Arc<Flaky>,
        store: &Arc<MemoryStore>,
        clock: &Arc<FixedClock>,
    ) -> Arc<Engine> {
        let workflow = serde_json::from_value(json!({
            "name": "flaky",
            "steps": [{ "name": "flaky", "node": "q/flaky@1" }]
        }))
        .unwrap();
        let (engine, _) = EngineBuilder::new()
            .node(Arc::clone(flaky) as Arc<dyn NodeHandler>)
            .workflow("workflows/flaky@1", workflow)
            .clock(Arc::clone(clock) as Arc<dyn Clock>)
            .journal(Arc::clone(store) as Arc<dyn RunJournal>)
            .build()
            .unwrap();
        Arc::new(engine)
    }

    /// Note 4: a claim that only waited for a run another replica held (A4) does not use up one of
    /// the job's tries. Replica B claims the job, runs it and dies; its claim runs out before the
    /// run's lease, so replica A's first claim only waits. The job still gets `MAX` real tries.
    #[tokio::test]
    async fn a_claim_that_only_waited_uses_no_try() {
        let store = Arc::new(MemoryStore::new());
        let clock = Arc::new(FixedClock::new(1_000));
        let mut contract = NodeContract::new("q/flaky@1", open(), open());
        contract.errors.push("flaky".to_owned());
        let flaky = Arc::new(Flaky(AtomicU32::new(0), contract));
        store.enqueue(&job()).await.unwrap();

        // Replica B: claims the job (10 s), starts its run (30 s lease) and dies in the node.
        store
            .claim_next("q", "b", 10_000, 1_000)
            .await
            .unwrap()
            .unwrap();
        let b = engine(&flaky, &store, &clock);
        let opts = CallOptions {
            run_id: Some("job:job_1".to_owned()),
            caller_retries: Some(MAX),
            ..CallOptions::default()
        };
        let dying = tokio::spawn(async move {
            b.call_with_options("workflows/flaky@1", json!({}), opts)
                .await
        });
        while flaky.0.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        dying.abort();

        let dispatch = Arc::clone(&store) as Arc<dyn DispatchStore>;
        let a = QueueWorker::new(
            engine(&flaky, &store, &clock),
            dispatch,
            Arc::clone(&clock) as Arc<dyn Clock>,
            "q",
            "workflows/flaky@1",
            "a",
        )
        .with_lease_ms(30_000)
        .with_max_attempts(MAX);
        clock.advance_ms(11_000);
        let waited = a.poll_once().await.unwrap().unwrap();
        assert!(
            matches!(&waited, QueueJobOutcome::Retried { error, .. } if error.code == CODE_LEASE_LOST),
            "{waited:?}"
        );
        clock.advance_ms(31_000);
        let mut outcomes = Vec::new();
        while let Some(outcome) = a.poll_once().await.unwrap() {
            outcomes.push(outcome);
            clock.advance_ms(BACKOFF_CAP_MS);
        }
        assert_eq!(
            flaky.0.load(Ordering::SeqCst),
            MAX,
            "every try ran: {outcomes:?}"
        );
        assert!(
            matches!(
                outcomes.last(),
                Some(QueueJobOutcome::FailedPermanent { .. })
            ),
            "{outcomes:?}"
        );
    }

    /// A worker, allowing `MAX` attempts, of a queue whose workflow has one step on a node that
    /// always fails with a retryable error, and how many times the node ran.
    async fn failing(step: Value, dead_letter: bool) -> (QueueWorker, Arc<FixedClock>, Arc<Down>) {
        let (store, clock) = (
            Arc::new(MemoryStore::new()),
            Arc::new(FixedClock::new(1_000)),
        );
        let mut contract = NodeContract::new("q/down@1", open(), open());
        contract.errors.push("down".to_owned());
        contract.effects = vec!["http".to_owned()];
        let down = Arc::new(Down(AtomicU32::new(0), contract));
        let mut entry = json!({ "name": "send", "node": "q/down@1" });
        entry
            .as_object_mut()
            .unwrap()
            .extend(step.as_object().unwrap().clone());
        let workflow = serde_json::from_value(json!({
            "name": "down", "steps": [entry], "result": "done"
        }))
        .unwrap();
        let (engine, _) = EngineBuilder::new()
            .node(Arc::clone(&down) as Arc<dyn NodeHandler>)
            .workflow("workflows/down@1", workflow)
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .build()
            .unwrap();
        store.enqueue(&job()).await.unwrap();
        let worker = QueueWorker::new(
            Arc::new(engine),
            store as Arc<dyn DispatchStore>,
            Arc::clone(&clock) as Arc<dyn Clock>,
            "q",
            "workflows/down@1",
            "w1",
        )
        .with_max_attempts(MAX)
        .with_dead_letter(dead_letter);
        (worker, clock, down)
    }

    struct Down(AtomicU32, NodeContract);

    #[async_trait]
    impl NodeHandler for Down {
        fn contract(&self) -> &NodeContract {
            &self.1
        }

        async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(BlokError::new(
                "down",
                "refused",
                "q/down@1",
                ErrorCategory::Dependency,
            ))
        }
    }

    /// BLOK-377: the tries of a job whose service is down are apart, more each time, in a queue
    /// with dead letters and in one without.
    #[tokio::test]
    async fn a_jobs_tries_wait_more_each_time() {
        for dead_letter in [false, true] {
            let (worker, clock, down) = failing(json!({}), dead_letter).await;
            for (tries, wait) in [(1, 2_000), (2, 4_000)] {
                let outcome = worker.poll_once().await.unwrap().unwrap();
                assert!(
                    matches!(outcome, QueueJobOutcome::Retried { .. }),
                    "{outcome:?}"
                );
                assert_eq!(down.0.load(Ordering::SeqCst), tries);
                clock.advance_ms(wait / 2 - 1);
                assert!(worker.poll_once().await.unwrap().is_none(), "too soon");
                clock.advance_ms(wait / 2 + 1);
            }
            let last = worker.poll_once().await.unwrap().unwrap();
            let ended = matches!(
                last,
                QueueJobOutcome::FailedPermanent { .. } | QueueJobOutcome::DeadLettered { .. }
            );
            assert!(ended, "{last:?}");
            assert_eq!(down.0.load(Ordering::SeqCst), MAX);
        }
    }

    /// BLOK-377: a step's `retries` is how many times it is retried, over the queue's
    /// `maxAttempts` and under it.
    #[tokio::test]
    async fn a_step_asks_for_more_tries_or_fewer_than_its_queue() {
        for (retries, tries) in [(9, 10), (1, 2), (0, 1)] {
            for dead_letter in [false, true] {
                let (worker, clock, down) =
                    failing(json!({ "retries": retries }), dead_letter).await;
                let mut last = None;
                while let Some(outcome) = worker.poll_once().await.unwrap() {
                    last = Some(outcome);
                    clock.advance_ms(BACKOFF_CAP_MS);
                }
                assert_eq!(down.0.load(Ordering::SeqCst), tries, "{last:?}");
                let ended = match last {
                    Some(QueueJobOutcome::FailedPermanent { error, .. }) => {
                        !dead_letter && error.code == "down"
                    }
                    Some(QueueJobOutcome::DeadLettered { error, .. }) => {
                        dead_letter && error.code == "down"
                    }
                    _ => false,
                };
                assert!(ended);
            }
        }
    }

    /// BLOK-382: a job whose run waits is no dead letter; it ends when its run does.
    #[tokio::test]
    async fn a_job_whose_run_waits_ends_with_it() {
        let store = Arc::new(MemoryStore::new());
        let clock = Arc::new(FixedClock::new(1_000));
        let workflow = serde_json::from_value(json!({
            "name": "slow", "steps": [{ "wait": { "for": "1h" } }], "result": "done"
        }))
        .unwrap();
        let (engine, _) = EngineBuilder::new()
            .workflow("workflows/slow@1", workflow)
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .build()
            .unwrap();
        let engine = Arc::new(engine);
        store.enqueue(&job()).await.unwrap();
        let worker = QueueWorker::new(
            Arc::clone(&engine),
            Arc::clone(&store) as Arc<dyn DispatchStore>,
            Arc::clone(&clock) as Arc<dyn Clock>,
            "q",
            "workflows/slow@1",
            "w1",
        )
        .with_dead_letter(true);
        let outcome = worker.poll_once().await.unwrap().unwrap();
        assert!(
            matches!(outcome, QueueJobOutcome::Waiting { .. }),
            "{outcome:?}"
        );
        clock.advance_ms(EXPIRE_EVERY_MS);
        assert!(worker.poll_once().await.unwrap().is_none());
        assert_eq!(store.queue_stats(6_000).await.unwrap()[0].running, 1);

        clock.advance_ms(3_600_000);
        for run in engine.claim_runs(1).await.unwrap() {
            engine.run_claimed(run).await.unwrap();
        }
        assert!(worker.poll_once().await.unwrap().is_none());
        assert_eq!(store.dead_letters(None, 9).await.unwrap(), vec![]);
        let running = store.queue_stats(6_000).await.unwrap()[0].running;
        assert_eq!(running, 0, "the job did not end with its run");
    }

    /// BLOK-416: a job whose run was stopped is done: no retry and no dead letter.
    #[tokio::test]
    async fn a_job_whose_run_was_stopped_is_not_a_dead_letter() {
        let store = Arc::new(MemoryStore::new());
        let clock = Arc::new(FixedClock::new(1_000));
        let workflow = serde_json::from_value(json!({
            "name": "slow", "steps": [{ "wait": { "for": "1h" } }], "result": "done"
        }))
        .unwrap();
        let (engine, _) = EngineBuilder::new()
            .workflow("workflows/slow@1", workflow)
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .build()
            .unwrap();
        let engine = Arc::new(engine);
        store.enqueue(&job()).await.unwrap();
        let worker = QueueWorker::new(
            Arc::clone(&engine),
            Arc::clone(&store) as Arc<dyn DispatchStore>,
            Arc::clone(&clock) as Arc<dyn Clock>,
            "q",
            "workflows/slow@1",
            "w1",
        )
        .with_dead_letter(true);
        worker.poll_once().await.unwrap().unwrap();
        let target = blok_engine::SignalTarget::Run("job:job_1".to_owned());
        let (_, status) = engine
            .cancel_run(&target, "wrong order", None, true)
            .await
            .unwrap();
        assert_eq!(status, blok_engine::RunStatus::Cancelled);
        clock.advance_ms(3_600_000);
        assert!(worker.poll_once().await.unwrap().is_none());
        assert_eq!(store.dead_letters(None, 9).await.unwrap(), vec![]);
        let queues = store.queue_stats(3_700_000).await.unwrap();
        assert_eq!((queues[0].running, queues[0].ready), (0, 0));
    }

    fn open() -> JsonSchema {
        JsonSchema::object(std::collections::BTreeMap::new(), vec![])
    }

    /// A worker of a `deadLetter` queue allowing `max` attempts, and a message it claimed.
    async fn claimed_model_2(store: &Arc<MemoryStore>, max: u32) -> (QueueWorker, DispatchItem) {
        let (engine, _) = EngineBuilder::new().build().unwrap();
        let clock = Arc::new(FixedClock::new(1_000));
        let dispatch = Arc::clone(store) as Arc<dyn DispatchStore>;
        let worker = QueueWorker::new(Arc::new(engine), dispatch, clock, "q", "wf", "w1")
            .with_lease_ms(LEASE_MS)
            .with_max_attempts(max)
            .with_dead_letter(true);
        store.enqueue(&job()).await.unwrap();
        let item = worker.claim().await.unwrap().unwrap();
        (worker, item)
    }

    fn psp_timeout() -> BlokError {
        BlokError::new("psp_timeout", "no answer", "t/pay", ErrorCategory::Timeout)
            .with_retryable(true)
    }

    /// CLOUD-4: a retryable failure with attempts left waits for its backoff (1 s to 2 s after
    /// the first attempt) instead of coming back at once.
    #[tokio::test]
    async fn a_retry_on_a_dead_letter_queue_waits_for_its_backoff() {
        let store = Arc::new(MemoryStore::new());
        let (worker, item) = claimed_model_2(&store, 3).await;
        let outcome = worker.settle(item, Err(psp_timeout())).await.unwrap();
        assert!(
            matches!(outcome, QueueJobOutcome::Retried { .. }),
            "{outcome:?}"
        );
        let early = store
            .claim_ranked("q", "w2", LEASE_MS, 1_400)
            .await
            .unwrap();
        assert!(early.is_none(), "not before half the first backoff");
        let back = store
            .claim_ranked("q", "w2", LEASE_MS, 3_000)
            .await
            .unwrap();
        assert_eq!(back.map(|j| j.attempts), Some(2));
    }

    /// CLOUD-4: the last attempt's retryable failure, and any failure that is not retryable,
    /// move the message to the dead letters with the error, instead of marking it completed.
    #[tokio::test]
    async fn a_failure_that_ends_moves_to_the_dead_letters() {
        for (max, error, reason) in [
            (1, psp_timeout(), DeadReason::AttemptsExhausted),
            (
                3,
                BlokError::invalid_input("bad card", "t/pay"),
                DeadReason::Failed,
            ),
        ] {
            let store = Arc::new(MemoryStore::new());
            let (worker, item) = claimed_model_2(&store, max).await;
            let code = error.code.clone();
            let outcome = worker.settle(item, Err(error)).await.unwrap();
            assert!(
                matches!(outcome, QueueJobOutcome::DeadLettered { reason: r, .. } if r == reason),
                "{outcome:?}"
            );
            let dead = store.dead_letters(Some("q"), 10).await.unwrap();
            assert_eq!(dead.len(), 1);
            assert_eq!(
                (
                    dead[0].reason,
                    dead[0].error.as_ref().unwrap()["code"].as_str()
                ),
                (reason, Some(code.as_str()))
            );
            assert!(
                store
                    .claim_ranked("q", "w2", LEASE_MS, 99_000)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
    }

    /// A message's own `maxAttempts` wins over the queue's.
    #[tokio::test]
    async fn a_message_s_max_attempts_wins_over_the_queue_s() {
        let store = Arc::new(MemoryStore::new());
        let (worker, mut item) = claimed_model_2(&store, 5).await;
        item.max_attempts = Some(1);
        let outcome = worker.settle(item, Err(psp_timeout())).await.unwrap();
        assert!(
            matches!(outcome, QueueJobOutcome::DeadLettered { .. }),
            "{outcome:?}"
        );
    }

    /// CLOUD-221: a claim that filled up may leave others behind; one that did not is the last.
    #[tokio::test]
    async fn a_claim_of_many_says_whether_the_queue_may_hold_more() {
        let store = Arc::new(MemoryStore::new());
        let (worker, _) = claimed_model_2(&store, 3).await;
        for id in ["a", "b", "c"] {
            let id = id.to_owned();
            store.enqueue(&DispatchItem { id, ..job() }).await.unwrap();
        }
        // Three slots ask for two: claims come in powers of two.
        let first = worker.claim_many(3).await.unwrap();
        assert_eq!((first.jobs.len(), first.more), (2, true));
        let second = worker.claim_many(8).await.unwrap();
        assert_eq!((second.jobs.len(), second.more), (1, false));
    }

    /// BLOK-765: a claim that ran out by the clock while its job is under way here (a computer that
    /// slept, a busy database) is renewed, not claimed a second time by the worker that runs it.
    #[tokio::test]
    async fn a_worker_does_not_claim_the_job_it_is_running() {
        let (worker, clock, _) = failing(json!({}), false).await;
        let job = worker.claim().await.unwrap().unwrap();
        let held = HeldJob::new(&worker, &job.id);
        clock.advance_ms(LEASE_MS * 3);
        assert!(worker.claim().await.unwrap().is_none(), "it runs here");
        drop(held);
        clock.advance_ms(LEASE_MS * 3);
        assert!(worker.claim().await.unwrap().is_some(), "nobody runs it");
    }

    #[test]
    fn a_batch_is_a_power_of_two_within_the_free_slots() {
        for (free, size) in [(0, 1), (1, 1), (3, 2), (8, 8), (31, 16), (500, 32)] {
            assert_eq!(batch_size(free), size, "{free} free");
        }
    }

    #[test]
    fn backoff_doubles_from_one_second_up_to_five_minutes() {
        for (attempt, base) in [
            (0, 1_000),
            (1, 2_000),
            (3, 8_000),
            (12, 300_000),
            (40, 300_000),
        ] {
            let ms = backoff_ms(attempt);
            assert!((base / 2..=base).contains(&ms), "attempt {attempt}: {ms}");
        }
    }
}
