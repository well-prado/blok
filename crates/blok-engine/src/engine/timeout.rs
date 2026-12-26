//! How long a whole run may take (BLOK-421): the workflow's `timeout`. Every step reads the clock
//! before it starts, so nothing watches a run: its age is on its row (made at, and how long it
//! waited), a crash resets nothing, and a run that waits is woken when its time is over.

use blok_domain::{BlokError, RunLimitsMs, RunTimeout};

use super::{Engine, LoadedWorkflow, unwound_error};
use crate::context::CallOptions;
use crate::deferred::DeferredJournal;
use crate::ports::{RunCancel, RunJournal, RunRecord, RunStatus};

/// What a run's journal says of its age.
#[derive(Debug, Clone, Copy)]
pub struct RunAge {
    made_at_ms: u64,
    waited_ms: u64,
}

/// When the time of a run is over (unix ms).
#[derive(Debug, Clone, Copy)]
pub struct RunEnds {
    /// Whatever the run does; a wait ends here too.
    total: Option<u64>,
    /// As long as it waits no more: a wait of the run moves it.
    running: Option<u64>,
}

impl RunEnds {
    fn new(limits: RunLimitsMs, age: RunAge) -> Self {
        let from = age.made_at_ms;
        Self {
            total: limits.total.map(|ms| from.saturating_add(ms)),
            running: limits
                .running
                .map(|ms| from.saturating_add(age.waited_ms).saturating_add(ms)),
        }
    }

    fn at(self) -> Option<u64> {
        [self.total, self.running].into_iter().flatten().min()
    }
}

impl RunAge {
    pub(super) const fn of(run: &RunRecord) -> Self {
        Self {
            made_at_ms: run.created_at_ms,
            waited_ms: run.waited_ms,
        }
    }
}

/// How long a run about to be resumed has waited, the wait it leaves now included.
pub(super) fn waited_until(run: &RunRecord, now: u64) -> u64 {
    let last = match run.status {
        RunStatus::Waiting => now.saturating_sub(run.updated_at_ms),
        _ => 0,
    };
    run.waited_ms.saturating_add(last)
}

/// When this execution's time is over: from the run's own age, or from now for a new one. A run
/// that undoes another failure has no limit: it ends with that failure. A workflow called as a
/// step runs in its caller's time.
pub(super) fn ends(wf: &LoadedWorkflow, options: &CallOptions, now: u64) -> Option<Box<RunEnds>> {
    if options.parent.is_some() {
        return options.ends.clone();
    }
    let fails_for_another = |text: &str| !unwound_error(text).times_run_out();
    if options.unwinding.as_deref().is_some_and(fails_for_another) {
        return None;
    }
    // `blokctl check` and the loader refuse a timeout that does not parse.
    let limits = wf.workflow.timeout.as_ref().map(RunTimeout::limits)?.ok()?;
    limits.shortest()?;
    let new = RunAge {
        made_at_ms: now,
        waited_ms: 0,
    };
    let age = options.age.as_deref().copied().unwrap_or(new);
    Some(Box::new(RunEnds::new(limits, age)))
}

/// `run_timeout` once the run's time is over.
pub(super) fn in_time(options: &CallOptions, now: u64) -> Result<(), BlokError> {
    match options.ends.as_deref().and_then(|ends| ends.at()) {
        Some(at) if at <= now => Err(BlokError::run_timeout(options.run_id.as_deref(), None)),
        _ => Ok(()),
    }
}

/// The wake-up of a suspended run: that of its waits, or the end of its time when it comes first.
pub(super) fn wake_at(options: &CallOptions, waits: Option<u64>) -> Option<u64> {
    let end = options.ends.as_deref().and_then(|ends| ends.total);
    [waits, end].into_iter().flatten().min()
}

impl Engine {
    /// A wait of a run without a journal, no longer than the run's time.
    pub(super) async fn sleep_in_run(
        &self,
        options: &CallOptions,
        ms: u64,
    ) -> Result<(), BlokError> {
        let now = self.clock.now_ms();
        let left = wake_at(options, None).map(|at| at.saturating_sub(now));
        let ms = left.map_or(ms, |left| ms.min(left));
        if ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
        }
        in_time(options, self.clock.now_ms())
    }

    /// Whether a run without a journal still has time for a step. For a durable one `JournalLayer`
    /// looks, once it knows that the step did not finish before.
    pub(super) fn plain_in_time(&self, options: &CallOptions) -> Result<(), BlokError> {
        match options.fence {
            Some(_) => Ok(()),
            None => in_time(options, self.clock.now_ms()),
        }
    }

    /// `err`, or `run_timeout` naming it when the run would only try again after its time is over.
    pub(super) async fn out_of_time(
        &self,
        options: &CallOptions,
        err: BlokError,
    ) -> Result<BlokError, BlokError> {
        let (Some(at), true) = (
            options.ends.as_deref().and_then(|ends| ends.at()),
            err.retryable,
        ) else {
            return Ok(err);
        };
        if !self.will_retry(options, &err).await? {
            return Ok(err);
        }
        let now = self.clock.now_ms();
        let asked = now.saturating_add(err.retry_after_ms().unwrap_or_default());
        let run = match (&self.journal, &options.fence) {
            (Some(journal), Some(fence)) => journal.get_run(&fence.run_id).await?,
            _ => None,
        };
        let next = run.and_then(|run| run.lease.next_at_ms).unwrap_or(now);
        if next.max(asked) < at {
            return Ok(err);
        }
        Ok(BlokError::run_timeout(
            options.run_id.as_deref(),
            Some(&err),
        ))
    }

    /// The runs a run out of time started stop with it, as those of a cancelled one do.
    pub(super) async fn stop_started(
        &self,
        journal: &DeferredJournal,
        run_id: &str,
    ) -> Result<(), BlokError> {
        let cancel = RunCancel {
            reason: "The run that started it took longer than its timeout.".to_owned(),
            by: Some(run_id.to_owned()),
            at_ms: self.clock.now_ms(),
            undo: true,
        };
        journal.cancel_children(run_id, &cancel).await
    }
}
