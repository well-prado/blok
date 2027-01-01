//! `run/start@1` (CLOUD-33): starts a workflow as a run of its own, a child of the calling run.
//! The child's id is the calling run and step, so a replay of that step starts no second child;
//! a busy `key` queues the child behind the run that holds it (`onBusy`). With `wait` the step
//! suspends the parent until the child ends: the child's end signals it (`run.ended:<child>`),
//! and a safety wake-up reads the child again should that signal be lost.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::error::CODE_OUTPUT_NOT_KEPT;
use blok_domain::never_store::is_never_stored;
use blok_domain::{BlokError, ErrorCategory, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use super::workflow_describe::Cards;
use crate::context::NodeContext;
use crate::ports::{
    CODE_RUN_KEY_BUSY, Clock, NodeHandler, RunJournal, RunLease, RunRecord, RunStatus,
};
use crate::run_search::RunFacts;
use crate::stdlib::contract as parse;

pub const ID: &str = "run/start@1";
/// A child run that failed or was undone, which the waiting parent step fails with.
pub const CODE_CHILD_FAILED: &str = "child_failed";
/// How long a waiting parent sleeps before it reads its child again without a signal.
const SAFETY_WAKE_MS: u64 = 60_000;

/// Input `{workflow, input?, key?, wait?, onBusy?}`; output `{runId, status, output?}`.
pub fn contract() -> NodeContract {
    let mut contract = parse(
        ID,
        json!({
            "description": "Starts a workflow as a child run; with wait, the step ends when it does.",
            "input": { "type": "object", "additionalProperties": false, "required": ["workflow"],
                "properties": {
                    "workflow": { "type": "string", "description": "The child's workflow id." },
                    "input": { "description": "The child's request.body." },
                    "key": { "type": "string",
                        "description": "At most one open run holds it (ADR 0022)." },
                    "wait": { "type": "boolean", "default": true },
                    "onBusy": { "type": "string", "enum": ["queue", "skip", "fail"],
                        "default": "queue" }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["runId", "status"],
                "properties": {
                    "runId": { "type": "string" },
                    "status": { "type": "string",
                        "enum": ["running", "waiting", "queued", "completed", "skipped"] },
                    "output": {}
                } },
            "errors": ["invalid_input", CODE_RUN_KEY_BUSY, CODE_CHILD_FAILED],
            "errorInputs": { "run_key_busy": ["onBusy=fail"], "child_failed": ["wait=true"] },
            "errorMeanings": {
                "run_key_busy": "onBusy fail: an open run holds the key.",
                "child_failed": "The child run failed or was undone."
            }
        }),
    );
    contract.effects = vec!["run".to_owned()];
    contract
}

/// Registered when the engine has a run journal.
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    let journal = Arc::clone(deps.journal.as_ref()?);
    Some(Arc::new(StartNode {
        contract: contract(),
        journal,
        clock: Arc::clone(&deps.clock),
        cards: Arc::clone(&deps.cards),
    }))
}

struct StartNode {
    contract: NodeContract,
    journal: Arc<dyn RunJournal>,
    clock: Arc<dyn Clock>,
    cards: Arc<Cards>,
}

/// What the step asked for.
struct Ask {
    workflow: String,
    input: Value,
    key: Option<String>,
    wait: bool,
    on_busy: String,
}

impl Ask {
    fn read(input: &Value) -> Self {
        let text = |field: &str| input.get(field).and_then(Value::as_str).map(str::to_owned);
        Self {
            workflow: text("workflow").unwrap_or_default(),
            input: input.get("input").cloned().unwrap_or_else(|| json!({})),
            key: text("key"),
            wait: input.get("wait").and_then(Value::as_bool).unwrap_or(true),
            on_busy: text("onBusy").unwrap_or_else(|| "queue".to_owned()),
        }
    }
}

#[async_trait]
impl NodeHandler for StartNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let (Some(parent), Some(step)) = (&ctx.run_id, &ctx.step_key) else {
            let msg = "run/start@1 runs inside a durable run: give the engine a run journal.";
            return Err(BlokError::invalid_input(msg, ID));
        };
        let ask = Ask::read(&input);
        if self.cards.never_stores(&ask.workflow) {
            let message = format!(
                "{} has \"neverStore\", and a child run starts from its stored request. Run it as a step, or put \"neverStore\" on its steps.",
                ask.workflow
            );
            // An error the contract always had: a new one would stop every app whose route maps the
            // errors of this node, whether or not it uses `neverStore` (ADR 0083).
            return Err(BlokError::invalid_input(message, ID));
        }
        let child_id = format!("{parent}:{step}");
        let child = match self.journal.get_run(&child_id).await? {
            Some(child) => child,
            None => match self.start(parent, &child_id, &ask).await? {
                Some(child) => child,
                None => return Ok(json!({ "runId": child_id, "status": "skipped" })),
            },
        };
        if !ask.wait {
            return Ok(json!({ "runId": child_id, "status": child.status.as_str() }));
        }
        self.outcome(parent, step, child)
    }
}

impl StartNode {
    /// Creates the child (`None`: skipped on a busy key), queued behind the key's holder unless
    /// `onBusy` says otherwise.
    async fn start(
        &self,
        parent: &str,
        child_id: &str,
        ask: &Ask,
    ) -> Result<Option<RunRecord>, BlokError> {
        let now = self.clock.now_ms();
        let auth = self.journal.get_run(parent).await?.and_then(|run| run.auth);
        let input = json!({ "body": ask.input });
        // Its tags are read from its input when it first runs.
        let facts = RunFacts {
            started_by: Some("run".to_owned()),
            subject: auth.as_ref().map(|by| by.subject.clone()),
            ..RunFacts::default()
        };
        let mut record = RunRecord {
            run_id: child_id.to_owned(),
            workflow_id: ask.workflow.clone(),
            plan_hash: None,
            status: RunStatus::Running,
            input,
            facts,
            auth,
            output: None,
            error: None,
            wakeup_step_key: None,
            wakeup_at_ms: None,
            run_key: ask.key.clone(),
            parent_run_id: Some(parent.to_owned()),
            abandoned: None,
            retry_of: None,
            cancel: None,
            waited_ms: 0,
            created_at_ms: now,
            updated_at_ms: now,
            lease: RunLease {
                next_at_ms: Some(now),
                ..RunLease::default()
            },
        };
        match self.journal.start_child(&record).await {
            Ok(_) => {}
            Err(err) if err.code == CODE_RUN_KEY_BUSY && ask.on_busy == "queue" => {
                record.status = RunStatus::Queued;
                self.journal.start_child(&record).await?;
            }
            Err(err) if err.code == CODE_RUN_KEY_BUSY && ask.on_busy == "skip" => return Ok(None),
            Err(err) => return Err(err),
        }
        // The claimer of this process may take the child at once (CLOUD-36).
        crate::wake::wakeups().wake_runs();
        Ok(self.journal.get_run(child_id).await?.or(Some(record)))
    }

    /// The child's result once it ended, else the parent's suspension until it does.
    fn outcome(&self, parent: &str, step: &str, child: RunRecord) -> Result<Value, BlokError> {
        match child.status {
            RunStatus::Completed if child.output.as_ref().is_some_and(is_never_stored) => {
                let why = "completed, and its answer reads a step with \"neverStore\", so it was not stored";
                Err(child_lost(&child.run_id, why))
            }
            RunStatus::Failed | RunStatus::Compensated | RunStatus::Stuck
                if child.error.as_deref().is_some_and(lost_a_value) =>
            {
                let why = child.error.unwrap_or_default();
                Err(child_lost(&child.run_id, &format!("ended with {why}")))
            }
            RunStatus::Completed => Ok(json!({
                "runId": child.run_id,
                "status": "completed",
                "output": child.output.unwrap_or(Value::Null),
            })),
            RunStatus::Failed
            | RunStatus::Compensated
            | RunStatus::Stuck
            | RunStatus::Abandoned
            | RunStatus::Cancelled => Err(BlokError::new(
                CODE_CHILD_FAILED,
                format!(
                    "Child run \"{}\" ended {}: {}",
                    child.run_id,
                    child.status.as_str(),
                    child.error.unwrap_or_default()
                ),
                ID,
                ErrorCategory::Conflict,
            )
            .with_retryable(false)
            .with_details(json!({ "runId": child.run_id }))),
            RunStatus::Running | RunStatus::Waiting | RunStatus::Queued | RunStatus::Unwinding => {
                let at = self.clock.now_ms().saturating_add(SAFETY_WAKE_MS);
                let event = ended_event(&child.run_id);
                Err(crate::engine::suspension(
                    parent,
                    &format!("{step}.child"),
                    Some(at),
                    ID,
                    Some(&event),
                ))
            }
        }
    }
}

/// Whether a run's stored error is that it lost a value it needed.
fn lost_a_value(error: &str) -> bool {
    error.starts_with(&format!("[{CODE_OUTPUT_NOT_KEPT}] (engine)"))
}

/// A child that lost a value, as its parent's step fails: no `catch` takes it there either.
fn child_lost(run_id: &str, why: &str) -> BlokError {
    let message = format!("Child run \"{run_id}\" {why}");
    let category = ErrorCategory::Conflict;
    BlokError::new(CODE_OUTPUT_NOT_KEPT, message, "engine", category).with_retryable(false)
}

/// The signal a child run's end sends its parent.
pub(crate) fn ended_event(child_id: &str) -> String {
    format!("run.ended:{child_id}")
}
