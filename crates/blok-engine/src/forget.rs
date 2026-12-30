//! What an ended run keeps (BLOK-310, ADR 0030 addendum): its input, output, steps, undos and
//! signals without the values the redactor hides.
//!
//! Someone may still read a real value after the end: a parent run waiting for its child's output,
//! a request whose key answers again with the run's output, or a delivery that starts a failed run
//! again from its finished steps. Those stay until that reader is done.

use blok_domain::BlokError;
use serde_json::Value;

use crate::context::CallOptions;
use crate::ports::{Fence, RunJournal, RunRecord, RunStatus, RunValues};
use crate::redact::{REDACTED, Redactor};

/// What the end of a run may take away.
#[derive(Clone, Copy)]
pub(crate) struct Forgets {
    pub(crate) steps: bool,
    pub(crate) output: bool,
}

/// What `run`, which `options` executed, may forget; `None` while it is open.
pub(crate) async fn allowed(
    journal: &dyn RunJournal,
    run: &RunRecord,
    options: &CallOptions,
) -> Result<Option<Forgets>, BlokError> {
    if !run.status.has_ended() {
        return Ok(None);
    }
    // Nothing starts a cancelled run again.
    let failed = !matches!(run.status, RunStatus::Completed | RunStatus::Cancelled);
    // A dead letter or a tool call sent again starts a failed run again, from the steps it did.
    let started_again = options.caller_retries.is_some() || options.answers_again;
    let awaited = match &options.parent_run {
        Some(parent) => journal
            .get_run(parent)
            .await?
            .is_some_and(|parent| !parent.status.has_ended()),
        None => false,
    };
    Ok(Some(Forgets {
        steps: !(failed && started_again),
        output: !options.answers_again && !awaited,
    }))
}

/// Replaces the ended run's stored values that hide something. Returns whether one it may not
/// take away yet hides something too.
pub(crate) async fn forget(
    journal: &dyn RunJournal,
    redactor: &Redactor,
    run_id: &str,
    may: Forgets,
) -> Result<bool, BlokError> {
    let stored = journal.stored_values(run_id).await?;
    let hidden = hidden(redactor, stored);
    let keeps_output = !may.output && hidden.output.is_some();
    let keeps_steps = !may.steps && hidden != RunValues::output(hidden.output.clone());
    let mut taken = if may.steps {
        hidden
    } else {
        RunValues::output(hidden.output)
    };
    if !may.output {
        taken.output = None;
    }
    if taken != RunValues::default() {
        journal.redact_finished(run_id, &taken).await?;
    }
    Ok(keeps_output || keeps_steps)
}

/// The values of `stored` that hide something, redacted.
fn hidden(redactor: &Redactor, stored: RunValues) -> RunValues {
    let one = |value: Value| redactor.finds(&value).then(|| redactor.value(&value));
    let all = |values: Vec<(String, Value)>| {
        values
            .into_iter()
            .filter_map(|(key, value)| Some((key, one(value)?)))
            .collect()
    };
    RunValues {
        output: stored.output.and_then(one),
        steps: stored
            .steps
            .into_iter()
            .filter_map(|(key, value)| {
                // The digests of what was read, and their key: the run compares nothing any more.
                let erased = crate::reads::ends_with_run(&key) && value != REDACTED;
                let hidden = erased.then(|| Value::String(REDACTED.to_owned()));
                Some((key, hidden.or_else(|| one(value))?))
            })
            .collect(),
        undos: all(stored.undos),
        signals: all(stored.signals),
        children: all(stored.children),
    }
}

/// What a run that ended no longer has, for a replay of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gone {
    Nothing,
    /// The values the redactor hides.
    Secrets,
    /// Only the digests of what it read with `neverStore` (`reads.rs`).
    Reads,
}

/// What a replay of the run would read a placeholder for.
pub(crate) async fn gone(journal: &dyn RunJournal, run_id: &str) -> Result<Gone, BlokError> {
    let stored = journal.stored_values(run_id).await?;
    let output = stored.output.map(|out| (String::new(), out));
    let lists = [stored.steps, stored.undos, stored.signals, stored.children];
    let mut found = Gone::Nothing;
    for (key, value) in lists.iter().flatten().chain(&output) {
        if !holds_placeholder(value) {
            continue;
        }
        if !crate::reads::ends_with_run(key) {
            return Ok(Gone::Secrets);
        }
        found = Gone::Reads;
    }
    Ok(found)
}

/// Whether [`REDACTED`] stands anywhere in `value`.
pub(crate) fn holds_placeholder(value: &Value) -> bool {
    match value {
        Value::String(text) => text == REDACTED,
        Value::Array(items) => items.iter().any(holds_placeholder),
        Value::Object(map) => map.values().any(holds_placeholder),
        _ => false,
    }
}

/// What starting a run again under the same id (a job delivered twice, a tool called again) reads.
pub(crate) enum Replay {
    /// Its first start, or every step it finished with its real output.
    Whole,
    /// It completed with this output, and steps of it lost what they hid.
    Answered(Value),
    /// It did not complete, and steps of it lost this.
    Lost(Gone),
}

pub(crate) async fn replay_of(
    journal: &dyn RunJournal,
    fence: &Fence,
) -> Result<Replay, BlokError> {
    if fence.generation <= 1 {
        return Ok(Replay::Whole);
    }
    let gone = gone(journal, &fence.run_id).await?;
    if gone == Gone::Nothing {
        return Ok(Replay::Whole);
    }
    let run = journal.get_run(&fence.run_id).await?;
    let output = run.and_then(|run| run.output);
    Ok(output.map_or(Replay::Lost(gone), Replay::Answered))
}
