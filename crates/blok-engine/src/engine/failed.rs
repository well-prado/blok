//! A failure that stands (BLOK-752, ADR 0022): what a run does after a step failed for good (its
//! `onError`, a branch beside it, an undo) it did because of that failure. So the failure is kept,
//! with the run's next durable write, and a run that goes on after a crash does not try the step
//! again. One that is still to be tried again is never kept.
//!
//! The rows go when the run ends in a failure: whoever starts it again has the step tried again.

use blok_domain::error::NEVER_STORED_TEXT;
use blok_domain::never_store::caught_again;
use blok_domain::{BlokError, Scope, Step};
use serde_json::Value;
use tokio::sync::OnceCell;

use super::{
    Engine, SubUndos, UndoRecord, cancel, error_as_scope_value, out_of_step_retries, undo_key,
    unwound_error, wait_timeout,
};
use crate::context::CallOptions;
use crate::ports::RunJournal;

/// An error as its row holds it: of a step with `neverStore`, no text nor details (ADR 0083).
fn stored(err: &BlokError) -> Result<Value, BlokError> {
    serde_json::to_value(err.to_store())
        .map_err(|e| BlokError::unexpected(format!("Could not keep a failure: {e}"), "engine"))
}

/// The error back from its row. Its tries are over, whatever the attempts since say.
fn read_back(row: Value) -> Result<BlokError, BlokError> {
    let err: BlokError = serde_json::from_value(row)
        .map_err(|e| BlokError::unexpected(format!("Could not read a failure: {e}"), "engine"))?;
    let err = err.with_retryable(false);
    Ok(if err.message == NEVER_STORED_TEXT {
        err.into_private()
    } else {
        err
    })
}

impl Engine {
    /// Keeps that `key` (a step, an item, a block or a wait) failed for good. Not inside a
    /// `transaction`, which rolls back and is kept as a whole, nor of a run nothing resumes.
    pub(super) async fn keep_failure(
        &self,
        key: &str,
        err: &BlokError,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        let (Some(journal), Some(fence)) = (&self.journal, &options.fence) else {
            return Ok(());
        };
        let undoes = options.unwinding.is_some() || cancel::asked(options).is_err();
        let ends = err.stops_run() || err.cancels_run() || err.times_run_out();
        let within = options.transaction.is_some() || options.only_try;
        if undoes || ends || within || err.is_reread() {
            return Ok(());
        }
        journal.keep_failure(fence, key, &stored(err)?).await
    }

    /// `keep_failure`, unless the run will try again.
    pub(super) async fn keep_if_final(
        &self,
        key: &str,
        err: &BlokError,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        if self.goes_on_later(options, err).await? {
            return Ok(());
        }
        self.keep_failure(key, err, options).await
    }

    /// The failure of a `wait` whose time ran out, kept.
    pub(super) async fn ran_out(
        &self,
        wait_key: &str,
        event: &str,
        wf_id: &str,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        let late = wait_timeout(event, wf_id);
        self.keep_failure(wait_key, &late, options).await?;
        Err(late)
    }

    /// How `key` failed for good in an earlier attempt of this run.
    pub(super) async fn known_failure(
        &self,
        key: &str,
        options: &CallOptions,
    ) -> Result<Option<BlokError>, BlokError> {
        let (Some(journal), Some(fence), None) =
            (&self.journal, &options.fence, &options.transaction)
        else {
            return Ok(None);
        };
        let row = journal.known_failure(fence, key).await?;
        row.map(read_back).transpose()
    }

    /// Goes on from a step that failed for good before: it does not run again, what its called
    /// workflow did is there to undo, and its `onError` goes on where it was.
    pub(super) async fn failed_before(
        &self,
        wf_id: &str,
        step: &Step,
        err: BlokError,
        scope: &Scope,
        undos: &mut Vec<UndoRecord>,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        let sink = SubUndos::default();
        if self.is_workflow(&step.node, options) {
            let only_undoes = only_undoing(options);
            let ran = if let Some(list) = &step.each {
                let each = self.run_step_each(wf_id, step, list, scope, &only_undoes, &sink);
                each.await.map(|_| ())
            } else {
                let once = self.invoke_step_once(wf_id, step, None, scope, &only_undoes, &sink);
                once.await.map(|_| ())
            };
            unless_it_stops(ran)?;
        }
        undos.extend(sink.take());
        let err = cancel::or_stopped(options, err);
        if err.cancels_run() {
            return Err(err);
        }
        let told = self.after_failure(wf_id, step, err, scope, undos, options);
        match (told.await, &options.unwinding) {
            // The run only undoes, for the error it began with.
            (Err(own), Some(stopped)) if !own.stops_run() => Err(unwound_error(stopped)),
            (told, _) => told,
        }
    }

    /// The `onError` of a step that failed for good, then its error.
    pub(super) async fn after_failure(
        &self,
        wf_id: &str,
        step: &Step,
        err: BlokError,
        scope: &Scope,
        undos: &mut Vec<UndoRecord>,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        if let Some(failed) = &options.failed_step {
            failed.set(undo_key(options, &step.name));
        }
        let error = caught_again(error_as_scope_value(&err));
        let told = self.run_on_error(wf_id, step, error, scope, undos, options);
        match told.await {
            // It may tell of a value the run lost, and not turn that into an error others take.
            Err(own) if err.lost_a_value() && !self.goes_on_later(options, &own).await? => Err(err),
            Err(own) => Err(own),
            Ok(()) => Err(err),
        }
    }

    /// Keeps that an item of an `each` failed for good, for the ones beside it that still act.
    pub(super) async fn keep_item_failure(
        &self,
        step: &Step,
        key: &str,
        err: &BlokError,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        if !beside(step) {
            return Ok(());
        }
        let err = out_of_step_retries(step, options, err.clone());
        self.keep_if_final(key, &err, options).await
    }

    /// `known_failure` of an item others ran beside.
    pub(super) async fn known_item_failure(
        &self,
        step: &Step,
        key: &str,
        options: &CallOptions,
    ) -> Result<Option<BlokError>, BlokError> {
        if !beside(step) {
            return Ok(None);
        }
        self.known_failure(key, options).await
    }

    /// Whether an earlier attempt of the run began this item and left something of it. `events` are
    /// the keys of the run's events, read once and only after an item failed.
    pub(super) async fn item_began(
        &self,
        (step, idx): (&Step, usize),
        options: &CallOptions,
        events: &OnceCell<Vec<String>>,
    ) -> Result<bool, BlokError> {
        let (Some(journal), Some(fence)) = (&self.journal, &options.fence) else {
            return Ok(false);
        };
        if fence.generation <= 1 || !beside(step) {
            return Ok(false);
        }
        let read = || async {
            let events = journal.list_events(&fence.run_id).await?;
            Ok::<_, BlokError>(events.into_iter().map(|event| event.step_key).collect())
        };
        let item = undo_key(options, &format!("{}[{idx}]", step.name));
        let of_item = |key: &String| {
            let rest = key.strip_prefix(&item);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(':'))
        };
        Ok(events.get_or_try_init(read).await?.iter().any(of_item))
    }

    /// Finds what an item that failed for good before has to undo.
    pub(super) async fn undos_of_item(
        &self,
        wf_id: &str,
        (step, idx): (&Step, usize),
        inside: &Scope,
        options: &CallOptions,
        sink: &SubUndos,
    ) -> Result<(), BlokError> {
        if !self.is_workflow(&step.node, options) {
            return Ok(());
        }
        let only_undoes = only_undoing(options);
        let ran = self.invoke_step_once(wf_id, step, Some(idx), inside, &only_undoes, sink);
        unless_it_stops(ran.await.map(|_| ()))
    }
}

/// Whether the items of the step run side by side.
fn beside(step: &Step) -> bool {
    step.concurrency.is_some_and(|at_once| at_once > 1)
}

/// The options of a call that starts nothing and only finds what earlier attempts did.
fn only_undoing(options: &CallOptions) -> CallOptions {
    let mut options = options.clone();
    options.unwinding.get_or_insert_with(String::new);
    options
}

fn unless_it_stops(ran: Result<(), BlokError>) -> Result<(), BlokError> {
    match ran {
        Err(err) if err.stops_run() => Err(err),
        _ => Ok(()),
    }
}
