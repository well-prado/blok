//! Stored plans (ADR 0022, P0-3): a run replays the workflow it started with, not the one loaded
//! now. A plan is a workflow plus every workflow its steps reach, content-addressed by the
//! SHA-256 of its JSON, so editing a sub-workflow is a new plan too.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use blok_domain::{BlokError, Branch, Entry, ErrorCategory, JsonSchema, Workflow};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LoadedWorkflow {
    pub(crate) id: String,
    pub(crate) workflow: Workflow,
    pub(crate) request_shape: Option<JsonSchema>,
}

/// The workflows one run executes, fixed when it starts.
#[derive(Debug, Serialize, Deserialize)]
pub struct RunPlan {
    root: String,
    workflows: BTreeMap<String, LoadedWorkflow>,
    #[serde(skip)]
    hash: String,
    #[serde(skip)]
    json: String,
}

impl RunPlan {
    /// The SHA-256 (hex) of the plan's JSON; runs store it in `blok_runs.plan_hash`.
    pub fn hash(&self) -> &str {
        &self.hash
    }

    pub fn root(&self) -> &str {
        &self.root
    }

    /// The JSON stored in `blok_workflow_plans.ir_json`.
    pub fn json(&self) -> &str {
        &self.json
    }

    pub(crate) fn workflow(&self, id: &str) -> Option<&LoadedWorkflow> {
        self.workflows.get(id)
    }

    /// Reads a stored plan back; `hash` is the key it was stored under.
    pub(crate) fn from_stored(hash: &str, json: &str) -> Result<Self, BlokError> {
        let mut plan: Self = serde_json::from_str(json).map_err(|err| {
            BlokError::new(
                "run_plan_invalid",
                format!("Stored plan {hash} cannot be read: {err}"),
                "engine",
                ErrorCategory::Internal,
            )
        })?;
        hash.clone_into(&mut plan.hash);
        json.clone_into(&mut plan.json);
        Ok(plan)
    }

    fn seal(root: &str, loaded: &BTreeMap<String, LoadedWorkflow>) -> Self {
        let mut workflows = BTreeMap::new();
        let mut todo = vec![root.to_owned()];
        while let Some(id) = todo.pop() {
            let Some(wf) = loaded.get(&id) else { continue };
            if workflows.contains_key(&id) {
                continue;
            }
            let mut nodes = Vec::new();
            step_nodes(&wf.workflow.steps, &mut nodes);
            todo.extend(nodes.into_iter().map(ToOwned::to_owned));
            workflows.insert(id, wf.clone());
        }
        let mut plan = Self {
            root: root.to_owned(),
            workflows,
            hash: String::new(),
            json: String::new(),
        };
        // Serializing plain data (strings, numbers, maps) cannot fail.
        plan.json = serde_json::to_string(&plan).unwrap_or_default();
        plan.hash = Sha256::digest(plan.json.as_bytes()).iter().fold(
            String::with_capacity(64),
            |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            },
        );
        plan
    }
}

/// One plan per loaded workflow, keyed by its id.
pub(crate) fn seal_plans(
    loaded: &BTreeMap<String, LoadedWorkflow>,
) -> BTreeMap<String, Arc<RunPlan>> {
    loaded
        .keys()
        .map(|id| (id.clone(), Arc::new(RunPlan::seal(id, loaded))))
        .collect()
}

/// Every node id the entries call, nested ones included.
fn step_nodes<'a>(entries: &'a [Entry], out: &mut Vec<&'a str>) {
    for entry in entries {
        match entry {
            Entry::Step(step) => {
                out.push(&step.node);
                step_nodes(step.on_error.as_deref().unwrap_or_default(), out);
                step_nodes(step.undo.as_deref().unwrap_or_default(), out);
            }
            Entry::Conditions { conditions } => {
                for branch in conditions {
                    let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
                    step_nodes(steps, out);
                }
            }
            Entry::Parallel { parallel } => step_nodes(parallel, out),
            Entry::Transaction(tx) => step_nodes(&tx.steps, out),
            Entry::Fail(_) | Entry::Wait(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn loaded(id: &str, steps: &serde_json::Value) -> (String, LoadedWorkflow) {
        let workflow = serde_json::from_value(serde_json::json!({ "name": id, "steps": steps }))
            .expect("workflow");
        (
            id.to_owned(),
            LoadedWorkflow {
                id: id.to_owned(),
                workflow,
                request_shape: None,
            },
        )
    }

    #[test]
    fn a_plan_holds_the_sub_workflows_it_reaches_and_changes_when_they_change() {
        let child = loaded(
            "child@1",
            &serde_json::json!([{ "name": "a", "node": "n/a@1" }]),
        );
        let parent = loaded(
            "parent@1",
            &serde_json::json!([{ "parallel": [{ "name": "c", "node": "child@1" }] }]),
        );
        let other = loaded("other@1", &serde_json::json!([]));
        let mut all: BTreeMap<_, _> = [child, parent, other].into_iter().collect();
        let plans = seal_plans(&all);
        let plan = &plans["parent@1"];
        assert!(plan.workflow("child@1").is_some());
        assert!(plan.workflow("other@1").is_none());
        assert_eq!(plan.hash().len(), 64);

        let again = RunPlan::from_stored(plan.hash(), plan.json()).unwrap();
        assert_eq!(again.workflow("child@1").unwrap().id, "child@1");

        all.insert(
            "child@1".to_owned(),
            loaded(
                "child@1",
                &serde_json::json!([{ "name": "b", "node": "n/b@1" }]),
            )
            .1,
        );
        assert_ne!(seal_plans(&all)["parent@1"].hash(), plan.hash());
        assert_eq!(seal_plans(&all)["other@1"].hash(), plans["other@1"].hash());
    }
}
