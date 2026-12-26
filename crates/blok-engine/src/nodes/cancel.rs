//! `run/cancel@1` (BLOK-416): stops another run from a workflow, by id or key, and the runs it
//! started. A replay of the step stops nothing new: the request is known by the calling run and
//! step, so by key it never reaches the next run to hold it.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::{
    CODE_RUN_NOT_FOUND, Clock, NodeHandler, RunCancel, RunJournal, RunStatus, SignalTarget,
};
use crate::stdlib::contract as parse;

pub const ID: &str = "run/cancel@1";

/// Input `{run | key, reason, undo?}`; output `{run, status}`.
pub fn contract() -> NodeContract {
    let mut contract = parse(
        ID,
        json!({
            "description": "Stops an unfinished run and the runs it started, undoing their steps.",
            "input": { "type": "object", "additionalProperties": false, "required": ["reason"],
                "properties": {
                    "run": { "type": "string", "description": "The run's id." },
                    "key": { "type": "string",
                        "description": "The unfinished run that holds this key." },
                    "reason": { "type": "string", "minLength": 1,
                        "description": "Kept on the run." },
                    "undo": { "type": "boolean", "default": true,
                        "description": "Run the undo of the steps that finished." }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["run", "status"],
                "properties": {
                    "run": { "type": "string" },
                    "status": { "type": "string", "enum": ["cancelling", "cancelled"] }
                } },
            "errors": ["invalid_input", CODE_RUN_NOT_FOUND, "run_already_finished"],
            "errorMeanings": {
                "run_not_found": "No such run, or no unfinished run holds the key.",
                "run_already_finished": "The run ended by itself before."
            }
        }),
    );
    contract.effects = vec!["run".to_owned()];
    contract
}

/// Registered when the engine has a run journal.
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    let journal = Arc::clone(deps.journal.as_ref()?);
    Some(Arc::new(CancelNode {
        contract: contract(),
        journal,
        clock: Arc::clone(&deps.clock),
    }))
}

struct CancelNode {
    contract: NodeContract,
    journal: Arc<dyn RunJournal>,
    clock: Arc<dyn Clock>,
}

#[async_trait]
impl NodeHandler for CancelNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let text = |field: &str| input.get(field).and_then(Value::as_str).map(str::to_owned);
        let target = match (text("run"), text("key")) {
            (Some(run), None) => SignalTarget::Run(run),
            (None, Some(key)) => SignalTarget::Key(key),
            _ => {
                let msg = "Give exactly one of \"run\" and \"key\".";
                return Err(BlokError::invalid_input(msg, ID));
            }
        };
        let step = ctx.run_id.as_ref().zip(ctx.step_key.as_ref());
        let cancel = RunCancel {
            reason: text("reason").unwrap_or_default(),
            by: step.map(|(run, step)| format!("{run}:{step}")),
            at_ms: self.clock.now_ms(),
            undo: input.get("undo").and_then(Value::as_bool).unwrap_or(true),
        };
        let reached = self
            .journal
            .cancel_run(&target, &cancel, step.is_some())
            .await?;
        let (run, status) = crate::engine::first_run(&target, &reached)?;
        crate::wake::wakeups().wake_runs();
        let status = if status == RunStatus::Cancelled {
            "cancelled"
        } else {
            "cancelling"
        };
        Ok(json!({ "run": run, "status": status }))
    }
}
