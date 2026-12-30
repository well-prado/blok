//! The way a run went, kept so that it goes the same way when it is tried again (ADR 0083).
//!
//! What a step with `neverStore` read is not stored, so a run that goes on reads it again, and by
//! then it may be other: often because the run itself changed it. A condition decided anew would
//! leave out, in silence, what the run was in the middle of, and a list read anew would give an
//! item's place to another. So a run that holds such a step stores each decision: a condition's
//! answer, and of a list how many items it had and a digest of each, never the items.

use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;

use blok_domain::never_store::{is_never_stored, never_stored, reads_name};
use blok_domain::{BlokError, ErrorCategory, Lookup, Scope, Step, eval_condition, render_string};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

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
            return Err(undecided(text));
        }
        let holds = eval_condition(text, scope, wf_id)?;
        self.keep_decision(key, json!(holds), options).await?;
        Ok(holds)
    }

    /// The items of an `each`: the ones the run began with, each in the place it had. One that is
    /// not in the list any more is there as lost: a step that ended for it is known by its row, and
    /// one that did not fails for want of it.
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
        if let Some(Value::Array(known)) = self.decided(&key, options).await? {
            // A list that is not there any more has none of them.
            let now = list(text, scope, wf_id).unwrap_or_default();
            return Ok(as_known(&known, now, options));
        }
        if reads_name(&json!(text), &|root| is_lost(scope, root)) {
            return Err(undecided(text));
        }
        let items = list(text, scope, wf_id)?;
        let digests = items.iter().map(|item| digest(item, options)).collect();
        self.keep_decision(key, Value::Array(digests), options)
            .await?;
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

/// `now` in the order of the digests `known`; two items alike keep the order they have.
fn as_known(known: &[Value], now: Vec<Value>, options: &CallOptions) -> Vec<Value> {
    let mut found: BTreeMap<String, VecDeque<Value>> = BTreeMap::new();
    for item in now {
        if let Value::String(digest) = digest(&item, options) {
            found.entry(digest).or_default().push_back(item);
        }
    }
    let of = |digest: &Value| found.get_mut(digest.as_str()?)?.pop_front();
    let known = known.iter().map(of);
    known
        .map(|item| item.unwrap_or_else(|| never_stored(&Value::Null)))
        .collect()
}

/// 16 hex characters that tell one item from another within its run, and say nothing between runs.
fn digest(item: &Value, options: &CallOptions) -> Value {
    let mut hasher = Sha256::new();
    hasher.update(options.run_id.as_deref().unwrap_or_default());
    hasher.update([0]);
    hasher.update(item.to_string());
    let hex = hasher
        .finalize()
        .iter()
        .take(8)
        .fold(String::with_capacity(16), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        });
    Value::String(hex)
}

/// The run stopped before it decided, and what it would decide by is gone.
fn undecided(text: &str) -> BlokError {
    BlokError::new(
        CODE_OUTPUT_NOT_KEPT,
        format!(
            "The run was resumed, and \"{text}\" reads what a step with \"neverStore\" returned before the crash, which was not stored."
        ),
        "engine",
        ErrorCategory::Conflict,
    )
    .with_retryable(false)
}
