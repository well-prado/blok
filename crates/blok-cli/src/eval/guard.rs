//! A round runs a workflow many times on made-up cases, so what acts outside stays out: a node that
//! sends, charges or writes elsewhere has a stub, or the file allows it by name.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, NodeContract, Workflow, reports_ai_usage};
use blok_engine::{Next, StepCall, StepFailure, StepLayer, StepOutcome};
use serde_json::Value;

use super::SCOPE;
use super::file::EvalFile;

pub(crate) const CODE_ACTS_OUTSIDE: &str = "eval_acts_outside";

/// Effects that stay in the round's own throwaway database and process.
const INSIDE: [&str; 5] = ["db", "db.touch", "kv", "run", "answer"];

/// Whether a call of this node changes something the round does not own. A model that is asked is
/// what a round is for.
fn acts_outside(contract: &NodeContract, connect: &BTreeMap<String, String>) -> bool {
    // With a connection, these write that connection's database.
    if ["db/write@1", "db/touch@1"].contains(&contract.id.as_str()) {
        return connect.contains_key("db");
    }
    let outside = |effect: &String| {
        let reads = effect.strip_suffix(".read").is_some();
        !reads && !INSIDE.contains(&effect.as_str())
    };
    contract.effects.iter().any(outside) && !reports_ai_usage(contract)
}

fn refusal(nodes: &str) -> BlokError {
    BlokError::new(
        CODE_ACTS_OUTSIDE,
        format!(
            "{nodes} would act outside once per case. Give the evaluation file a made-up answer for it (\"stubs\": {{ \"<node>\": {{..}} }}), or name it in \"allow\" to let it act."
        ),
        SCOPE,
        ErrorCategory::Validation,
    )
}

/// Refuses, before anything is spent, a workflow that reaches a node which acts outside, through the
/// workflows it calls too.
pub(crate) fn check(
    file: &EvalFile,
    start: &[&str],
    workflows: &[(String, Workflow)],
    contracts: &BTreeMap<String, NodeContract>,
) -> Result<(), BlokError> {
    let (mut found, mut seen) = (BTreeSet::new(), BTreeSet::new());
    let mut left: Vec<String> = start.iter().map(|id| (*id).to_owned()).collect();
    while let Some(id) = left.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some((_, workflow)) = workflows.iter().find(|(own, _)| *own == id) else {
            continue;
        };
        blok_engine::queries::visit(&workflow.steps, &mut |step| {
            left.push(step.node.clone());
            let contract = contracts.get(&step.node);
            if contract.is_some_and(|c| acts_outside(c, &step.connect)) && !file.lets(&step.node) {
                found.insert(step.node.clone());
            }
        });
    }
    if found.is_empty() {
        return Ok(());
    }
    Err(refusal(&found.into_iter().collect::<Vec<_>>().join(", ")))
}

impl EvalFile {
    fn lets(&self, node: &str) -> bool {
        self.stubs.contains_key(node) || self.allow.iter().any(|own| own == node)
    }
}

/// Answers for the stubbed nodes, and stops what `check` could not see, such as a tool an agent
/// picks while it runs.
#[derive(Debug)]
pub(crate) struct Guard {
    stubs: BTreeMap<String, Value>,
    allow: Vec<String>,
}

impl Guard {
    pub(crate) fn of(file: &EvalFile) -> Arc<Self> {
        Arc::new(Self {
            stubs: file.stubs.clone(),
            allow: file.allow.clone(),
        })
    }
}

#[async_trait]
impl StepLayer for Guard {
    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let id = &req.contract.id;
        if let Some(output) = self.stubs.get(id) {
            return Ok(StepOutcome {
                output: output.clone(),
                attempts: 1,
            });
        }
        if acts_outside(&req.contract, &req.options.connect) && !self.allow.contains(id) {
            return Err(StepFailure {
                error: refusal(id),
                attempts: 1,
            });
        }
        next.run(req).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn contract(id: &str, effects: &[&str], model: bool) -> NodeContract {
        let object =
            |name: &str, inner: Value| json!({ "type": "object", "properties": { name: inner } });
        let (mut input, mut output) = (json!({}), json!({}));
        if model {
            input = object("model", json!({ "type": "string" }));
            output = object("usage", object("input", json!({ "type": "integer" })));
        }
        serde_json::from_value(json!({ "id": id, "description": "d", "input": input,
            "output": output, "effects": effects }))
        .unwrap()
    }

    #[test]
    fn a_model_and_the_rounds_own_database_are_inside() {
        let none = BTreeMap::new();
        for (effects, model, outside) in [
            (&["network.read"][..], false, false),
            (&["db"], false, false),
            (&[], false, false),
            (&["network"], true, false),
            (&["network"], false, true),
            (&["db", "email"], false, true),
        ] {
            assert_eq!(
                acts_outside(&contract("a/b@1", effects, model), &none),
                outside,
                "{effects:?}"
            );
        }
        let elsewhere = BTreeMap::from([("db".to_owned(), "warehouse".to_owned())]);
        let write = contract("db/write@1", &["db"], false);
        assert!(acts_outside(&write, &elsewhere) && !acts_outside(&write, &none));
    }

    #[test]
    fn what_a_called_workflow_sends_is_found_too() {
        let flow = |node: &str| -> Workflow {
            serde_json::from_value(
                json!({ "name": "w", "steps": [{ "name": "s", "node": node, "inputs": {} }] }),
            )
            .unwrap()
        };
        let workflows = vec![
            ("workflows/a@1".to_owned(), flow("workflows/b@1")),
            ("workflows/b@1".to_owned(), flow("mail/send@1")),
        ];
        let send = contract("mail/send@1", &["email"], false);
        let contracts = BTreeMap::from([("mail/send@1".to_owned(), send)]);
        let run = |file: Value| {
            let file: EvalFile = serde_json::from_value(file).unwrap();
            check(&file, &["workflows/a@1"], &workflows, &contracts)
        };
        let err = run(json!({ "metrics": {} })).unwrap_err();
        assert!(err.message.contains("mail/send@1"), "{}", err.message);
        assert!(run(json!({ "metrics": {}, "allow": ["mail/send@1"] })).is_ok());
        assert!(run(json!({ "metrics": {}, "stubs": { "mail/send@1": {} } })).is_ok());
    }
}
