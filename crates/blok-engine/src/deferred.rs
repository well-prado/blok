//! Effect-free steps ride the run's next durable write instead of a commit of their own.
//!
//! A node whose contract declares `effects: []` can run again on replay without harm, so its
//! result waits in memory and is written with the run's next durable write: a step with effects,
//! an undo record, a wait's wakeup or the run's end. A step with effects writes them as it starts,
//! before it acts: it may change what they read, and a replay after a crash that read it again would
//! go another way (BLOK-751). Results nothing durable used yet are lost in a crash and computed again
//! on replay.
//!
//! Every write retries with jittered backoff until it lands or the run's lease is lost (ADR 0022).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, CODE_LEASE_LOST, FailureKind};
use serde_json::Value;

use crate::ports::{
    BlockJournal, FAILED_FOR_GOOD, FailureEnd, Fence, NotedFailure, RunEvent, RunFailure,
    RunJournal, RunLease, RunRecord, RunStatus, RunValues, Signal, SignalTarget, UndoEntry,
    jitter_permille,
};
use crate::reads;
use crate::redact::Redactor;

type Pending = HashMap<String, Deferred>;

/// How much of a resumed run's finished steps is read at once and kept until the replay asks.
const REPLAY_BYTES: u64 = 8 * 1024 * 1024;

/// Where an execution is with what earlier generations of its run finished.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Before {
    /// There was none.
    #[default]
    Nothing,
    Unread,
    Reading,
    /// Read, with every failure that stands: one that is not in `finished` is not stored.
    Read,
}

/// One run's deferred steps. Executions of the same run at once share it: any of them writes all.
#[derive(Default)]
struct Deferred {
    executions: usize,
    /// Two executions held the run at once, so one may have stored steps the other has not run.
    shared: bool,
    /// Steps this execution looked for already: one it looks for again may be stored by now.
    looked: HashSet<String>,
    last_seq: u64,
    /// A value this execution stored hides something (BLOK-310).
    secret: bool,
    /// The key of the digests of what the run read (`reads.rs`), once it has any.
    read_key: Option<String>,
    /// `(seq, step_key, output)`, oldest first.
    steps: Vec<(u64, String, Value)>,
    /// Step key to the seq of its oldest entry in `steps`, so a lookup is not a scan: an `each`
    /// asks for every item's step, which made a long one quadratic (BLOK-171).
    first: HashMap<String, u64>,
    before: Before,
    /// Finished steps read at once when the run resumed, which the replay did not ask for yet
    /// (BLOK-744). A stored step never changes while its run is open.
    finished: HashMap<String, Value>,
    /// Held by the branch that stores what waits before its step acts.
    settling: Arc<tokio::sync::Mutex<()>>,
}

impl Deferred {
    fn get(&self, step_key: &str) -> Option<&Value> {
        let seq = *self.first.get(step_key)?;
        let at = self.steps.binary_search_by_key(&seq, |step| step.0).ok()?;
        self.steps.get(at).map(|(_, _, output)| output)
    }
}

/// `RunJournal` in front of the store: holds effect-free steps of the runs it tracks.
pub(crate) struct DeferredJournal {
    inner: Arc<dyn RunJournal>,
    pending: Arc<Mutex<Pending>>,
    /// How long a write keeps retrying: past a whole lease, another worker may hold the run.
    patience: Duration,
    redactor: Arc<Redactor>,
    /// The installation's part of the key of those digests; empty without one.
    secret: String,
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

/// Runs `write` until it lands. A refused fence, or a run that was stopped, ends it at once; a store that keeps failing for
/// `patience` ends it as a lost lease too, since the renewals failed with it.
async fn retried<F, Fut, T>(run_id: &str, patience: Duration, mut write: F) -> Result<T, BlokError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, BlokError>>,
{
    let deadline = tokio::time::Instant::now() + patience;
    let mut pause_ms: u64 = 50;
    loop {
        let err = match write().await {
            Ok(out) => return Ok(out),
            Err(err) if err.code == CODE_LEASE_LOST || err.cancels_run() => return Err(err),
            Err(err) => err,
        };
        let pause = Duration::from_millis(pause_ms * jitter_permille() / 1_000);
        if tokio::time::Instant::now() + pause >= deadline {
            let lost = BlokError::lease_lost(run_id, "journal");
            let message = format!("{} The journal kept failing: {}", lost.message, err.message);
            return Err(BlokError { message, ..lost });
        }
        tokio::time::sleep(pause).await;
        pause_ms = (pause_ms * 2).min(2_000);
    }
}

impl DeferredJournal {
    pub(crate) fn new(
        inner: Arc<dyn RunJournal>,
        patience: Duration,
        redactor: Arc<Redactor>,
    ) -> Self {
        Self {
            inner,
            pending: Arc::new(Mutex::new(HashMap::new())),
            patience,
            redactor,
            secret: String::new(),
        }
    }

    pub(crate) fn with_secret(mut self, secret: String) -> Self {
        self.secret = secret;
        self
    }

    /// Whether the step `step_key`, whose output is not stored, read what it had read before in
    /// this run; the first time, keeps a digest of it for the run's next durable write.
    pub(crate) async fn reads_the_same(
        &self,
        fence: &Fence,
        step_key: &str,
        output: &Value,
    ) -> Result<bool, BlokError> {
        let run_key = self.run_read_key(fence).await?;
        let now = Value::String(reads::digest(output, &run_key, &self.secret));
        let key = reads::read_key(step_key);
        if let Some(before) = self.done_step(fence, &key).await? {
            return Ok(before == now);
        }
        self.defer_step(fence, &key, &now).await?;
        Ok(true)
    }

    /// Whether the step `step_key` read something before in this run.
    pub(crate) async fn has_read(&self, fence: &Fence, step_key: &str) -> Result<bool, BlokError> {
        let before = self.done_step(fence, &reads::read_key(step_key)).await?;
        Ok(before.is_some())
    }

    async fn run_read_key(&self, fence: &Fence) -> Result<String, BlokError> {
        let known = |journal: &Self| {
            let runs = lock(&journal.pending);
            runs.get(&fence.run_id).and_then(|run| run.read_key.clone())
        };
        if let Some(key) = known(self) {
            return Ok(key);
        }
        let stored = self.done_step(fence, reads::RUN_KEY).await?;
        let (key, new) = match stored {
            Some(Value::String(key)) => (key, false),
            _ => (reads::new_key()?, true),
        };
        // Two steps side by side: the first one's key is the run's.
        let (key, mine) = match lock(&self.pending).get_mut(&fence.run_id) {
            Some(run) => {
                let mine = run.read_key.is_none();
                (run.read_key.get_or_insert(key).clone(), mine)
            }
            None => (key, true),
        };
        if new && mine {
            self.defer_step(fence, reads::RUN_KEY, &Value::String(key.clone()))
                .await?;
        }
        Ok(key)
    }

    /// Whether it kept one that the database alone tells what it is of: no secret joins its key.
    pub(crate) fn has_open_reads(&self, run_id: &str) -> bool {
        self.secret.is_empty() && self.has_reads(run_id)
    }

    /// Whether this execution kept a digest, which the end of the run erases.
    pub(crate) fn has_reads(&self, run_id: &str) -> bool {
        let runs = lock(&self.pending);
        runs.get(run_id).is_some_and(|run| run.read_key.is_some())
    }

    /// Remembers that the run stores something the redactor hides, if `value` does: only such a
    /// run is read again at its end.
    pub(crate) fn note(&self, run_id: &str, value: &Value) {
        let known = |run: &Deferred| run.secret;
        if lock(&self.pending).get(run_id).is_none_or(known) || !self.redactor.finds(value) {
            return;
        }
        self.note_secret(run_id);
    }

    pub(crate) fn note_secret(&self, run_id: &str) {
        if let Some(run) = lock(&self.pending).get_mut(run_id) {
            run.secret = true;
        }
    }

    /// `note` for what a block or a lone step commits outside this journal.
    pub(crate) fn note_held(&self, run_id: &str, held: &BlockJournal) {
        for (_, value) in held.steps.iter().chain(&held.undos).chain([&held.marker]) {
            self.note(run_id, value);
        }
    }

    pub(crate) fn has_secret(&self, run_id: &str) -> bool {
        lock(&self.pending)
            .get(run_id)
            .is_some_and(|run| run.secret)
    }

    /// Starts deferring the run's effect-free steps (the engine does it for a top-level run).
    pub(crate) fn track(&self, fence: &Fence) -> Tracked {
        let run_id = fence.run_id.as_str();
        let mut pending = lock(&self.pending);
        let run = pending.entry(run_id.to_owned()).or_default();
        if run.executions == 0 && fence.generation > 1 {
            run.before = Before::Unread;
        }
        run.executions += 1;
        run.shared |= run.executions > 1;
        Tracked {
            pending: Arc::clone(&self.pending),
            run_id: run_id.to_owned(),
        }
    }

    /// The result `step_key` already has, before running it. A run's first generation, in its only
    /// execution, has stored no step it looks for the first time, so it does not ask the store
    /// (BLOK-218).
    pub(crate) async fn done_step(
        &self,
        fence: &Fence,
        step_key: &str,
    ) -> Result<Option<Value>, BlokError> {
        if fence.generation == 1
            && let Some(run) = lock(&self.pending).get_mut(&fence.run_id)
            && !run.shared
            && run.looked.insert(step_key.to_owned())
        {
            return Ok(run.get(step_key).cloned());
        }
        self.get_step(&fence.run_id, step_key).await
    }

    /// Reads what a resumed run finished in one query, the first time it asks for a step: one
    /// query each made a wake cost more the older the run was (BLOK-744). Steps asked for
    /// meanwhile go to the store by themselves.
    async fn read_finished(&self, run_id: &str) -> Result<(), BlokError> {
        match lock(&self.pending).get_mut(run_id) {
            Some(run) if run.before == Before::Unread => run.before = Before::Reading,
            _ => return Ok(()),
        }
        let steps = self.inner.finished_steps(run_id, REPLAY_BYTES).await?;
        if let Some(run) = lock(&self.pending).get_mut(run_id) {
            run.finished = steps.into_iter().collect();
            run.before = Before::Read;
        }
        Ok(())
    }

    /// Keeps that `key` failed for good, with the run's next durable write: that of whatever the run
    /// does because of it (BLOK-752). A run that ends first does not store it.
    pub(crate) async fn keep_failure(
        &self,
        fence: &Fence,
        key: &str,
        error: &Value,
    ) -> Result<(), BlokError> {
        self.defer_step(fence, &format!("{key}{FAILED_FOR_GOOD}"), error)
            .await
    }

    /// The error by which `key` failed for good before. All of them come with the steps a resumed
    /// run reads at once, so a step that did not fail costs no query.
    pub(crate) async fn known_failure(
        &self,
        fence: &Fence,
        key: &str,
    ) -> Result<Option<Value>, BlokError> {
        let run_id = fence.run_id.as_str();
        let key = format!("{key}{FAILED_FOR_GOOD}");
        self.read_finished(run_id).await?;
        if let Some(run) = lock(&self.pending).get(run_id)
            && !run.shared
            && (run.before == Before::Read || fence.generation == 1)
        {
            let known = run.get(&key).or_else(|| run.finished.get(&key));
            return Ok(known.cloned());
        }
        self.inner.get_step(run_id, &key).await
    }

    /// Records that a step with effects starts, after the deferred results it may have used.
    pub(crate) async fn start_step(&self, event: &RunEvent, flush: bool) -> Result<(), BlokError> {
        let (upto, steps) = self.with_pending(&event.run_id, &[]);
        retried(&event.run_id, self.patience, || {
            self.inner.start_step(&steps, event, flush)
        })
        .await?;
        self.written(&event.run_id, upto);
        Ok(())
    }

    /// Stores the results that wait, until none does: branches beside may finish more meanwhile.
    /// One branch at a time, so that two do not write the same ones.
    pub(crate) async fn settle(&self, fence: &Fence) -> Result<(), BlokError> {
        let turn = |run: &Deferred| Arc::clone(&run.settling);
        let Some(turn) = lock(&self.pending).get(&fence.run_id).map(turn) else {
            return Ok(());
        };
        while self.defers(&fence.run_id) {
            let _mine = turn.lock().await;
            if self.defers(&fence.run_id) {
                self.flush(fence).await?;
            }
        }
        Ok(())
    }

    /// Whether results of the run wait for its next durable write.
    pub(crate) fn defers(&self, run_id: &str) -> bool {
        let runs = lock(&self.pending);
        runs.get(run_id).is_some_and(|run| !run.steps.is_empty())
    }

    /// Keeps an effect-free step's result for the run's next durable write. A run nobody tracks
    /// writes it now.
    pub(crate) async fn defer_step(
        &self,
        fence: &Fence,
        step_key: &str,
        output: &Value,
    ) -> Result<(), BlokError> {
        self.note(&fence.run_id, output);
        if let Some(run) = lock(&self.pending).get_mut(&fence.run_id) {
            run.last_seq += 1;
            run.first.entry(step_key.to_owned()).or_insert(run.last_seq);
            run.steps
                .push((run.last_seq, step_key.to_owned(), output.clone()));
            return Ok(());
        }
        self.save_steps(fence, &[(step_key.to_owned(), output.clone())])
            .await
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
            // A later entry of a written key is not looked up here: the store holds the first.
            run.steps.retain(|step| step.0 > upto);
            run.first.retain(|_, seq| *seq > upto);
        }
    }

    async fn flush(&self, fence: &Fence) -> Result<(), BlokError> {
        self.save_steps(fence, &[]).await
    }
}

#[async_trait]
impl RunJournal for DeferredJournal {
    async fn start_run(&self, record: &RunRecord) -> Result<RunLease, BlokError> {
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

    async fn tag_run(
        &self,
        run_id: &str,
        tags: &BTreeMap<String, String>,
    ) -> Result<(), BlokError> {
        self.inner.tag_run(run_id, tags).await
    }

    async fn start_child(&self, record: &RunRecord) -> Result<bool, BlokError> {
        self.inner.start_child(record).await
    }

    async fn begin_unwind(
        &self,
        fence: &Fence,
        error: &str,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        self.inner.begin_unwind(fence, error, updated_at_ms).await
    }

    async fn abandon_run(
        &self,
        run_id: &str,
        abandon: &crate::ports::RunAbandon,
    ) -> Result<bool, BlokError> {
        self.inner.abandon_run(run_id, abandon).await
    }

    async fn cancel_run(
        &self,
        target: &SignalTarget,
        cancel: &crate::ports::RunCancel,
        once: bool,
    ) -> Result<Vec<crate::ports::CancelledRun>, BlokError> {
        self.inner.cancel_run(target, cancel, once).await
    }

    async fn cancel_children(
        &self,
        run_id: &str,
        cancel: &crate::ports::RunCancel,
    ) -> Result<(), BlokError> {
        self.inner.cancel_children(run_id, cancel).await
    }

    async fn cancel_asked(&self, fence: &Fence) -> Result<bool, BlokError> {
        self.inner.cancel_asked(fence).await
    }

    async fn open_deadline(
        &self,
        fence: &Fence,
        step_key: &str,
        due_at_ms: u64,
    ) -> Result<(), BlokError> {
        self.inner.open_deadline(fence, step_key, due_at_ms).await
    }

    async fn close_deadline(&self, fence: &Fence, step_key: &str) -> Result<bool, BlokError> {
        self.inner.close_deadline(fence, step_key).await
    }

    async fn take_overdue_deadlines(
        &self,
        now_ms: u64,
        limit: u32,
    ) -> Result<Vec<crate::ports::OverdueDeadline>, BlokError> {
        self.inner.take_overdue_deadlines(now_ms, limit).await
    }

    async fn note_failure(&self, failure: &RunFailure) -> Result<(), BlokError> {
        self.inner.note_failure(failure).await
    }

    async fn take_failures(
        &self,
        now_ms: u64,
        until_ms: u64,
        limit: u32,
    ) -> Result<Vec<NotedFailure>, BlokError> {
        self.inner.take_failures(now_ms, until_ms, limit).await
    }

    async fn settle_failures(
        &self,
        failures: &[(String, FailureKind)],
        end: FailureEnd,
    ) -> Result<(), BlokError> {
        self.inner.settle_failures(failures, end).await
    }

    async fn complete_run(
        &self,
        fence: &Fence,
        status: RunStatus,
        output: Option<&Value>,
        error: Option<&str>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        self.complete_run_with_steps(fence, &[], status, output, error, updated_at_ms)
            .await
    }

    async fn complete_run_with_steps(
        &self,
        fence: &Fence,
        steps: &[(String, Value)],
        status: RunStatus,
        output: Option<&Value>,
        error: Option<&str>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        for value in steps.iter().map(|(_, value)| value).chain(output) {
            self.note(&fence.run_id, value);
        }
        let (upto, mut steps) = self.with_pending(&fence.run_id, steps);
        steps.retain(|(key, _)| !key.ends_with(FAILED_FOR_GOOD));
        retried(&fence.run_id, self.patience, || {
            self.inner
                .complete_run_with_steps(fence, &steps, status, output, error, updated_at_ms)
        })
        .await?;
        self.written(&fence.run_id, upto);
        Ok(())
    }

    async fn finished_steps(
        &self,
        run_id: &str,
        max_bytes: u64,
    ) -> Result<Vec<(String, Value)>, BlokError> {
        self.inner.finished_steps(run_id, max_bytes).await
    }

    async fn get_step(&self, run_id: &str, step_key: &str) -> Result<Option<Value>, BlokError> {
        self.read_finished(run_id).await?;
        // A replay asks for a step once: its result leaves the memory with it.
        let known = lock(&self.pending).get_mut(run_id).and_then(|run| {
            let deferred = run.get(step_key).cloned();
            deferred.or_else(|| run.finished.remove(step_key))
        });
        match known {
            Some(output) => Ok(Some(output)),
            None => self.inner.get_step(run_id, step_key).await,
        }
    }

    async fn save_step(
        &self,
        fence: &Fence,
        step_key: &str,
        output: &Value,
    ) -> Result<(), BlokError> {
        self.save_steps(fence, &[(step_key.to_owned(), output.clone())])
            .await
    }

    async fn save_steps(&self, fence: &Fence, steps: &[(String, Value)]) -> Result<(), BlokError> {
        for (_, value) in steps {
            self.note(&fence.run_id, value);
        }
        let (upto, steps) = self.with_pending(&fence.run_id, steps);
        if steps.is_empty() {
            return Ok(());
        }
        retried(&fence.run_id, self.patience, || {
            self.inner.save_steps(fence, &steps)
        })
        .await?;
        self.written(&fence.run_id, upto);
        Ok(())
    }

    async fn record_undo(
        &self,
        fence: &Fence,
        step_key: &str,
        payload: &Value,
    ) -> Result<(), BlokError> {
        self.note(&fence.run_id, payload);
        self.flush(fence).await?;
        retried(&fence.run_id, self.patience, || {
            self.inner.record_undo(fence, step_key, payload)
        })
        .await
    }

    async fn list_undos(&self, run_id: &str) -> Result<Vec<UndoEntry>, BlokError> {
        self.inner.list_undos(run_id).await
    }

    async fn schedule_wakeup(
        &self,
        fence: &Fence,
        step_key: &str,
        wakeup_at_ms: Option<u64>,
        updated_at_ms: u64,
        events: &[String],
    ) -> Result<(), BlokError> {
        self.flush(fence).await?;
        retried(&fence.run_id, self.patience, || {
            self.inner
                .schedule_wakeup(fence, step_key, wakeup_at_ms, updated_at_ms, events)
        })
        .await
    }

    async fn signal(
        &self,
        target: &SignalTarget,
        name: &str,
        payload: &Value,
        dedupe_key: &str,
        at_ms: u64,
    ) -> Result<String, BlokError> {
        self.inner
            .signal(target, name, payload, dedupe_key, at_ms)
            .await
    }

    async fn take_signal(
        &self,
        fence: &Fence,
        name: &str,
        step_key: &str,
    ) -> Result<Option<Signal>, BlokError> {
        self.flush(fence).await?;
        let signal = retried(&fence.run_id, self.patience, || {
            self.inner.take_signal(fence, name, step_key)
        })
        .await?;
        if let Some(signal) = &signal {
            self.note(&fence.run_id, &signal.payload);
        }
        Ok(signal)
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

    async fn renew_lease(&self, fence: &Fence, until_ms: u64) -> Result<bool, BlokError> {
        self.inner.renew_lease(fence, until_ms).await
    }

    async fn redact_finished_input(&self, run_id: &str, input: &Value) -> Result<(), BlokError> {
        self.inner.redact_finished_input(run_id, input).await
    }

    async fn taken_signals(&self, run_id: &str) -> Result<Vec<(String, Signal)>, BlokError> {
        self.inner.taken_signals(run_id).await
    }

    async fn stored_values(&self, run_id: &str) -> Result<RunValues, BlokError> {
        self.inner.stored_values(run_id).await
    }

    async fn redact_finished(&self, run_id: &str, values: &RunValues) -> Result<(), BlokError> {
        self.inner.redact_finished(run_id, values).await
    }

    async fn release_run(
        &self,
        fence: &Fence,
        error: &str,
        updated_at_ms: u64,
        not_before_ms: Option<u64>,
    ) -> Result<(), BlokError> {
        self.flush(fence).await?;
        retried(&fence.run_id, self.patience, || {
            self.inner
                .release_run(fence, error, updated_at_ms, not_before_ms)
        })
        .await
    }

    async fn append_event(&self, event: &RunEvent) -> Result<(), BlokError> {
        retried(&event.run_id, self.patience, || {
            self.inner.append_event(event)
        })
        .await
    }

    async fn list_events(&self, run_id: &str) -> Result<Vec<RunEvent>, BlokError> {
        self.inner.list_events(run_id).await
    }

    async fn count_step_starts(
        &self,
        run_id: &str,
        step_key: &str,
        settled: &[String],
    ) -> Result<u32, BlokError> {
        self.inner
            .count_step_starts(run_id, step_key, settled)
            .await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Records the step keys of each write, one entry per call; fails the first `fail_ends` ends.
    #[derive(Default)]
    struct Writes {
        steps: Mutex<Vec<Vec<String>>>,
        fail_ends: Mutex<u32>,
        ends: Mutex<u32>,
        /// What `get_step` answers for every step.
        stored: Option<Value>,
        /// What `finished_steps` answers, and how many times each was asked.
        finished: Vec<(String, Value)>,
        asked: Mutex<(u32, Vec<String>)>,
        /// How many renewals go unanswered before `taken` answers; none answers without it.
        busy: Mutex<u32>,
        taken: Option<bool>,
    }

    #[async_trait]
    impl RunJournal for Writes {
        async fn start_run(&self, record: &RunRecord) -> Result<RunLease, BlokError> {
            Ok(record.lease.clone())
        }
        /// A store that is too busy to answer renewals.
        async fn renew_lease(&self, _: &Fence, _: u64) -> Result<bool, BlokError> {
            let answer = {
                let mut busy = self.busy.lock().unwrap();
                let answer = self.taken.filter(|_| *busy == 0);
                *busy = busy.saturating_sub(1);
                answer
            };
            match answer {
                Some(taken) => Ok(!taken),
                None => std::future::pending().await,
            }
        }
        async fn get_run(&self, _: &str) -> Result<Option<RunRecord>, BlokError> {
            Ok(None)
        }
        async fn complete_run(
            &self,
            _: &Fence,
            _: RunStatus,
            _: Option<&Value>,
            _: Option<&str>,
            _: u64,
        ) -> Result<(), BlokError> {
            let mut fail = self.fail_ends.lock().unwrap();
            if *fail > 0 {
                *fail -= 1;
                return Err(BlokError::unexpected("store down", "test"));
            }
            *self.ends.lock().unwrap() += 1;
            Ok(())
        }
        async fn get_step(&self, _: &str, key: &str) -> Result<Option<Value>, BlokError> {
            self.asked.lock().unwrap().1.push(key.to_owned());
            Ok(self.stored.clone())
        }
        async fn finished_steps(&self, _: &str, _: u64) -> Result<Vec<(String, Value)>, BlokError> {
            self.asked.lock().unwrap().0 += 1;
            Ok(self.finished.clone())
        }
        async fn save_step(&self, fence: &Fence, key: &str, out: &Value) -> Result<(), BlokError> {
            self.save_steps(fence, &[(key.to_owned(), out.clone())])
                .await
        }
        async fn save_steps(&self, _: &Fence, steps: &[(String, Value)]) -> Result<(), BlokError> {
            let keys = steps.iter().map(|(key, _)| key.clone()).collect();
            self.steps.lock().unwrap().push(keys);
            Ok(())
        }
        async fn record_undo(&self, _: &Fence, _: &str, _: &Value) -> Result<(), BlokError> {
            Ok(())
        }
        async fn list_undos(&self, _: &str) -> Result<Vec<UndoEntry>, BlokError> {
            Ok(Vec::new())
        }
        async fn schedule_wakeup(
            &self,
            _: &Fence,
            _: &str,
            _: Option<u64>,
            _: u64,
            _: &[String],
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

    fn fence(run_id: &str) -> Fence {
        Fence {
            run_id: run_id.to_owned(),
            generation: 1,
        }
    }

    #[tokio::test]
    async fn a_run_executing_twice_keeps_deferring_until_both_end() {
        let writes = Arc::new(Writes::default());
        let journal = DeferredJournal::new(
            Arc::clone(&writes) as Arc<dyn RunJournal>,
            Duration::from_secs(1),
            Arc::default(),
        );
        let r = fence("r");
        let first = journal.track(&r);
        let second = journal.track(&r);
        journal.defer_step(&r, "a", &json!(1)).await.unwrap();
        drop(first);
        journal.defer_step(&r, "b", &json!(2)).await.unwrap();
        assert_eq!(journal.get_step("r", "a").await.unwrap(), Some(json!(1)));
        journal.save_step(&r, "c", &json!(3)).await.unwrap();
        drop(second);
        journal.defer_step(&r, "d", &json!(4)).await.unwrap();
        let writes = writes.steps.lock().unwrap().clone();
        assert_eq!(writes, vec![vec!["a", "b", "c"], vec!["d"]]);
    }

    #[tokio::test]
    async fn what_waits_is_stored_with_a_start_or_before_the_step_acts() {
        let writes = Arc::new(Writes::default());
        let store = Arc::clone(&writes) as Arc<dyn RunJournal>;
        let journal = DeferredJournal::new(store, Duration::from_secs(1), Arc::default());
        let r = fence("r");
        let _tracked = journal.track(&r);
        let started = RunEvent {
            run_id: r.run_id.clone(),
            generation: r.generation,
            step_key: "pay".to_owned(),
            kind: crate::ports::RunEventKind::Started,
            at_ms: 1,
            detail: None,
        };
        journal.defer_step(&r, "a", &json!(1)).await.unwrap();
        journal.start_step(&started, true).await.unwrap();
        assert!(!journal.defers("r"));
        journal.settle(&r).await.unwrap();
        journal.defer_step(&r, "b", &json!(2)).await.unwrap();
        journal.settle(&r).await.unwrap();
        let writes = writes.steps.lock().unwrap().clone();
        assert_eq!(
            writes,
            vec![vec!["a"], vec!["b"]],
            "nothing waits, nothing is written"
        );
    }

    #[tokio::test]
    async fn only_a_lone_first_generation_skips_the_store_for_a_done_step() {
        let inner: Arc<dyn RunJournal> = Arc::new(Writes {
            stored: Some(json!("stored")),
            ..Writes::default()
        });
        let journal = DeferredJournal::new(inner, Duration::from_secs(1), Arc::default());
        let r = fence("r");
        let stored = Some(json!("stored"));
        assert_eq!(
            journal.done_step(&r, "a").await.unwrap(),
            stored,
            "nobody tracks it"
        );
        let first = journal.track(&r);
        assert_eq!(journal.done_step(&r, "a").await.unwrap(), None);
        journal.defer_step(&r, "a", &json!(1)).await.unwrap();
        assert_eq!(journal.done_step(&r, "a").await.unwrap(), Some(json!(1)));
        assert_eq!(journal.done_step(&r, "c").await.unwrap(), None);
        assert_eq!(
            journal.done_step(&r, "c").await.unwrap(),
            stored,
            "a step delivered twice finds what the first delivery stored"
        );
        let resumed = Fence {
            generation: 2,
            ..r.clone()
        };
        assert_eq!(journal.done_step(&resumed, "b").await.unwrap(), stored);
        // A second execution, even once the first ended, may find steps the first stored.
        let _second = journal.track(&r);
        drop(first);
        assert_eq!(journal.done_step(&r, "b").await.unwrap(), stored);
    }

    #[tokio::test]
    async fn a_resumed_run_reads_its_finished_steps_at_once() {
        let inner = Arc::new(Writes {
            finished: vec![("a".to_owned(), json!(1)), ("b".to_owned(), json!(2))],
            ..Writes::default()
        });
        let store = Arc::clone(&inner) as Arc<dyn RunJournal>;
        let journal = DeferredJournal::new(store, Duration::from_secs(1), Arc::default());
        let resumed = Fence {
            generation: 7,
            ..fence("r")
        };
        let tracked = journal.track(&resumed);
        for (key, stored) in [("a", Some(json!(1))), ("b", Some(json!(2))), ("c", None)] {
            assert_eq!(journal.done_step(&resumed, key).await.unwrap(), stored);
        }
        let asked = inner.asked.lock().unwrap().clone();
        assert_eq!(asked, (1, vec!["c".to_owned()]), "only the new step alone");
        // The next wake reads them again: another worker may have gone on meanwhile.
        drop(tracked);
        let _tracked = journal.track(&resumed);
        let again = journal.get_step("r", "a").await.unwrap();
        assert_eq!(again, Some(json!(1)));
        assert_eq!(inner.asked.lock().unwrap().0, 2);
        // A first generation has nothing to read.
        let _first = journal.track(&fence("new"));
        journal.get_step("new", "a").await.unwrap();
        assert_eq!(inner.asked.lock().unwrap().0, 2);
    }

    #[tokio::test]
    async fn an_end_the_store_fails_twice_is_still_recorded() {
        let writes = Arc::new(Writes::default());
        *writes.fail_ends.lock().unwrap() = 2;
        let journal = DeferredJournal::new(
            Arc::clone(&writes) as Arc<dyn RunJournal>,
            Duration::from_secs(5),
            Arc::default(),
        );
        let ended = journal
            .complete_run(&fence("r"), RunStatus::Completed, None, None, 1)
            .await;
        assert_eq!(ended.map_err(|e| e.code), Ok(()));
        assert_eq!(*writes.ends.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn a_store_that_keeps_failing_loses_the_lease() {
        let writes = Arc::new(Writes::default());
        *writes.fail_ends.lock().unwrap() = u32::MAX;
        let journal = DeferredJournal::new(
            Arc::clone(&writes) as Arc<dyn RunJournal>,
            Duration::from_millis(200),
            Arc::default(),
        );
        let ended = journal
            .complete_run(&fence("r"), RunStatus::Completed, None, None, 1)
            .await;
        assert_eq!(ended.map_err(|e| e.code), Err(CODE_LEASE_LOST.to_owned()));
    }

    /// Sleeps a second, then records that it finished.
    struct Slow {
        contract: blok_domain::NodeContract,
        finished: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait]
    impl crate::ports::NodeHandler for Slow {
        fn contract(&self) -> &blok_domain::NodeContract {
            &self.contract
        }
        async fn run(&self, _: Value, _: &crate::NodeContext) -> Result<Value, BlokError> {
            tokio::time::sleep(Duration::from_secs(1)).await;
            self.finished
                .store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(json!({}))
        }
    }

    /// A run of one step that takes a second, under a lease of 300 ms: how it ended, how long it
    /// took, and whether its step finished.
    async fn slow_run(store: Writes) -> (Result<Value, BlokError>, Duration, bool) {
        use blok_domain::{JsonSchema, NodeContract};
        let empty = || JsonSchema::object(std::collections::BTreeMap::new(), vec![]);
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Effects make the run durable, so it holds a lease to lose.
        let mut contract = NodeContract::new("t/slow@1", empty(), empty());
        contract.effects = vec!["http".to_owned()];
        let slow = Slow {
            contract,
            finished: Arc::clone(&finished),
        };
        let steps = json!([{ "name": "slow", "node": "t/slow@1" }]);
        let wf = json!({ "name": "Slow", "version": "1.0.0", "steps": steps });
        let wf: blok_domain::Workflow = serde_json::from_value(wf).unwrap();
        let (engine, _) = crate::EngineBuilder::new()
            .node(Arc::new(slow))
            .workflow("t/run@1", wf)
            .journal(Arc::new(store))
            .run_lease_ms(300)
            .build()
            .unwrap();
        let options = crate::CallOptions {
            run_id: Some("r".to_owned()),
            ..crate::CallOptions::default()
        };
        let start = std::time::Instant::now();
        let out = engine
            .call_with_options("t/run@1", json!({}), options)
            .await;
        let took = start.elapsed();
        tokio::time::sleep(Duration::from_millis(900)).await;
        let finished = finished.load(std::sync::atomic::Ordering::SeqCst);
        (out, took, finished)
    }

    /// BLOK-765: past the stop margin the journal is asked once more, and its answer decides.
    #[tokio::test]
    async fn a_run_whose_store_was_busy_past_the_margin_goes_on_unless_it_was_taken() {
        let busy = |taken| Writes {
            busy: Mutex::new(1),
            taken: Some(taken),
            ..Writes::default()
        };
        let (out, _, finished) = slow_run(busy(false)).await;
        assert!(out.is_ok() && finished, "{out:?}");
        let (out, _, finished) = slow_run(busy(true)).await;
        assert_eq!(out.unwrap_err().code, crate::ports::CODE_RUN_RETRYING);
        assert!(!finished, "another worker has the run");
    }

    #[tokio::test]
    async fn a_run_whose_renewals_go_unanswered_stops_before_its_lease_expires() {
        let (out, took, finished) = slow_run(Writes::default()).await;
        // The caller hears the run stopped without ending: it will still finish (ADR 0027).
        let err = out.unwrap_err();
        assert_eq!(err.code, crate::ports::CODE_RUN_RETRYING);
        let details = err.extra.and_then(|extra| extra.details);
        assert_eq!(
            details,
            Some(json!({ "runId": "r", "cause": CODE_LEASE_LOST }))
        );
        // The stop margin is a sixth of the lease, half of it for the last try: 275 ms of 300.
        assert!(took < Duration::from_millis(300), "stopped after {took:?}");
        assert!(!finished, "the step was cancelled");
    }
}
