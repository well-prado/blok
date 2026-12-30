//! The way a run went, kept so that it goes the same way when it goes on (ADR 0083).
//!
//! What a step with `neverStore` read may be gone by then (`reads.rs`). So a run that holds such a
//! step stores each decision: a condition's answer, and how many items a list had. One taken before
//! is followed. One not taken yet is taken by what was read the first time, or fails.

use blok_domain::never_store::{is_never_stored, reads_name};
use blok_domain::{BlokError, Lookup, Scope, Step, eval_condition, render_string};
use serde_json::{Value, json};

use super::{Engine, undo_key};
use crate::context::CallOptions;
use crate::layers::output_not_kept;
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

/// What stands for the value `root` reads, when that is gone: an output, or the request of a called
/// workflow.
pub(super) fn gone<'s>(scope: &'s Scope, root: &str) -> Option<&'s Value> {
    let value = scope.get_root(root)?;
    if is_never_stored(value) {
        return Some(value);
    }
    let body = value.get("body").filter(|_| root == "request")?;
    is_never_stored(body).then_some(body)
}

/// The first value `reads` finds gone, by asking about each root it reads.
pub(super) fn first_gone(
    scope: &Scope,
    reads: impl FnOnce(&dyn Fn(&str) -> bool) -> bool,
) -> Option<Value> {
    let found = std::cell::OnceCell::new();
    let is_gone = |root: &str| {
        let gone = gone(scope, root);
        if let Some(gone) = gone {
            found.get_or_init(|| gone.clone());
        }
        gone.is_some()
    };
    reads(&is_gone);
    found.into_inner()
}

fn text_gone(text: &str, scope: &Scope) -> Option<Value> {
    first_gone(scope, |is| reads_name(&json!(text), is))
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
        if let Some(gone) = text_gone(text, scope) {
            return Err(self.undecided(text, &gone, options));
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
        if let Some(gone) = text_gone(text, scope) {
            let known = known.as_ref().and_then(Value::as_u64);
            let known = known.and_then(|count| usize::try_from(count).ok());
            let count = known.ok_or_else(|| self.undecided(text, &gone, options))?;
            return Ok(vec![gone; count]);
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

impl Engine {
    /// The error of a `fail`. With its text gone it is not that error: whoever takes it as data would read
    /// a text nobody wrote.
    pub(super) fn refused(
        &self,
        fail: &blok_domain::FailEntry,
        scope: &Scope,
        wf_id: &str,
        options: &CallOptions,
    ) -> Result<BlokError, BlokError> {
        let gone = fail.message.as_ref().and_then(|text| {
            let gone = text_gone(text, scope)?;
            keeps(options).then(|| self.undecided(text, &gone, options))
        });
        gone.map_or_else(|| super::refusal(fail, scope, wf_id), Ok)
    }

    /// The run did not decide before, and what it would decide by is gone. One that was stopped, or
    /// only undoes, ends for that reason and not for this.
    fn undecided(&self, text: &str, gone: &Value, options: &CallOptions) -> BlokError {
        if let Err(stopped) = super::stopped(options, self.clock.now_ms()) {
            return stopped;
        }
        match &options.unwinding {
            Some(error) => super::unwound_error(error),
            None => output_not_kept(&format!("\"{text}\""), gone),
        }
    }
}
