//! Durable Queue / Outbox worker consuming `DispatchStore` with lease release on retryable failure.

use std::sync::Arc;

use blok_domain::BlokError;
use blok_engine::{CallOptions, Clock, DispatchStore, Engine};
use serde_json::{Value, json};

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

    /// Claims and executes at most one pending job from `queue`.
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
        let opts = CallOptions {
            run_id: Some(format!("job:{}:{}", item.id, item.attempts)),
            ..CallOptions::default()
        };

        match self
            .engine
            .call_with_options(&self.workflow_id, payload, opts)
            .await
        {
            Ok(output) => {
                self.dispatch.complete(&item.id, &self.worker_id).await?;
                Ok(Some(QueueJobOutcome::Completed {
                    job_id: item.id,
                    output,
                }))
            }
            Err(error) => {
                if error.retryable && item.attempts < self.max_attempts {
                    self.dispatch
                        .release_claim(&item.id, &self.worker_id)
                        .await?;
                    Ok(Some(QueueJobOutcome::Retried {
                        job_id: item.id,
                        error,
                    }))
                } else {
                    self.dispatch.complete(&item.id, &self.worker_id).await?;
                    Ok(Some(QueueJobOutcome::FailedPermanent {
                        job_id: item.id,
                        error,
                    }))
                }
            }
        }
    }
}
