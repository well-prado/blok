//! `run/signal@1` (ADR 0022): the system node that signals another run. Its dedupe key is the
//! calling run and step, so a replay of that step never signals twice.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use serde_json::{Value, json};

use crate::context::NodeContext;
use crate::ports::{CODE_RUN_NOT_FOUND, Clock, NodeHandler, RunJournal, SignalTarget};
use crate::run_trace::next_worker_id;

pub const SIGNAL_NODE: &str = "run/signal@1";

/// Input `{run | key, name, payload?}`; output `{run}`, the id of the run signalled.
pub fn signal_contract() -> NodeContract {
    let text = || JsonSchema::kind("string");
    let input = JsonSchema::object(
        BTreeMap::from([
            ("run".to_owned(), text()),
            ("key".to_owned(), text()),
            ("name".to_owned(), text()),
            ("payload".to_owned(), JsonSchema::any()),
        ]),
        vec!["name".to_owned()],
    )
    .closed();
    let output = JsonSchema::object(
        BTreeMap::from([("run".to_owned(), text())]),
        vec!["run".to_owned()],
    )
    .closed();
    let mut contract = NodeContract::new(SIGNAL_NODE, input, output);
    contract.errors = vec![CODE_RUN_NOT_FOUND.to_owned()];
    contract.effects = vec!["run".to_owned()];
    contract
}

/// The contracts of the nodes an engine with a journal registers by itself, for `blokctl check`.
pub fn system_contracts() -> Vec<NodeContract> {
    vec![signal_contract(), crate::enqueue::enqueue_contract()]
}

/// A dedupe key no other signal has: for a signal sent outside a run's step.
pub(crate) fn fresh_dedupe_key() -> String {
    format!("signal-{}", next_worker_id())
}

pub(crate) struct SignalNode {
    contract: NodeContract,
    journal: Arc<dyn RunJournal>,
    clock: Arc<dyn Clock>,
}

impl SignalNode {
    pub(crate) fn new(journal: Arc<dyn RunJournal>, clock: Arc<dyn Clock>) -> Self {
        Self {
            contract: signal_contract(),
            journal,
            clock,
        }
    }
}

#[async_trait]
impl NodeHandler for SignalNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let text = |field: &str| {
            input
                .get(field)
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        };
        let target = match (text("run"), text("key")) {
            (Some(run), None) => SignalTarget::Run(run),
            (None, Some(key)) => SignalTarget::Key(key),
            _ => {
                let msg = "Give exactly one of \"run\" and \"key\".";
                return Err(BlokError::invalid_input(msg, SIGNAL_NODE));
            }
        };
        let name = text("name").unwrap_or_default();
        let payload = input.get("payload").cloned().unwrap_or(Value::Null);
        // A replay of this step sends the same key, which the target ignores.
        let dedupe = match (&ctx.run_id, &ctx.step_key) {
            (Some(run), Some(step)) => format!("{run}:{step}"),
            _ => fresh_dedupe_key(),
        };
        let run = self
            .journal
            .signal(&target, &name, &payload, &dedupe, self.clock.now_ms())
            .await?;
        Ok(json!({ "run": run }))
    }
}
