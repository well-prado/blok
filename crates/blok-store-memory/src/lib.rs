//! In-memory reference implementation of all 6 segregated Blok persistence traits (Ring 3).
//!
//! Zero external dependencies beyond `blok-domain` and `blok-engine`. Thread-safe (`Send + Sync`),
//! cheaply clonable (`Arc<RwLock<...>>`), and verified by the shared LSP Store Conformance Suite.
#![forbid(unsafe_code)]

#[cfg(any(test, feature = "conformance"))]
pub mod conformance;

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use async_trait::async_trait;
use blok_domain::{BlokError, FailureKind};
use blok_engine::{
    CancelledRun, ConcurrencyLeaseStore, DeadLetter, DeadReason, DeletedRuns, DispatchItem,
    DispatchStatus, DispatchStore, ExternalSpan, FAILED_FOR_GOOD, FailureEnd, Fence,
    IdempotencyStore, KeptWhy, MetadataRecord, NotedFailure, OpenSteps, OverdueDeadline, PathStep,
    QueueStats, RunAbandon, RunCancel, RunCursor, RunEvent, RunEventKind, RunFailure, RunJournal,
    RunLease, RunPage, RunRecord, RunRow, RunSearch, RunState, RunStatus, RunValues, Signal,
    SignalTarget, StudioMetadataStore, TraceQuery, TraceRun, TraceSpan, TraceStore, UndoEntry,
    is_try, kept_because, path_of, run_backoff_ms, run_error, run_key_busy, stops,
};
use serde_json::Value;

type IdemKey = (String, String, String, String);
type LeaseBucketKey = (String, String);
type MetaKey = (String, String);

#[derive(Debug, Default)]
struct MemoryState {
    runs: BTreeMap<String, RunRecord>,
    plans: BTreeMap<String, String>,
    steps: BTreeMap<(String, String), Value>,
    undos: BTreeMap<String, Vec<UndoEntry>>,
    /// Each run's events, with a `succeeded` per stored step, oldest first.
    events: BTreeMap<String, Vec<RunEvent>>,
    /// Signals by run and dedupe key.
    signals: BTreeMap<(String, String), StoredSignal>,
    /// Step deadlines by run and step: due time, and when it alerted.
    deadlines: BTreeMap<(String, String), (u64, Option<u64>)>,
    /// Failures to tell by run and kind: when due, and when told.
    failures: BTreeMap<(String, FailureKind), (RunFailure, u64, Option<u64>)>,
    idempotency: BTreeMap<IdemKey, (Value, Option<u64>)>,
    leases: BTreeMap<LeaseBucketKey, BTreeMap<String, u64>>,
    dispatch: Vec<DispatchItem>,
    /// The error each message's last run ended with (queue model 2).
    dispatch_errors: BTreeMap<String, Value>,
    dead: Vec<DeadLetter>,
    trace_runs: BTreeMap<String, TraceRun>,
    trace_spans: BTreeMap<String, Vec<TraceSpan>>,
    /// Each run's number, and the last one each workflow gave.
    numbers: BTreeMap<String, u64>,
    /// The tags its steps gave a run.
    late_tags: BTreeMap<String, BTreeMap<String, String>>,
    last_numbers: BTreeMap<String, u64>,
    /// Outside spans by trace id, then span id (CLOUD-15).
    external_spans: BTreeMap<String, BTreeMap<String, ExternalSpan>>,
    metadata: BTreeMap<MetaKey, MetadataRecord>,
}

#[derive(Debug, Clone)]
struct StoredSignal {
    name: String,
    payload: Value,
    at_ms: u64,
    /// The wait that took it.
    taken_by: Option<String>,
}

/// The order of a list of runs: newest first; of one millisecond, the ones with a journal, then the
/// later id, which came later.
fn order(a: &RunCursor, b: &RunCursor) -> std::cmp::Ordering {
    (b.started_at_ms.cmp(&a.started_at_ms))
        .then(b.durable.cmp(&a.durable))
        .then(b.run_id.cmp(&a.run_id))
}

fn is_open(run: &RunRecord) -> bool {
    matches!(run.status, RunStatus::Running | RunStatus::Waiting)
}

/// What a run that starts again is: still undoing, once its undos began or it was asked to stop.
fn resumed(run: &RunRecord) -> RunStatus {
    if run.status == RunStatus::Unwinding || run.cancel.is_some() {
        RunStatus::Unwinding
    } else {
        RunStatus::Running
    }
}

fn standing(run: &RunRecord) -> CancelledRun {
    CancelledRun {
        run_id: run.run_id.clone(),
        status: run.status,
        asked: run.cancel.is_some(),
    }
}

/// The oldest queued run of each key no open run holds becomes `running`, due now (CLOUD-33).
/// Adds the wait a suspended run leaves now to what it waited (BLOK-421).
fn count_wait(run: &mut RunRecord, now_ms: u64) {
    if run.status == RunStatus::Waiting {
        run.waited_ms += now_ms.saturating_sub(run.updated_at_ms);
    }
}

fn promote_queued(st: &mut MemoryState, now_ms: u64) {
    let mut first: BTreeMap<String, (u64, String)> = BTreeMap::new();
    for run in st.runs.values() {
        let (RunStatus::Queued, Some(key)) = (run.status, &run.run_key) else {
            continue;
        };
        let held = st
            .runs
            .values()
            .any(|other| other.run_key.as_ref() == Some(key) && is_open(other));
        let entry = (run.created_at_ms, run.run_id.clone());
        if !held && first.get(key).is_none_or(|kept| entry < *kept) {
            first.insert(key.clone(), entry);
        }
    }
    for (_, id) in first.into_values() {
        if let Some(run) = st.runs.get_mut(&id) {
            run.status = RunStatus::Running;
            run.waited_ms = now_ms.saturating_sub(run.created_at_ms);
            run.lease.next_at_ms = Some(now_ms);
            run.updated_at_ms = now_ms;
        }
    }
}

/// Shared in-memory store implementing all 6 segregated ISP traits.
#[derive(Debug, Default, Clone)]
pub struct MemoryStore {
    state: Arc<RwLock<MemoryState>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> Result<RwLockReadGuard<'_, MemoryState>, BlokError> {
        self.state
            .read()
            .map_err(|_| BlokError::unexpected("MemoryStore read lock poisoned.", "store.memory"))
    }

    fn write(&self) -> Result<RwLockWriteGuard<'_, MemoryState>, BlokError> {
        self.state
            .write()
            .map_err(|_| BlokError::unexpected("MemoryStore write lock poisoned.", "store.memory"))
    }
}

impl MemoryState {
    /// The run, when `fence` still holds it; `lease_lost` otherwise.
    fn fenced(&mut self, fence: &Fence) -> Result<&mut RunRecord, BlokError> {
        self.runs
            .get_mut(&fence.run_id)
            .filter(|run| run.lease.generation == fence.generation)
            .ok_or_else(|| BlokError::lease_lost(&fence.run_id, "store.memory"))
    }

    /// The run a request to stop names: by key the unfinished one that holds it, else the first in
    /// line; with `once`, the one the same request stopped before.
    fn to_cancel(&self, target: &SignalTarget, cancel: &RunCancel, once: bool) -> Option<String> {
        let key = match target {
            SignalTarget::Run(id) => return Some(id.clone()),
            SignalTarget::Key(key) => key,
        };
        let of_key = || {
            self.runs
                .values()
                .filter(|run| run.run_key.as_ref() == Some(key))
        };
        let before = of_key().find(|run| {
            let same = |asked: &RunCancel| asked.by == cancel.by;
            once && run.cancel.as_ref().is_some_and(same)
        });
        let order = |run: &&RunRecord| {
            let place = match run.status {
                RunStatus::Queued => 1,
                RunStatus::Unwinding => 2,
                _ => 0,
            };
            (place, run.created_at_ms, run.run_id.clone())
        };
        before
            .or_else(|| {
                of_key()
                    .filter(|run| run.status.is_open())
                    .min_by_key(order)
            })
            .map(|run| run.run_id.clone())
    }

    /// Asks every unfinished run started under this one to stop.
    fn cancel_started(&mut self, run_id: String, cancel: &RunCancel) -> Vec<CancelledRun> {
        let mut reached = Vec::new();
        let mut parents = vec![run_id];
        while let Some(parent) = parents.pop() {
            let children = self
                .runs
                .values()
                .filter(|run| run.parent_run_id.as_ref() == Some(&parent));
            for child in children.map(|run| run.run_id.clone()).collect::<Vec<_>>() {
                if self.ask_cancel(&child, cancel) {
                    reached.extend(self.runs.get(&child).map(standing));
                }
                parents.push(child);
            }
        }
        reached
    }

    /// Writes the request on one unfinished run; `false` when it changes nothing.
    fn ask_cancel(&mut self, run_id: &str, cancel: &RunCancel) -> bool {
        let Some(run) = self.runs.get_mut(run_id) else {
            return false;
        };
        let asked = is_open(run) || run.status == RunStatus::Queued;
        if !asked || run.cancel.is_some() {
            return false;
        }
        run.cancel = Some(cancel.clone());
        run.error = Some(BlokError::run_cancelled(run_id).to_string());
        run.updated_at_ms = cancel.at_ms;
        let until = run.lease.lease_until_ms;
        if run.status != RunStatus::Running || until.is_none_or(|until| until <= cancel.at_ms) {
            run.status = RunStatus::Unwinding;
            run.wakeup_step_key = None;
            run.wakeup_at_ms = None;
            run.lease = RunLease {
                generation: run.lease.generation + 1,
                next_at_ms: Some(cancel.at_ms),
                ..RunLease::default()
            };
        }
        true
    }

    /// Gives a run its number among its workflow's, once.
    fn number(&mut self, run: &TraceRun) {
        if self.numbers.contains_key(&run.run_id)
            || run.workflow_id.is_empty()
            || is_try(&run.run_id)
        {
            return;
        }
        let last = self
            .last_numbers
            .entry(run.workflow_id.clone())
            .or_default();
        *last += 1;
        self.numbers.insert(run.run_id.clone(), *last);
    }

    fn found(&self, search: &RunSearch) -> Vec<RunRow> {
        let durable = self.runs.values().map(|run| {
            let mut row = RunRow::durable(run.clone());
            if let Some(trace) = self.trace_runs.get(&run.run_id) {
                row.see(trace.trace_id.clone(), trace.duration_ms);
                let tags = &trace.facts.tags;
                row.facts.tags.extend(tags.clone());
            }
            if let Some(tags) = self.late_tags.get(&run.run_id) {
                row.facts.tags.extend(tags.clone());
            }
            row
        });
        let plain = self.trace_runs.values();
        let plain = plain.filter(|run| !self.runs.contains_key(&run.run_id));
        let rows = durable.chain(plain.cloned().map(RunRow::plain));
        let numbered = rows.map(|mut row| {
            row.number = self.numbers.get(&row.id).copied();
            row
        });
        // Somebody trying a workflow out is no run of the app.
        let real = numbered.filter(|row| !is_try(&row.id));
        real.filter(|row| row.matches(search)).collect()
    }

    /// Why a run may not be deleted now, if so.
    fn kept(&self, run_id: &str, now_ms: u64) -> Option<KeptWhy> {
        let Some(run) = self.runs.get(run_id) else {
            let traced = self.trace_runs.contains_key(run_id);
            return (!traced).then_some(KeptWhy::NotFound);
        };
        let parent = run.parent_run_id.as_ref().and_then(|id| self.runs.get(id));
        let job = run_id.strip_prefix("job:");
        let dead = job.is_some_and(|job| self.dead.iter().any(|dead| dead.item.id == job));
        let parent_open = parent.is_some_and(|run| !run.status.has_ended());
        kept_because(run, parent_open, dead, now_ms)
    }

    fn forget_run(&mut self, run_id: &str) {
        self.runs.remove(run_id);
        self.steps.retain(|(run, _), _| run != run_id);
        self.signals.retain(|(run, _), _| run != run_id);
        self.deadlines.retain(|(run, _), _| run != run_id);
        self.undos.remove(run_id);
        self.events.remove(run_id);
        self.numbers.remove(run_id);
        self.late_tags.remove(run_id);
        self.trace_runs.remove(run_id);
        self.trace_spans.remove(run_id);
    }

    fn push_event(&mut self, event: RunEvent) {
        let events = self.events.entry(event.run_id.clone()).or_default();
        let seen = events.iter().any(|e| {
            (e.generation, &e.step_key, e.kind) == (event.generation, &event.step_key, event.kind)
        });
        if !seen {
            events.push(event);
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[async_trait]
impl RunJournal for MemoryStore {
    async fn tag_run(
        &self,
        run_id: &str,
        tags: &BTreeMap<String, String>,
    ) -> Result<(), BlokError> {
        let mut st = self.write()?;
        let kept = st.late_tags.entry(run_id.to_owned()).or_default();
        kept.extend(tags.clone());
        Ok(())
    }

    async fn start_run(&self, record: &RunRecord) -> Result<RunLease, BlokError> {
        let mut st = self.write()?;
        if let Some(existing) = st.runs.get_mut(&record.run_id) {
            if existing.status == RunStatus::Cancelled {
                return Err(BlokError::run_cancelled(&record.run_id));
            }
            if existing.plan_hash.is_none() {
                existing.plan_hash.clone_from(&record.plan_hash);
            }
            // A resumed run takes the lease unless a live holder has it (the claim that resumed it).
            let lease = &mut existing.lease;
            if lease
                .lease_until_ms
                .is_none_or(|until| until <= record.updated_at_ms)
            {
                lease.owner.clone_from(&record.lease.owner);
                lease.lease_until_ms = record.lease.lease_until_ms;
                lease.next_at_ms = record.lease.next_at_ms;
                lease.generation += 1;
                lease.attempt += 1;
            }
            count_wait(existing, record.updated_at_ms);
            existing.status = resumed(existing);
            existing.wakeup_step_key = None;
            existing.wakeup_at_ms = None;
            existing.updated_at_ms = record.updated_at_ms;
            return Ok(existing.lease.clone());
        }
        if let Some(key) = &record.run_key
            && record.status != RunStatus::Queued
            && st
                .runs
                .values()
                .any(|run| run.run_key.as_ref() == Some(key) && is_open(run))
        {
            return Err(run_key_busy(key, "store.memory"));
        }
        st.runs.insert(record.run_id.clone(), record.clone());
        Ok(record.lease.clone())
    }

    async fn get_run(&self, run_id: &str) -> Result<Option<RunRecord>, BlokError> {
        Ok(self.read()?.runs.get(run_id).cloned())
    }

    async fn begin_unwind(
        &self,
        fence: &Fence,
        error: &str,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        let mut st = self.write()?;
        let run = st.fenced(fence)?;
        run.status = RunStatus::Unwinding;
        run.error = Some(error.to_owned());
        run.updated_at_ms = updated_at_ms;
        Ok(())
    }

    async fn abandon_run(&self, run_id: &str, abandon: &RunAbandon) -> Result<bool, BlokError> {
        let mut st = self.write()?;
        let Some(run) = st.runs.get_mut(run_id) else {
            return Ok(false);
        };
        if !matches!(run.status, RunStatus::Stuck | RunStatus::Failed) {
            return Ok(false);
        }
        run.status = RunStatus::Abandoned;
        run.abandoned = Some(abandon.clone());
        run.updated_at_ms = abandon.at_ms;
        run.lease.next_at_ms = None;
        Ok(true)
    }

    async fn cancel_run(
        &self,
        target: &SignalTarget,
        cancel: &RunCancel,
        once: bool,
    ) -> Result<Vec<CancelledRun>, BlokError> {
        let mut st = self.write()?;
        let root = st.to_cancel(target, cancel, once);
        let Some(mut run) = root.and_then(|id| st.runs.get(&id).cloned()) else {
            return Ok(Vec::new());
        };
        st.ask_cancel(&run.run_id, cancel);
        run = st.runs.get(&run.run_id).cloned().unwrap_or(run);
        let mut reached = vec![standing(&run)];
        if !reached.iter().all(CancelledRun::stops) {
            return Ok(reached);
        }
        reached.extend(st.cancel_started(run.run_id, cancel));
        let working = reached
            .iter()
            .filter(|run| run.status == RunStatus::Running);
        working.for_each(|run| stops().raise(&run.run_id));
        Ok(reached)
    }

    async fn cancel_children(&self, run_id: &str, cancel: &RunCancel) -> Result<(), BlokError> {
        let reached = self.write()?.cancel_started(run_id.to_owned(), cancel);
        let working = reached
            .iter()
            .filter(|run| run.status == RunStatus::Running);
        working.for_each(|run| stops().raise(&run.run_id));
        Ok(())
    }

    async fn cancel_asked(&self, fence: &Fence) -> Result<bool, BlokError> {
        let st = self.read()?;
        let run = st.runs.get(&fence.run_id);
        Ok(run.is_some_and(|run| run.cancel.is_some() && run.status == RunStatus::Running))
    }

    async fn open_deadline(
        &self,
        fence: &Fence,
        step_key: &str,
        due_at_ms: u64,
    ) -> Result<(), BlokError> {
        self.write()?
            .deadlines
            .entry((fence.run_id.clone(), step_key.to_owned()))
            .or_insert((due_at_ms, None));
        Ok(())
    }

    async fn close_deadline(&self, fence: &Fence, step_key: &str) -> Result<bool, BlokError> {
        let key = (fence.run_id.clone(), step_key.to_owned());
        let removed = self.write()?.deadlines.remove(&key);
        Ok(removed.is_some_and(|(_, alerted)| alerted.is_some()))
    }

    async fn take_overdue_deadlines(
        &self,
        now_ms: u64,
        limit: u32,
    ) -> Result<Vec<OverdueDeadline>, BlokError> {
        let mut st = self.write()?;
        let open = |run_id: &str, st: &MemoryState| {
            st.runs.get(run_id).is_some_and(|run| {
                is_open(run) || matches!(run.status, RunStatus::Queued | RunStatus::Unwinding)
            })
        };
        let mut due: Vec<(u64, (String, String))> = st
            .deadlines
            .iter()
            .filter(|(key, (at, alerted))| alerted.is_none() && *at <= now_ms && open(&key.0, &st))
            .map(|(key, (at, _))| (*at, key.clone()))
            .collect();
        due.sort();
        due.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        let mut taken = Vec::with_capacity(due.len());
        for (at, key) in due {
            if let Some(entry) = st.deadlines.get_mut(&key) {
                entry.1 = Some(now_ms);
            }
            taken.push(OverdueDeadline {
                run_id: key.0,
                step_key: key.1,
                due_at_ms: at,
            });
        }
        Ok(taken)
    }

    async fn note_failure(&self, failure: &RunFailure) -> Result<(), BlokError> {
        let mut st = self.write()?;
        let waiting = |(_, _, told): &(RunFailure, u64, Option<u64>)| told.is_none();
        if !st.failures.get(&failure.key()).is_some_and(waiting) {
            let noted = (failure.clone(), failure.at_ms, None);
            st.failures.insert(failure.key(), noted);
        }
        Ok(())
    }

    async fn take_failures(
        &self,
        now_ms: u64,
        until_ms: u64,
        limit: u32,
    ) -> Result<Vec<NotedFailure>, BlokError> {
        let mut st = self.write()?;
        let due = st
            .failures
            .values()
            .filter(|f| f.2.is_none() && f.1 <= now_ms);
        let mut due: Vec<RunFailure> = due.map(|(failure, ..)| failure.clone()).collect();
        due.sort_by_key(|failure| (failure.at_ms, failure.key()));
        due.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        for failure in &due {
            if let Some(entry) = st.failures.get_mut(&failure.key()) {
                entry.1 = until_ms;
            }
        }
        let last_told = |group| {
            let alike = st.failures.values().filter(|f| f.0.group() == group);
            alike.filter_map(|f| f.2).max()
        };
        let noted = |failure: RunFailure| NotedFailure {
            run_status: st.runs.get(&failure.run_id).map(|run| run.status),
            last_told_ms: last_told(failure.group()),
            failure,
        };
        Ok(due.into_iter().map(noted).collect())
    }

    async fn settle_failures(
        &self,
        failures: &[(String, FailureKind)],
        end: FailureEnd,
    ) -> Result<(), BlokError> {
        let mut st = self.write()?;
        for key in failures {
            match (end, st.failures.get_mut(key)) {
                (FailureEnd::Told(at), Some(entry)) => entry.2 = Some(at),
                (FailureEnd::Later(at), Some(entry)) => entry.1 = at,
                (FailureEnd::Dropped, _) => drop(st.failures.remove(key)),
                (_, None) => {}
            }
        }
        Ok(())
    }

    async fn start_child(&self, record: &RunRecord) -> Result<bool, BlokError> {
        if self.read()?.runs.contains_key(&record.run_id) {
            return Ok(false);
        }
        self.start_run(record).await?;
        Ok(true)
    }

    async fn put_plan(
        &self,
        plan_hash: &str,
        _workflow_id: &str,
        plan_json: &str,
    ) -> Result<(), BlokError> {
        self.write()?
            .plans
            .entry(plan_hash.to_owned())
            .or_insert_with(|| plan_json.to_owned());
        Ok(())
    }

    async fn get_plan(&self, plan_hash: &str) -> Result<Option<String>, BlokError> {
        Ok(self.read()?.plans.get(plan_hash).cloned())
    }

    async fn complete_run(
        &self,
        fence: &Fence,
        status: RunStatus,
        output: Option<&Value>,
        error: Option<&str>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        let mut st = self.write()?;
        let run = st.fenced(fence)?;
        run.status = status;
        run.output = output.cloned();
        run.error = error.map(ToOwned::to_owned);
        run.wakeup_step_key = None;
        run.wakeup_at_ms = None;
        run.updated_at_ms = updated_at_ms;
        run.lease.owner = None;
        run.lease.lease_until_ms = None;
        if status != RunStatus::Completed {
            let stands =
                |run: &str, key: &str| run == fence.run_id && key.ends_with(FAILED_FOR_GOOD);
            st.steps.retain(|(run, key), _| !stands(run, key));
        }
        Ok(())
    }

    async fn get_step(&self, run_id: &str, step_key: &str) -> Result<Option<Value>, BlokError> {
        Ok(self
            .read()?
            .steps
            .get(&(run_id.to_owned(), step_key.to_owned()))
            .cloned())
    }

    async fn finished_steps(
        &self,
        run_id: &str,
        max_bytes: u64,
    ) -> Result<Vec<(String, Value)>, BlokError> {
        let state = self.read()?;
        let mut left = max_bytes;
        let of_run = state.steps.iter().filter(|((run, _), _)| run == run_id);
        let (failed, steps): (Vec<_>, Vec<_>) =
            of_run.partition(|((_, key), _)| key.ends_with(FAILED_FOR_GOOD));
        let fits = steps.into_iter().take_while(|(_, output)| {
            let bytes = output.to_string().len() as u64;
            let fits = bytes <= left;
            left = left.saturating_sub(bytes);
            fits
        });
        Ok(failed
            .into_iter()
            .chain(fits)
            .map(|((_, key), output)| (key.clone(), output.clone()))
            .collect())
    }

    async fn save_step(
        &self,
        fence: &Fence,
        step_key: &str,
        output: &Value,
    ) -> Result<(), BlokError> {
        let mut st = self.write()?;
        st.fenced(fence)?;
        let key = (fence.run_id.clone(), step_key.to_owned());
        if st.steps.contains_key(&key) {
            return Ok(());
        }
        st.steps.insert(key, output.clone());
        st.push_event(RunEvent {
            run_id: fence.run_id.clone(),
            generation: fence.generation,
            step_key: step_key.to_owned(),
            kind: RunEventKind::Succeeded,
            at_ms: now_ms(),
            detail: None,
        });
        Ok(())
    }

    async fn record_undo(
        &self,
        fence: &Fence,
        step_key: &str,
        payload: &Value,
    ) -> Result<(), BlokError> {
        let mut st = self.write()?;
        st.fenced(fence)?;
        let entries = st.undos.entry(fence.run_id.clone()).or_default();
        if entries.iter().any(|u| u.step_key == step_key) {
            return Ok(());
        }
        let seq = u64::try_from(entries.len() + 1).unwrap_or(u64::MAX);
        entries.push(UndoEntry {
            seq,
            step_key: step_key.to_owned(),
            payload: payload.clone(),
        });
        Ok(())
    }

    async fn list_undos(&self, run_id: &str) -> Result<Vec<UndoEntry>, BlokError> {
        Ok(self.read()?.undos.get(run_id).cloned().unwrap_or_default())
    }

    async fn schedule_wakeup(
        &self,
        fence: &Fence,
        step_key: &str,
        wakeup_at_ms: Option<u64>,
        updated_at_ms: u64,
        events: &[String],
    ) -> Result<(), BlokError> {
        let mut st = self.write()?;
        let run = st.fenced(fence)?;
        let stops = run.cancel.is_some();
        run.status = if stops {
            RunStatus::Unwinding
        } else {
            RunStatus::Waiting
        };
        run.wakeup_step_key = Some(step_key.to_owned());
        run.wakeup_at_ms = wakeup_at_ms;
        run.updated_at_ms = updated_at_ms;
        run.lease = RunLease {
            generation: run.lease.generation,
            next_at_ms: if stops {
                Some(updated_at_ms)
            } else {
                wakeup_at_ms
            },
            ..RunLease::default()
        };
        // A signal it waits for that came already wakes it now.
        let arrived = st.signals.iter().any(|((run_id, _), signal)| {
            run_id == &fence.run_id && signal.taken_by.is_none() && events.contains(&signal.name)
        });
        if arrived && let Some(run) = st.runs.get_mut(&fence.run_id) {
            run.lease.next_at_ms = Some(updated_at_ms);
        }
        Ok(())
    }

    async fn signal(
        &self,
        target: &SignalTarget,
        name: &str,
        payload: &Value,
        dedupe_key: &str,
        at_ms: u64,
    ) -> Result<String, BlokError> {
        let mut st = self.write()?;
        // The run that took this signal before, open or ended (BLOK-224), by key the newest run of
        // the key that holds it (BLOK-225): a later run never gets it (BLOK-227).
        let known = st
            .runs
            .values()
            .filter(|run| {
                target.names(run)
                    && st
                        .signals
                        .contains_key(&(run.run_id.clone(), dedupe_key.to_owned()))
            })
            .max_by_key(|run| (run.created_at_ms, &run.run_id));
        if let Some(run) = known {
            return Ok(run.run_id.clone());
        }
        let run = st
            .runs
            .values_mut()
            .find(|run| is_open(run) && target.names(run))
            .ok_or_else(|| target.not_found())?;
        if run.status == RunStatus::Waiting {
            run.lease.next_at_ms = Some(at_ms);
        }
        let run_id = run.run_id.clone();
        let signal = StoredSignal {
            name: name.to_owned(),
            payload: payload.clone(),
            at_ms,
            taken_by: None,
        };
        st.signals
            .insert((run_id.clone(), dedupe_key.to_owned()), signal);
        Ok(run_id)
    }

    async fn take_signal(
        &self,
        fence: &Fence,
        name: &str,
        step_key: &str,
    ) -> Result<Option<Signal>, BlokError> {
        let mut st = self.write()?;
        st.fenced(fence)?;
        let mine = |signal: &StoredSignal| signal.taken_by.as_deref() == Some(step_key);
        let pick = st
            .signals
            .iter_mut()
            .filter(|((run_id, _), signal)| {
                run_id == &fence.run_id
                    && signal.name == name
                    && (mine(signal) || signal.taken_by.is_none())
            })
            .min_by_key(|((_, dedupe), signal)| (!mine(signal), signal.at_ms, dedupe.clone()));
        Ok(pick.map(|(_, signal)| {
            signal.taken_by = Some(step_key.to_owned());
            Signal {
                payload: signal.payload.clone(),
                at_ms: signal.at_ms,
            }
        }))
    }

    async fn claim_runs(
        &self,
        worker: &str,
        now_ms: u64,
        lease_ms: u64,
        limit: u32,
    ) -> Result<Vec<RunRecord>, BlokError> {
        let mut st = self.write()?;
        promote_queued(&mut st, now_ms);
        let mut due: Vec<(u64, String)> = st
            .runs
            .values()
            .filter(|r| {
                matches!(
                    r.status,
                    RunStatus::Running | RunStatus::Waiting | RunStatus::Unwinding
                )
            })
            .filter(|r| r.lease.lease_until_ms.is_none_or(|until| until <= now_ms))
            .filter_map(|r| {
                let next = r.lease.next_at_ms.filter(|next| *next <= now_ms)?;
                Some((next, r.run_id.clone()))
            })
            .collect();
        due.sort();
        due.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        let mut claimed = Vec::with_capacity(due.len());
        for (_, id) in due {
            if let Some(run) = st.runs.get_mut(&id) {
                let lease = &mut run.lease;
                lease.owner = Some(worker.to_owned());
                lease.lease_until_ms = Some(now_ms.saturating_add(lease_ms));
                lease.generation += 1;
                lease.attempt += 1;
                lease.next_at_ms = Some(now_ms.saturating_add(run_backoff_ms(lease.attempt)));
                count_wait(run, now_ms);
                run.status = resumed(run);
                run.updated_at_ms = now_ms;
                claimed.push(run.clone());
            }
        }
        Ok(claimed)
    }

    async fn renew_lease(&self, fence: &Fence, until_ms: u64) -> Result<bool, BlokError> {
        let mut st = self.write()?;
        let Ok(run) = st.fenced(fence) else {
            return Ok(false);
        };
        let held = matches!(run.status, RunStatus::Running | RunStatus::Unwinding);
        if held {
            run.lease.lease_until_ms = Some(until_ms);
        }
        Ok(held)
    }

    async fn release_run(
        &self,
        fence: &Fence,
        error: &str,
        updated_at_ms: u64,
        not_before_ms: Option<u64>,
    ) -> Result<(), BlokError> {
        let mut st = self.write()?;
        let run = st.fenced(fence)?;
        run.updated_at_ms = updated_at_ms;
        run.lease.owner = None;
        run.lease.lease_until_ms = None;
        if run.cancel.is_some() {
            run.status = RunStatus::Unwinding;
            run.lease.next_at_ms = run.lease.next_at_ms.map(|_| updated_at_ms);
            return Ok(());
        }
        run.error = Some(error.to_owned());
        if let (Some(next), Some(wait)) = (run.lease.next_at_ms, not_before_ms) {
            run.lease.next_at_ms = Some(next.max(wait));
        }
        Ok(())
    }

    async fn redact_finished_input(&self, run_id: &str, input: &Value) -> Result<(), BlokError> {
        let mut st = self.write()?;
        if let Some(run) = st.runs.get_mut(run_id)
            && run.status.has_ended()
        {
            run.input = input.clone();
        }
        Ok(())
    }

    async fn taken_signals(&self, run_id: &str) -> Result<Vec<(String, Signal)>, BlokError> {
        let st = self.read()?;
        let ours = st.signals.iter().filter(|((run, _), _)| run == run_id);
        Ok(ours
            .filter_map(|(_, signal)| {
                let taken = Signal {
                    payload: signal.payload.clone(),
                    at_ms: signal.at_ms,
                };
                Some((signal.taken_by.clone()?, taken))
            })
            .collect())
    }

    async fn stored_values(&self, run_id: &str) -> Result<RunValues, BlokError> {
        let st = self.read()?;
        let of_run = |(id, _): &(String, String)| id == run_id;
        let undos = st.undos.get(run_id).into_iter().flatten();
        let started = st.events.get(run_id).into_iter().flatten();
        let mut children = BTreeMap::new();
        for event in started.filter(|event| event.kind == RunEventKind::Started) {
            let child = st.runs.get(&format!("{run_id}:{}", event.step_key));
            let child = child.filter(|c| c.parent_run_id.as_deref() == Some(run_id));
            if let Some(child) = child
                && child.status == RunStatus::Completed
                && let Some(output) = &child.output
            {
                children.insert(child.run_id.clone(), output.clone());
            }
        }
        Ok(RunValues {
            output: st.runs.get(run_id).and_then(|run| run.output.clone()),
            steps: (st.steps.iter())
                .filter(|(key, _)| of_run(key))
                .map(|((_, step), value)| (step.clone(), value.clone()))
                .collect(),
            undos: undos
                .map(|undo| (undo.step_key.clone(), undo.payload.clone()))
                .collect(),
            signals: (st.signals.iter())
                .filter(|(key, _)| of_run(key))
                .map(|((_, dedupe), signal)| (dedupe.clone(), signal.payload.clone()))
                .collect(),
            children: children.into_iter().collect(),
        })
    }

    async fn redact_finished(&self, run_id: &str, values: &RunValues) -> Result<(), BlokError> {
        let mut st = self.write()?;
        let ended = |run: &RunRecord| run.status.has_ended();
        if !st.runs.get(run_id).is_some_and(ended) {
            return Ok(());
        }
        let own = values.output.iter().map(|out| (run_id, out));
        let children = values.children.iter().map(|(id, out)| (id.as_str(), out));
        for (id, output) in own.chain(children) {
            if let Some(run) = st.runs.get_mut(id) {
                run.output = Some(output.clone());
            }
        }
        for (step, value) in &values.steps {
            let key = (run_id.to_owned(), step.clone());
            if let Some(stored) = st.steps.get_mut(&key) {
                stored.clone_from(value);
            }
        }
        for (step, value) in &values.undos {
            for undo in st.undos.get_mut(run_id).into_iter().flatten() {
                if undo.step_key == *step {
                    undo.payload.clone_from(value);
                }
            }
        }
        for (dedupe, value) in &values.signals {
            let key = (run_id.to_owned(), dedupe.clone());
            if let Some(signal) = st.signals.get_mut(&key) {
                signal.payload.clone_from(value);
            }
        }
        Ok(())
    }

    async fn append_event(&self, event: &RunEvent) -> Result<(), BlokError> {
        let mut st = self.write()?;
        st.fenced(&Fence {
            run_id: event.run_id.clone(),
            generation: event.generation,
        })?;
        // A run asked to stop starts no more steps; its undos do (BLOK-416).
        if event.kind == RunEventKind::Started
            && let Some(run) = st.runs.get(&event.run_id)
            && run.cancel.is_some()
            && run.status == RunStatus::Running
        {
            return Err(BlokError::run_cancelled(&event.run_id));
        }
        st.push_event(event.clone());
        Ok(())
    }

    async fn list_events(&self, run_id: &str) -> Result<Vec<RunEvent>, BlokError> {
        Ok(self.read()?.events.get(run_id).cloned().unwrap_or_default())
    }
}

#[async_trait]
impl IdempotencyStore for MemoryStore {
    async fn get(
        &self,
        workflow: &str,
        step_id: &str,
        runtime_kind: &str,
        key: &str,
        now_ms: u64,
    ) -> Result<Option<Value>, BlokError> {
        let st = self.read()?;
        let lookup = (
            workflow.to_owned(),
            step_id.to_owned(),
            runtime_kind.to_owned(),
            key.to_owned(),
        );
        Ok(st.idempotency.get(&lookup).and_then(|(val, exp)| {
            if exp.is_some_and(|e| e <= now_ms) {
                None
            } else {
                Some(val.clone())
            }
        }))
    }

    async fn set(
        &self,
        workflow: &str,
        step_id: &str,
        runtime_kind: &str,
        key: &str,
        value: &Value,
        ttl_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<(), BlokError> {
        let expires_at = ttl_ms.map(|ttl| now_ms.saturating_add(ttl));
        self.write()?.idempotency.insert(
            (
                workflow.to_owned(),
                step_id.to_owned(),
                runtime_kind.to_owned(),
                key.to_owned(),
            ),
            (value.clone(), expires_at),
        );
        Ok(())
    }

    async fn purge_expired(&self, now_ms: u64) -> Result<u64, BlokError> {
        let mut st = self.write()?;
        let before = st.idempotency.len();
        st.idempotency
            .retain(|_, (_, exp)| !exp.is_some_and(|e| e <= now_ms));
        Ok(u64::try_from(before - st.idempotency.len()).unwrap_or(0))
    }
}

#[async_trait]
impl ConcurrencyLeaseStore for MemoryStore {
    async fn acquire(
        &self,
        scope: &str,
        key: &str,
        limit: u32,
        owner_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<bool, BlokError> {
        if limit == 0 {
            return Ok(false);
        }
        let mut st = self.write()?;
        let bucket = st
            .leases
            .entry((scope.to_owned(), key.to_owned()))
            .or_default();
        bucket.retain(|_, exp| *exp > now_ms);
        let expires_at = now_ms.saturating_add(lease_ms);
        if bucket.contains_key(owner_id) {
            bucket.insert(owner_id.to_owned(), expires_at);
            return Ok(true);
        }
        if bucket.len() >= usize::try_from(limit).unwrap_or(usize::MAX) {
            return Ok(false);
        }
        bucket.insert(owner_id.to_owned(), expires_at);
        Ok(true)
    }

    async fn release(&self, scope: &str, key: &str, owner_id: &str) -> Result<(), BlokError> {
        let mut st = self.write()?;
        if let Some(bucket) = st.leases.get_mut(&(scope.to_owned(), key.to_owned())) {
            bucket.remove(owner_id);
        }
        Ok(())
    }

    async fn purge_expired(&self, now_ms: u64) -> Result<u64, BlokError> {
        let mut st = self.write()?;
        let mut purged: u64 = 0;
        for bucket in st.leases.values_mut() {
            let before = bucket.len();
            bucket.retain(|_, exp| *exp > now_ms);
            purged += u64::try_from(before - bucket.len()).unwrap_or(0);
        }
        st.leases.retain(|_, bucket| !bucket.is_empty());
        Ok(purged)
    }

    async fn active_count(&self, scope: &str, key: &str, now_ms: u64) -> Result<u32, BlokError> {
        let st = self.read()?;
        let count = st
            .leases
            .get(&(scope.to_owned(), key.to_owned()))
            .map_or(0, |b| b.values().filter(|&&exp| exp > now_ms).count());
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }
}

#[async_trait]
impl DispatchStore for MemoryStore {
    async fn enqueue(&self, item: &DispatchItem) -> Result<(), BlokError> {
        let mut st = self.write()?;
        if let Some(existing) = st.dispatch.iter_mut().find(|d| d.id == item.id) {
            *existing = item.clone();
        } else {
            st.dispatch.push(item.clone());
        }
        Ok(())
    }

    async fn claim_next(
        &self,
        queue: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<Option<DispatchItem>, BlokError> {
        let mut st = self.write()?;
        let candidate = st
            .dispatch
            .iter_mut()
            .filter(|d| d.queue == queue && claimable(d, now_ms))
            .min_by(|a, b| a.created_at_ms.cmp(&b.created_at_ms).then(a.id.cmp(&b.id)));

        let Some(item) = candidate else {
            return Ok(None);
        };
        item.status = DispatchStatus::Claimed;
        item.claimed_by = Some(worker_id.to_owned());
        item.lease_until_ms = Some(now_ms.saturating_add(lease_ms));
        item.attempts += 1;
        Ok(Some(item.clone()))
    }

    async fn heartbeat(
        &self,
        id: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<bool, BlokError> {
        let mut st = self.write()?;
        let Some(item) = st.dispatch.iter_mut().find(|d| d.id == id) else {
            return Ok(false);
        };
        if item.status == DispatchStatus::Claimed && item.claimed_by.as_deref() == Some(worker_id) {
            item.lease_until_ms = Some(now_ms.saturating_add(lease_ms));
            return Ok(true);
        }
        Ok(false)
    }

    async fn release_claim(&self, id: &str, worker_id: &str) -> Result<bool, BlokError> {
        let mut st = self.write()?;
        let Some(item) = st.dispatch.iter_mut().find(|d| d.id == id) else {
            return Ok(false);
        };
        if item.status == DispatchStatus::Claimed && item.claimed_by.as_deref() == Some(worker_id) {
            item.status = DispatchStatus::Pending;
            item.claimed_by = None;
            item.lease_until_ms = None;
            return Ok(true);
        }
        Ok(false)
    }

    async fn complete(&self, id: &str, worker_id: &str) -> Result<bool, BlokError> {
        let mut st = self.write()?;
        let Some(item) = st.dispatch.iter_mut().find(|d| d.id == id) else {
            return Ok(false);
        };
        if item.status == DispatchStatus::Claimed && item.claimed_by.as_deref() == Some(worker_id) {
            item.status = DispatchStatus::Completed;
            item.lease_until_ms = None;
            return Ok(true);
        }
        Ok(false)
    }

    async fn claim_ranked(
        &self,
        queue: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<Option<DispatchItem>, BlokError> {
        let mut st = self.write()?;
        let candidate = st
            .dispatch
            .iter_mut()
            .filter(|d| d.queue == queue && claimable(d, now_ms))
            .filter(|d| d.expires_at_ms.is_none_or(|at| at > now_ms))
            .min_by(|a, b| {
                (b.priority.cmp(&a.priority))
                    .then(a.created_at_ms.cmp(&b.created_at_ms))
                    .then(a.id.cmp(&b.id))
            });
        let Some(item) = candidate else {
            return Ok(None);
        };
        item.status = DispatchStatus::Claimed;
        item.claimed_by = Some(worker_id.to_owned());
        item.lease_until_ms = Some(now_ms.saturating_add(lease_ms));
        item.attempts += 1;
        Ok(Some(item.clone()))
    }

    async fn retry_later(
        &self,
        id: &str,
        worker_id: &str,
        run_after_ms: u64,
        error: &Value,
    ) -> Result<bool, BlokError> {
        let mut st = self.write()?;
        let Some(item) = st.dispatch.iter_mut().find(|d| held_by(d, id, worker_id)) else {
            return Ok(false);
        };
        item.status = DispatchStatus::Pending;
        item.claimed_by = None;
        item.lease_until_ms = None;
        item.run_after_ms = Some(run_after_ms);
        st.dispatch_errors.insert(id.to_owned(), error.clone());
        Ok(true)
    }

    async fn dead_letter(
        &self,
        id: &str,
        worker_id: &str,
        reason: DeadReason,
        error: &Value,
        now_ms: u64,
    ) -> Result<bool, BlokError> {
        let mut st = self.write()?;
        let Some(at) = st.dispatch.iter().position(|d| held_by(d, id, worker_id)) else {
            return Ok(false);
        };
        let item = st.dispatch.remove(at);
        st.dispatch_errors.remove(id);
        st.dead.push(DeadLetter {
            item,
            reason,
            error: Some(error.clone()),
            dead_at_ms: now_ms,
        });
        Ok(true)
    }

    async fn wait_for_run(&self, id: &str, worker_id: &str) -> Result<bool, BlokError> {
        let mut st = self.write()?;
        let Some(item) = st.dispatch.iter_mut().find(|d| held_by(d, id, worker_id)) else {
            return Ok(false);
        };
        item.status = DispatchStatus::Waiting;
        item.claimed_by = None;
        item.lease_until_ms = None;
        Ok(true)
    }

    async fn settle_waiting(&self, queue: &str, now_ms: u64) -> Result<u64, BlokError> {
        let mut guard = self.write()?;
        let st = &mut *guard;
        let mut still = 0;
        for mut item in std::mem::take(&mut st.dispatch) {
            if item.queue != queue || item.status != DispatchStatus::Waiting {
                st.dispatch.push(item);
                continue;
            }
            match st.runs.get(&format!("job:{}", item.id)) {
                Some(run) if run.status.is_open() => {
                    still += 1;
                    st.dispatch.push(item);
                }
                Some(run) if run.status.fails_job() => st.dead.push(DeadLetter {
                    error: Some(run_error(run.error.as_deref())),
                    item,
                    reason: DeadReason::Failed,
                    dead_at_ms: now_ms,
                }),
                _ => {
                    item.status = DispatchStatus::Completed;
                    st.dispatch.push(item);
                }
            }
        }
        Ok(still)
    }

    async fn expire(&self, queue: &str, now_ms: u64) -> Result<u64, BlokError> {
        let mut st = self.write()?;
        let (gone, kept): (Vec<_>, Vec<_>) =
            std::mem::take(&mut st.dispatch).into_iter().partition(|d| {
                d.queue == queue
                    && d.status == DispatchStatus::Pending
                    && d.expires_at_ms.is_some_and(|at| at <= now_ms)
            });
        st.dispatch = kept;
        let count = gone.len() as u64;
        for item in gone {
            let error = st.dispatch_errors.remove(&item.id);
            st.dead.push(DeadLetter {
                item,
                reason: DeadReason::Expired,
                error,
                dead_at_ms: now_ms,
            });
        }
        Ok(count)
    }

    async fn dead_letters(
        &self,
        queue: Option<&str>,
        limit: u32,
    ) -> Result<Vec<DeadLetter>, BlokError> {
        let st = self.read()?;
        let mut found: Vec<DeadLetter> = st
            .dead
            .iter()
            .filter(|d| queue.is_none_or(|q| d.item.queue == q))
            .cloned()
            .collect();
        found.sort_by(|a, b| {
            b.dead_at_ms
                .cmp(&a.dead_at_ms)
                .then(a.item.id.cmp(&b.item.id))
        });
        found.truncate(limit as usize);
        Ok(found)
    }

    async fn redrive(&self, id: &str, now_ms: u64) -> Result<bool, BlokError> {
        let mut st = self.write()?;
        let Some(at) = st.dead.iter().position(|d| d.item.id == id) else {
            return Ok(false);
        };
        if st.dispatch.iter().any(|d| d.id == id) {
            return Ok(false);
        }
        let mut item = st.dead.remove(at).item;
        item.status = DispatchStatus::Pending;
        item.claimed_by = None;
        item.lease_until_ms = None;
        item.attempts = 0;
        item.run_after_ms = None;
        item.expires_at_ms = None;
        item.created_at_ms = now_ms;
        st.dispatch.push(item);
        Ok(true)
    }

    async fn queue_stats(&self, now_ms: u64) -> Result<Vec<QueueStats>, BlokError> {
        let st = self.read()?;
        let mut by: BTreeMap<String, QueueStats> = BTreeMap::new();
        let entry = |by: &mut BTreeMap<String, QueueStats>, q: &str| {
            by.entry(q.to_owned()).or_insert_with(|| QueueStats {
                queue: q.to_owned(),
                ..QueueStats::default()
            });
        };
        for d in &st.dispatch {
            entry(&mut by, &d.queue);
            let Some(stats) = by.get_mut(&d.queue) else {
                continue;
            };
            match d.status {
                DispatchStatus::Claimed | DispatchStatus::Waiting => stats.running += 1,
                DispatchStatus::Pending if d.run_after_ms.is_some_and(|at| at > now_ms) => {
                    stats.delayed += 1;
                }
                DispatchStatus::Pending => {
                    stats.ready += 1;
                    let age = now_ms.saturating_sub(due_at(d));
                    stats.oldest_ready_ms = Some(stats.oldest_ready_ms.map_or(age, |a| a.max(age)));
                }
                DispatchStatus::Completed => {}
            }
        }
        for d in &st.dead {
            entry(&mut by, &d.item.queue);
            if let Some(stats) = by.get_mut(&d.item.queue) {
                stats.dead += 1;
            }
        }
        Ok(by.into_values().collect())
    }
}

/// Pending and due, or claimed with a lease that ran out.
fn claimable(d: &DispatchItem, now_ms: u64) -> bool {
    let due = d.run_after_ms.is_none_or(|at| at <= now_ms);
    (d.status == DispatchStatus::Pending && due)
        || (d.status == DispatchStatus::Claimed
            && d.lease_until_ms.is_some_and(|exp| exp <= now_ms))
}

/// When a message became due: its `run_after_ms`, else when it was queued.
fn due_at(d: &DispatchItem) -> u64 {
    d.run_after_ms.unwrap_or(d.created_at_ms)
}

fn held_by(d: &DispatchItem, id: &str, worker_id: &str) -> bool {
    d.id == id && d.status == DispatchStatus::Claimed && d.claimed_by.as_deref() == Some(worker_id)
}

#[async_trait]
impl TraceStore for MemoryStore {
    async fn save_run(&self, run: &TraceRun) -> Result<(), BlokError> {
        let mut st = self.write()?;
        let mut run = run.clone();
        // A resumed run keeps the trace of its first execution, as the SQL store does.
        if let Some(old) = st.trace_runs.get(&run.run_id) {
            run.trace_id = old.trace_id.clone().or(run.trace_id);
            run.parent_span_id = old.parent_span_id.clone().or(run.parent_span_id);
        }
        st.number(&run);
        st.trace_runs.insert(run.run_id.clone(), run);
        Ok(())
    }

    async fn save_span(&self, span: &TraceSpan) -> Result<(), BlokError> {
        self.write()?
            .trace_spans
            .entry(span.run_id.clone())
            .or_default()
            .push(span.clone());
        Ok(())
    }

    async fn query_runs(&self, query: &TraceQuery) -> Result<Vec<TraceRun>, BlokError> {
        let st = self.read()?;
        let mut out: Vec<TraceRun> = st
            .trace_runs
            .values()
            .filter(|r| {
                query
                    .workflow_id
                    .as_ref()
                    .is_none_or(|wf| &r.workflow_id == wf)
                    && query.ok.is_none_or(|ok| r.ok == ok)
                    && query.run_id.as_ref().is_none_or(|id| &r.run_id == id)
                    && query
                        .trace_id
                        .as_ref()
                        .is_none_or(|t| r.trace_id.as_ref() == Some(t))
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            b.started_at_ms
                .cmp(&a.started_at_ms)
                .then(b.run_id.cmp(&a.run_id))
        });
        if query.limit > 0 {
            out.truncate(usize::try_from(query.limit).unwrap_or(usize::MAX));
        }
        Ok(out)
    }

    async fn get_spans(&self, run_id: &str) -> Result<Vec<TraceSpan>, BlokError> {
        Ok(self
            .read()?
            .trace_spans
            .get(run_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn search_runs(&self, search: &RunSearch) -> Result<RunPage, BlokError> {
        let mut found = self.read()?.found(search);
        found.sort_by(|a, b| order(&a.cursor(), &b.cursor()));
        if let Some(after) = &search.after {
            found.retain(|run| order(&run.cursor(), after).is_gt());
        }
        Ok(RunPage::of(found, search.limit.max(1)))
    }

    async fn count_runs(&self, search: &RunSearch) -> Result<BTreeMap<RunState, u64>, BlokError> {
        let mut counts = BTreeMap::new();
        for run in self.read()?.found(search) {
            *counts.entry(run.status).or_default() += 1;
        }
        Ok(counts)
    }

    async fn run_paths(
        &self,
        runs: &[RunRow],
    ) -> Result<BTreeMap<String, Vec<PathStep>>, BlokError> {
        let st = self.read()?;
        let path = |run: &RunRow| {
            let events = st.events.get(&run.id).map_or(&[][..], Vec::as_slice);
            let keys = |kind: RunEventKind| {
                let of = events.iter().filter(move |event| event.kind == kind);
                of.map(|event| event.step_key.clone()).collect()
            };
            let open = OpenSteps {
                done: keys(RunEventKind::Succeeded),
                started: keys(RunEventKind::Started),
            };
            let spans = st.trace_spans.get(&run.id).map_or(&[][..], Vec::as_slice);
            (run.id.clone(), path_of(run, spans, &open))
        };
        Ok(runs.iter().map(path).collect())
    }

    async fn delete_runs(&self, run_ids: &[String], now_ms: u64) -> Result<DeletedRuns, BlokError> {
        let mut st = self.write()?;
        let mut done = DeletedRuns::default();
        for id in run_ids {
            match st.kept(id, now_ms) {
                Some(why) => done.kept.push((id.clone(), why)),
                None => done.deleted.push(id.clone()),
            }
        }
        for id in &done.deleted {
            st.forget_run(id);
        }
        Ok(done)
    }

    async fn save_external_spans(&self, spans: &[ExternalSpan]) -> Result<(), BlokError> {
        let mut st = self.write()?;
        for span in spans {
            st.external_spans
                .entry(span.trace_id.clone())
                .or_default()
                .entry(span.span_id.clone())
                .or_insert_with(|| span.clone());
        }
        Ok(())
    }

    async fn external_spans(
        &self,
        trace_id: &str,
        limit: u32,
    ) -> Result<Vec<ExternalSpan>, BlokError> {
        let st = self.read()?;
        let mut out: Vec<ExternalSpan> = st
            .external_spans
            .get(trace_id)
            .map(|spans| spans.values().cloned().collect())
            .unwrap_or_default();
        out.sort_by(|a, b| (a.start_unix_nano, &a.span_id).cmp(&(b.start_unix_nano, &b.span_id)));
        out.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(out)
    }
}

#[async_trait]
impl StudioMetadataStore for MemoryStore {
    async fn put_new(&self, record: &MetadataRecord) -> Result<bool, BlokError> {
        let at = (record.namespace.clone(), record.key.clone());
        let mut state = self.write()?;
        let none = !state.metadata.contains_key(&at);
        if none {
            state.metadata.insert(at, record.clone());
        }
        Ok(none)
    }

    async fn replace(
        &self,
        was: &serde_json::Value,
        record: &MetadataRecord,
    ) -> Result<bool, BlokError> {
        let mut state = self.write()?;
        let at = (record.namespace.clone(), record.key.clone());
        let same = state.metadata.get(&at).is_some_and(|m| &m.value == was);
        if same {
            state.metadata.insert(at, record.clone());
        }
        Ok(same)
    }

    async fn put(&self, record: &MetadataRecord) -> Result<(), BlokError> {
        self.write()?.metadata.insert(
            (record.namespace.clone(), record.key.clone()),
            record.clone(),
        );
        Ok(())
    }

    async fn get(&self, namespace: &str, key: &str) -> Result<Option<MetadataRecord>, BlokError> {
        Ok(self
            .read()?
            .metadata
            .get(&(namespace.to_owned(), key.to_owned()))
            .cloned())
    }

    async fn list(&self, namespace: &str) -> Result<Vec<MetadataRecord>, BlokError> {
        Ok(self
            .read()?
            .metadata
            .values()
            .filter(|m| m.namespace == namespace)
            .cloned()
            .collect())
    }

    async fn delete(&self, namespace: &str, key: &str) -> Result<bool, BlokError> {
        Ok(self
            .write()?
            .metadata
            .remove(&(namespace.to_owned(), key.to_owned()))
            .is_some())
    }
}
