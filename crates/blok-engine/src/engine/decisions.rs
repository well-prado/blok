//! The way a run went, kept so that it goes the same way when it goes on (ADR 0083).
//!
//! What a step with `neverStore` read may be gone by then (`reads.rs`). So a run that holds such a
//! step stores each decision: a condition's answer, and how many items a list had. One taken before
//! is followed. One not taken yet is taken by what was read the first time, or fails.

use blok_domain::never_store::{is_never_stored, never_stored, reads_name};
use blok_domain::{BlokError, ErrorCategory, Lookup, Scope, Step, eval_condition, render_string};
use serde_json::{Value, json};

use super::{Engine, undo_key};
use crate::context::CallOptions;
use crate::layers::CODE_OUTPUT_NOT_KEPT;
use crate::tx::TxBlock;

/// Appended to a step's key, or a block's, for what was decided there: no step name holds a `~`.
pub(super) const IF: &str = "~if";
const EACH: &str = "~each";
pub(super) const UNTIL: &str = "~until";

/// Whether the run stores its decisions: it is journaled, may go on later, and holds a step whose
/// output is not stored.
fn keeps(options: &CallOptions) -> bool {
    !options.only_try
        && options.fence.is_some()
        && options.plan.as_ref().is_some_and(|plan| plan.holds_back())
}

/// Whether `root` reads what a crash took: an output, or the request of a called workflow.
pub(super) fn is_lost(scope: &Scope, root: &str) -> bool {
    scope.get_root(root).is_some_and(|value| {
        is_never_stored(value)
            || root == "request" && value.get("body").is_some_and(is_never_stored)
    })
}

/// The key of a block or a `fail`, which have no name: its place in the lists of the workflow.
/// `onError` entries have places of their own.
pub(super) fn place_key(options: &CallOptions, kind: &str, idx: usize) -> String {
    let inside = options.inside.as_deref().unwrap_or_default();
    undo_key(options, &format!("{inside}{kind}{idx}"))
}

impl Engine {
    /// Whether the condition holds, as the run decided it the first time it came here.
    pub(super) async fn holds(
        &self,
        text: &str,
        scope: &Scope,
        wf_id: &str,
        options: &CallOptions,
        key: impl FnOnce() -> String + Send,
    ) -> Result<bool, BlokError> {
        if !keeps(options) {
            return eval_condition(text, scope, wf_id);
        }
        let key = key();
        if let Some(Value::Bool(decided)) = self.decided(&key, options).await? {
            return Ok(decided);
        }
        if reads_name(&json!(text), &|root| is_lost(scope, root)) {
            return Err(undecided(text, options));
        }
        let holds = eval_condition(text, scope, wf_id)?;
        self.keep_decision(key, json!(holds), options).await?;
        Ok(holds)
    }

    /// The items of an `each`. When the list is gone, as many lost ones as it had: a step that ended
    /// for one is known by its row, and one that did not fails for want of it.
    pub(super) async fn items(
        &self,
        step: &Step,
        text: &str,
        scope: &Scope,
        wf_id: &str,
        options: &CallOptions,
    ) -> Result<Vec<Value>, BlokError> {
        if !keeps(options) {
            return list(text, scope, wf_id);
        }
        let key = format!("{}{EACH}", undo_key(options, &step.name));
        let known = self.decided(&key, options).await?;
        if reads_name(&json!(text), &|root| is_lost(scope, root)) {
            let known = known.as_ref().and_then(Value::as_u64);
            let known = known.and_then(|count| usize::try_from(count).ok());
            let count = known.ok_or_else(|| undecided(text, options))?;
            return Ok(vec![never_stored(&Value::Null); count]);
        }
        let items = list(text, scope, wf_id)?;
        if known.is_none() {
            self.keep_decision(key, json!(items.len()), options).await?;
        }
        Ok(items)
    }

    async fn decided(&self, key: &str, options: &CallOptions) -> Result<Option<Value>, BlokError> {
        match (&self.journal, &options.fence) {
            (Some(journal), Some(fence)) => journal.done_step(fence, key).await,
            _ => Ok(None),
        }
    }

    /// Kept before anything the run does by it: with its next durable write, or with the commit of
    /// the block it is in, which starts over when it does not commit.
    async fn keep_decision(
        &self,
        key: String,
        decided: Value,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        if let Some(block) = options.transaction.as_ref().and_then(TxBlock::running) {
            block.hold_step(key, decided);
            return Ok(());
        }
        match (&self.journal, &options.fence) {
            (Some(journal), Some(fence)) => journal.defer_step(fence, &key, &decided).await,
            _ => Ok(()),
        }
    }
}

fn list(text: &str, scope: &Scope, wf_id: &str) -> Result<Vec<Value>, BlokError> {
    match render_string(text, scope, wf_id)? {
        Lookup::Present(Value::Array(list)) => Ok(list),
        _ => Err(BlokError::workflow_each(
            format!("\"{text}\" is not a list."),
            wf_id,
        )),
    }
}

/// The run stopped before it decided, and what it would decide by is gone.
fn undecided(text: &str, options: &CallOptions) -> BlokError {
    // A run that only undoes goes on failing with what it failed with.
    if let Some(stopped) = &options.unwinding {
        return super::unwound_error(stopped);
    }
    BlokError::new(
        CODE_OUTPUT_NOT_KEPT,
        format!(
            "The run was resumed, and \"{text}\" reads what a step with \"neverStore\" returned the first time, which was not stored."
        ),
        "engine",
        ErrorCategory::Conflict,
    )
    .with_retryable(false)
}
