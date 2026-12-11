//! Effect-free steps ride the run's next durable write instead of a commit of their own.
//!
//! A node whose contract declares `effects: []` can run again on replay without harm, so its
//! result waits in memory and is written with the run's next durable write: a step with effects,
//! an undo record, a wait's wakeup or the run's end. The waiting results go first, so a step with
//! effects is never stored before the effect-free results it used, and a replay after a crash
//! never pairs a cached effect with an input computed again. Results nothing durable used yet are
//! lost in a crash and computed again on replay.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use blok_domain::BlokError;
use serde_json::Value;

use crate::ports::{RunJournal, RunRecord, RunStatus, UndoEntry};

type Pending = HashMap<String, Deferred>;

/// One run's deferred steps. Executions of the same run at once share it: any of them writes all.
#[derive(Default)]
struct Deferred {
    executions: usize,
    last_seq: u64,
    /// `(seq, step_key, output)`, oldest first.
    steps: Vec<(u64, String, Value)>,
}

/// `RunJournal` in front of the store: holds effect-free steps of the runs it tracks.
pub(crate) struct DeferredJournal {
    inner: Arc<dyn RunJournal>,
    pending: Arc<Mutex<Pending>>,
}

/// A run that defers while this lives; dropping it forgets what was never written.
pub(crate) struct Tracked {
    pending: Arc<Mutex<Pending>>,
    run_id: String,
}

impl Drop for Tracked {
    fn drop(&mut self) {
        let mut pending = lock(&self.pending);
        if let Some(run) = pending.get_mut(&self.run_id) {
            run.executions -= 1;
            if run.executions == 0 {
                pending.remove(&self.run_id);
            }
        }
    }
}

fn lock(pending: &Mutex<Pending>) -> MutexGuard<'_, Pending> {
    pending.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DeferredJournal {
    pub(crate) fn new(inner: Arc<dyn RunJournal>) -> Self {
        Self {
            inner,
            pending: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Starts deferring the run's effect-free steps (the engine does it for a top-level run).
    pub(crate) fn track(&self, run_id: &str) -> Tracked {
        let mut pending = lock(&self.pending);
        pending.entry(run_id.to_owned()).or_default().executions += 1;
        Tracked {
            pending: Arc::clone(&self.pending),
            run_id: run_id.to_owned(),
        }
    }

    /// Keeps an effect-free step's result for the run's next durable write. A run nobody tracks
    /// writes it now.
    pub(crate) async fn defer_step(
        &self,
        run_id: &str,
        step_key: &str,
        output: &Value,
    ) -> Result<(), BlokError> {
        if let Some(run) = lock(&self.pending).get_mut(run_id) {
            run.last_seq += 1;
            run.steps
                .push((run.last_seq, step_key.to_owned(), output.clone()));
            return Ok(());
        }
        self.inner.save_step(run_id, step_key, output).await
    }

    /// The run's deferred steps followed by `extra`, and the last sequence among the deferred.
    fn with_pending(&self, run_id: &str, extra: &[(String, Value)]) -> (u64, Vec<(String, Value)>) {
        let pending = lock(&self.pending);
        let deferred = pending.get(run_id).map(|run| run.steps.as_slice());
        let deferred = deferred.unwrap_or_default();
        let upto = deferred.last().map_or(0, |step| step.0);
        let mut steps: Vec<(String, Value)> = deferred
            .iter()
            .map(|(_, key, output)| (key.clone(), output.clone()))
            .collect();
        steps.extend_from_slice(extra);
        (upto, steps)
    }

    /// Forgets the deferred steps a commit wrote; steps deferred while it ran stay.
    fn written(&self, run_id: &str, upto: u64) {
        if let Some(run) = lock(&self.pending).get_mut(run_id) {
            run.steps.retain(|step| step.0 > upto);
        }
    }

    async fn flush(&self, run_id: &str) -> Result<(), BlokError> {
        self.save_steps(run_id, &[]).await
    }
}

#[async_trait]
impl RunJournal for DeferredJournal {
    async fn start_run(&self, record: &RunRecord) -> Result<(), BlokError> {
        self.inner.start_run(record).await
    }

    async fn put_plan(
        &self,
        plan_hash: &str,
        workflow_id: &str,
        plan_json: &str,
    ) -> Result<(), BlokError> {
        self.inner.put_plan(plan_hash, workflow_id, plan_json).await
    }

    async fn get_plan(&self, plan_hash: &str) -> Result<Option<String>, BlokError> {
        self.inner.get_plan(plan_hash).await
    }

    async fn get_run(&self, run_id: &str) -> Result<Option<RunRecord>, BlokError> {
        self.inner.get_run(run_id).await
    }

    async fn complete_run(
        &self,
        run_id: &str,
        status: RunStatus,
        output: Option<&Value>,
        error: Option<&str>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        self.complete_run_with_steps(run_id, &[], status, output, error, updated_at_ms)
            .await
    }

    async fn complete_run_with_steps(
        &self,
        run_id: &str,
        steps: &[(String, Value)],
        status: RunStatus,
        output: Option<&Value>,
        error: Option<&str>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        let (upto, steps) = self.with_pending(run_id, steps);
        self.inner
            .complete_run_with_steps(run_id, &steps, status, output, error, updated_at_ms)
            .await?;
        self.written(run_id, upto);
        Ok(())
    }

    async fn get_step(&self, run_id: &str, step_key: &str) -> Result<Option<Value>, BlokError> {
        let deferred = lock(&self.pending).get(run_id).and_then(|run| {
            run.steps
                .iter()
                .find(|(_, key, _)| key == step_key)
                .map(|(_, _, output)| output.clone())
        });
        match deferred {
            Some(output) => Ok(Some(output)),
            None => self.inner.get_step(run_id, step_key).await,
        }
    }

    async fn save_step(
        &self,
        run_id: &str,
        step_key: &str,
        output: &Value,
    ) -> Result<(), BlokError> {
        self.save_steps(run_id, &[(step_key.to_owned(), output.clone())])
            .await
    }

    async fn save_steps(&self, run_id: &str, steps: &[(String, Value)]) -> Result<(), BlokError> {
        let (upto, steps) = self.with_pending(run_id, steps);
        if steps.is_empty() {
            return Ok(());
        }
        self.inner.save_steps(run_id, &steps).await?;
        self.written(run_id, upto);
        Ok(())
    }

    async fn record_undo(
        &self,
        run_id: &str,
        step_key: &str,
        payload: &Value,
    ) -> Result<(), BlokError> {
        self.flush(run_id).await?;
        self.inner.record_undo(run_id, step_key, payload).await
    }

    async fn list_undos(&self, run_id: &str) -> Result<Vec<UndoEntry>, BlokError> {
        self.inner.list_undos(run_id).await
    }

    async fn schedule_wakeup(
        &self,
        run_id: &str,
        step_key: &str,
        wakeup_at_ms: Option<u64>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        self.flush(run_id).await?;
        self.inner
            .schedule_wakeup(run_id, step_key, wakeup_at_ms, updated_at_ms)
            .await
    }

    async fn claim_runs(
        &self,
        worker: &str,
        now_ms: u64,
        lease_ms: u64,
        limit: u32,
    ) -> Result<Vec<RunRecord>, BlokError> {
        self.inner.claim_runs(worker, now_ms, lease_ms, limit).await
    }

    async fn renew_lease(
        &self,
        run_id: &str,
        owner: &str,
        until_ms: u64,
    ) -> Result<bool, BlokError> {
        self.inner.renew_lease(run_id, owner, until_ms).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Records the step keys of each write, one entry per call.
    #[derive(Default)]
    struct Writes(Mutex<Vec<Vec<String>>>);

    #[async_trait]
    impl RunJournal for Writes {
        async fn start_run(&self, _: &RunRecord) -> Result<(), BlokError> {
            Ok(())
        }
        async fn get_run(&self, _: &str) -> Result<Option<RunRecord>, BlokError> {
            Ok(None)
        }
        async fn complete_run(
            &self,
            _: &str,
            _: RunStatus,
            _: Option<&Value>,
            _: Option<&str>,
            _: u64,
        ) -> Result<(), BlokError> {
            Ok(())
        }
        async fn get_step(&self, _: &str, _: &str) -> Result<Option<Value>, BlokError> {
            Ok(None)
        }
        async fn save_step(&self, run_id: &str, key: &str, out: &Value) -> Result<(), BlokError> {
            self.save_steps(run_id, &[(key.to_owned(), out.clone())])
                .await
        }
        async fn save_steps(&self, _: &str, steps: &[(String, Value)]) -> Result<(), BlokError> {
            let keys = steps.iter().map(|(key, _)| key.clone()).collect();
            self.0.lock().unwrap().push(keys);
            Ok(())
        }
        async fn record_undo(&self, _: &str, _: &str, _: &Value) -> Result<(), BlokError> {
            Ok(())
        }
        async fn list_undos(&self, _: &str) -> Result<Vec<UndoEntry>, BlokError> {
            Ok(Vec::new())
        }
        async fn schedule_wakeup(
            &self,
            _: &str,
            _: &str,
            _: Option<u64>,
            _: u64,
        ) -> Result<(), BlokError> {
            Ok(())
        }
        async fn claim_runs(
            &self,
            _: &str,
            _: u64,
            _: u64,
            _: u32,
        ) -> Result<Vec<RunRecord>, BlokError> {
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn a_run_executing_twice_keeps_deferring_until_both_end() {
        let writes = Arc::new(Writes::default());
        let journal = DeferredJournal::new(Arc::clone(&writes) as Arc<dyn RunJournal>);
        let first = journal.track("r");
        let second = journal.track("r");
        journal.defer_step("r", "a", &json!(1)).await.unwrap();
        drop(first);
        journal.defer_step("r", "b", &json!(2)).await.unwrap();
        assert_eq!(journal.get_step("r", "a").await.unwrap(), Some(json!(1)));
        journal.save_step("r", "c", &json!(3)).await.unwrap();
        drop(second);
        journal.defer_step("r", "d", &json!(4)).await.unwrap();
        let writes = writes.0.lock().unwrap().clone();
        assert_eq!(writes, vec![vec!["a", "b", "c"], vec!["d"]]);
    }
}
