//! Stopping a run (BLOK-416, ADR 0022 addendum). The request is written on the run, so it reaches
//! whichever process holds it: the holder's next step with effects is refused by the journal, its
//! next step without them by the flag its watchdog raises, and a run nobody holds becomes
//! `unwinding`, which a claim ends as it does any other.

use blok_domain::BlokError;
use futures::future::join_all;

use super::{Engine, RunAge, UndoRecord, in_time, unwound_error};
use crate::StopFlag;
use crate::context::CallOptions;
use crate::deferred::DeferredJournal;
use crate::ports::{
    CancelledRun, Fence, RunCancel, RunJournal, RunRecord, RunStatus, SignalTarget,
};

impl Engine {
    /// Stops a run, by id or key, and every run it started: it starts no more steps, undoes the
    /// ones that finished (unless `undo` is false) and ends `cancelled`. Returns the run's id and
    /// where it stands: `cancelled`, or `unwinding`/`running` while it still stops. Asking again
    /// changes nothing; a run that ended by itself fails with `run_already_finished`.
    pub async fn cancel_run(
        &self,
        target: &SignalTarget,
        reason: &str,
        by: Option<String>,
        undo: bool,
    ) -> Result<(String, RunStatus), BlokError> {
        let Some(journal) = &self.journal else {
            return Err(target.not_cancellable());
        };
        let cancel = RunCancel {
            reason: reason.to_owned(),
            by,
            at_ms: self.clock.now_ms(),
            undo,
        };
        let reached = journal.cancel_run(target, &cancel, false).await?;
        let (run_id, status) = first_run(target, &reached)?;
        join_all(reached.iter().map(|run| self.end_idle(journal, run))).await;
        crate::wake::wakeups().wake_runs();
        let now = journal.get_run(&run_id).await?;
        Ok((run_id, now.map_or(status, |run| run.status)))
    }

    /// Ends here and now a run nobody holds that has nothing to undo, so stopping it needs no
    /// worker. One with undos, or that another process took meanwhile, is left to the claim.
    async fn end_idle(&self, journal: &DeferredJournal, run: &CancelledRun) {
        let nothing_done = run.status == RunStatus::Unwinding
            && journal
                .list_undos(&run.run_id)
                .await
                .is_ok_and(|undos| undos.is_empty());
        if nothing_done
            && let Err(err) = self.resume_run(&run.run_id).await
            && !err.cancels_run()
        {
            let id = &run.run_id;
            self.log
                .info(&format!("run {id} is left to a worker to cancel: {err}"));
        }
    }

    /// What a stopped run, or one out of time, does before its undos: the runs it started meanwhile stop with it, and
    /// its finished steps stay when the request said so.
    pub(super) async fn stop_children(
        &self,
        options: &CallOptions,
        why: &BlokError,
        undos: &mut Vec<UndoRecord>,
    ) -> Result<(), BlokError> {
        let (Some(journal), Some(fence), None) = (&self.journal, &options.fence, &options.parent)
        else {
            return Ok(());
        };
        if why.times_run_out() {
            self.stop_started(journal, &fence.run_id).await?;
            crate::wake::wakeups().wake_runs();
            return Ok(());
        }
        let run = journal.get_run(&fence.run_id).await?;
        let Some(cancel) = run.and_then(|run| run.cancel) else {
            return Ok(());
        };
        if !cancel.undo {
            undos.clear();
        }
        let target = SignalTarget::Run(fence.run_id.clone());
        journal.cancel_run(&target, &cancel, false).await?;
        crate::wake::wakeups().wake_runs();
        Ok(())
    }

    /// A run started again (a queue job delivered again) after it was asked to stop, or while its
    /// undos ran, only goes on undoing: a step that failed for good never runs again. Its age is
    /// the one it had.
    pub(super) async fn read_again(
        &self,
        journal: &DeferredJournal,
        fence: &Fence,
        options: &mut CallOptions,
    ) -> Result<(), BlokError> {
        if fence.generation > 1
            && let Some(run) = journal.get_run(&fence.run_id).await?
        {
            options.age = Some(Box::new(RunAge::of(&run)));
            if let Some(error) = unwinding_error(&run) {
                options.unwinding.get_or_insert(error);
            }
        }
        Ok(())
    }

    /// Raises the flag every step reads before it starts, once the run was asked to stop. An
    /// error is left to the next look.
    pub(super) async fn see_cancel(
        &self,
        journal: &DeferredJournal,
        fence: &Fence,
        options: &CallOptions,
    ) {
        if let Some(seen) = &options.cancel_seen
            && !seen.is_up()
            && journal.cancel_asked(fence).await.unwrap_or(false)
        {
            seen.raise();
        }
    }
}

/// The flag of an execution, up from the start for one that only undoes a stopped run: then its
/// steps without effects do not run either, and a run that did nothing yet never completes.
pub(super) fn flag(options: &CallOptions) -> StopFlag {
    let stopping = options.unwinding.as_deref().map(unwound_error);
    StopFlag::new(stopping.is_some_and(|err| err.cancels_run()))
}

/// The error every step a run has not finished fails with, when it only goes on undoing.
pub(super) fn unwinding_error(run: &RunRecord) -> Option<String> {
    let stopping = run.status == RunStatus::Unwinding || run.cancel.is_some();
    stopping.then(|| run.error.clone().unwrap_or_default())
}

/// What a step's failure means for the run: one asked to stop meanwhile ends as that, whatever the
/// step, which may have given up because of it, says.
pub(super) fn or_stopped(options: &CallOptions, err: BlokError) -> BlokError {
    if err.stops_run() || err.cancels_run() {
        return err;
    }
    asked(options).err().unwrap_or(err)
}

/// `run_cancelled` once the run was asked to stop. Also after its last step, which may have ended
/// early because of it: such a run never completes (BLOK-463).
pub(super) fn asked(options: &CallOptions) -> Result<(), BlokError> {
    match &options.fence {
        Some(fence) if options.cancel_seen.as_ref().is_some_and(StopFlag::is_up) => {
            Err(BlokError::run_cancelled(&fence.run_id))
        }
        _ => Ok(()),
    }
}

/// A run that began to undo never completes, even when what it failed by, a read say, goes well now:
/// its undos may have changed that, and some may be left to do (BLOK-751). A called workflow goes on
/// to its caller, which has the undos.
pub(super) fn still_undoes(options: &CallOptions) -> Result<(), BlokError> {
    match (&options.unwinding, &options.sub_undos) {
        (Some(stopped), None) => Err(unwound_error(stopped)),
        _ => Ok(()),
    }
}

/// What keeps the next step from starting: the run was asked to stop, or its time is over.
pub(crate) fn stopped(options: &CallOptions, now: u64) -> Result<(), BlokError> {
    asked(options)?;
    in_time(options, now)
}

/// The run a request named, refused when it ended by itself or already undoes a failure.
pub(crate) fn first_run(
    target: &SignalTarget,
    reached: &[CancelledRun],
) -> Result<(String, RunStatus), BlokError> {
    let Some(run) = reached.first() else {
        return Err(target.not_cancellable());
    };
    if run.stops() {
        return Ok((run.run_id.clone(), run.status));
    }
    Err(run.not_going())
}
