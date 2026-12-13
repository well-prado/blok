//! Durable Queue / Outbox worker consuming `DispatchStore` with lease release on retryable failure.

use std::sync::Arc;

use blok_domain::{BlokError, CODE_LEASE_LOST};
use blok_engine::{CallOptions, Clock, DispatchItem, DispatchStore, Engine};
use serde_json::{Value, json};

/// The error of a run that carries on without this attempt: another holder runs it
/// (`lease_lost`), or its engine retries it (`run_retrying`, ADR 0022).
const RUN_GOES_ON: [&str; 2] = [CODE_LEASE_LOST, "run_retrying"];

/// Result of processing a single claimed queue job.
#[derive(Debug)]
pub enum QueueJobOutcome {
    Completed { job_id: String, output: Value },
    Retried { job_id: String, error: BlokError },
    FailedPermanent { job_id: String, error: BlokError },
}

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
        }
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
        loop {
            tokio::time::sleep(every).await;
            let now = self.clock.now_ms();
            let beat = self
                .dispatch
                .heartbeat(job_id, &self.worker_id, self.lease_ms, now);
            if let Ok(false) = beat.await {
                return BlokError::lease_lost(job_id, "queue");
            }
        }
    }

    /// Claims and executes at most one pending job from `queue`; a job that loses its claim
    /// while it runs stops with `lease_lost`.
    pub async fn poll_once(&self) -> Result<Option<QueueJobOutcome>, BlokError> {
        let now = self.clock.now_ms();
        let Some(item) = self
            .dispatch
            .claim_next(&self.queue, &self.worker_id, self.lease_ms, now)
            .await?
        else {
            return Ok(None);
        };

        let payload = json!({
            "body": item.payload,
            "params": {
                "queue": item.queue,
                "jobId": item.id,
                "attempt": item.attempts,
            }
        });
        // One run per job: a retry replays it, so the steps it finished do not run again.
        let opts = CallOptions {
            run_id: Some(format!("job:{}", item.id)),
            caller_retries: Some(self.max_attempts),
            ..CallOptions::default()
        };

        let call = self
            .engine
            .call_with_options(&self.workflow_id, payload, opts);
        let outcome = tokio::select! {
            out = call => out,
            lost = self.keep_claim(&item.id) => return Err(lost),
        };
        self.settle(item, outcome).await.map(Some)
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
        // The run lives on: the job keeps its claim until it runs out and then comes back to a
        // free run. Releasing it now would spin on the run (and its attempts) meanwhile.
        if RUN_GOES_ON.contains(&error.code.as_str()) {
            return Ok(QueueJobOutcome::Retried {
                job_id: item.id,
                error,
            });
        }
        if error.retryable && item.attempts < self.max_attempts {
            self.dispatch
                .release_claim(&item.id, &self.worker_id)
                .await?;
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
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use blok_domain::ErrorCategory;
    use blok_engine::{DispatchStatus, EngineBuilder, FixedClock};
    use blok_store_memory::MemoryStore;

    use super::*;

    const LEASE_MS: u64 = 30_000;

    /// A job claimed on its last attempt, and the worker that holds it.
    async fn claimed(store: &Arc<MemoryStore>) -> (QueueWorker, DispatchItem) {
        let (engine, _) = EngineBuilder::new().build().unwrap();
        let clock = Arc::new(FixedClock::new(1_000));
        let dispatch = Arc::clone(store) as Arc<dyn DispatchStore>;
        let worker = QueueWorker::new(Arc::new(engine), dispatch, clock, "q", "wf", "w1")
            .with_lease_ms(LEASE_MS)
            .with_max_attempts(1);
        let job = DispatchItem {
            id: "job_1".to_owned(),
            queue: "q".to_owned(),
            payload: json!({}),
            status: DispatchStatus::Pending,
            claimed_by: None,
            lease_until_ms: None,
            attempts: 0,
            created_at_ms: 1_000,
        };
        store.enqueue(&job).await.unwrap();
        let item = store.claim_next("q", "w1", LEASE_MS, 1_000).await.unwrap();
        (worker, item.unwrap())
    }

    /// A4: a job whose run another replica holds (its claim ran out first), or whose engine
    /// retries it, was completed as failed and never ran again. It keeps its claim, even on
    /// its last attempt, and comes back once the claim runs out.
    #[tokio::test]
    async fn a_job_whose_run_goes_on_elsewhere_comes_back() {
        for code in RUN_GOES_ON {
            let store = Arc::new(MemoryStore::new());
            let (worker, item) = claimed(&store).await;
            let error = BlokError::new(code, "run held", "engine", ErrorCategory::Conflict);
            let outcome = worker.settle(item, Err(error)).await.unwrap();
            assert!(
                matches!(outcome, QueueJobOutcome::Retried { .. }),
                "{code}: {outcome:?}"
            );
            let early = store.claim_next("q", "w2", LEASE_MS, 2_000).await.unwrap();
            assert!(early.is_none(), "{code}: the claim holds until it runs out");
            let back = store.claim_next("q", "w2", LEASE_MS, 31_000).await.unwrap();
            assert_eq!(back.map(|j| j.id).as_deref(), Some("job_1"), "{code}");
        }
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
}
