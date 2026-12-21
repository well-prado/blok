//! Stored plans (ADR 0022, P0-3): a run replays the workflow it started with, not the one loaded
//! now. A plan is a workflow plus every workflow its steps reach, content-addressed by the
//! SHA-256 of its JSON, so editing a sub-workflow is a new plan too.

use std::collections::{BTreeMap, BTreeSet};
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
    /// Whether a run of this plan needs the journal (`needs_journal`); a stored plan does.
    #[serde(skip, default = "stored_plan_is_durable")]
    durable: bool,
}

const fn stored_plan_is_durable() -> bool {
    true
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

    /// Whether a run of this plan can do something that must not be lost or repeated: then it is
    /// journaled, so a crash resumes it; otherwise it runs again from the top, as a retry would.
    pub fn durable(&self) -> bool {
        self.durable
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

    pub(crate) fn seal(
        root: &str,
        loaded: &BTreeMap<String, LoadedWorkflow>,
        effects: &Effects<'_>,
    ) -> Self {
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
        let durable = workflows
            .values()
            .any(|wf| needs_journal(&wf.workflow.steps, &workflows, effects));
        let mut plan = Self {
            root: root.to_owned(),
            workflows,
            hash: String::new(),
            json: String::new(),
            durable,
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

/// Whether a node changes state (an effect other than `db.read`); `None` for an id that is not a node.
pub(crate) type Effects<'e> = dyn Fn(&str) -> Option<bool> + 'e;

/// One plan per loaded workflow, keyed by its id.
pub(crate) fn seal_plans(
    loaded: &BTreeMap<String, LoadedWorkflow>,
    effects: &Effects<'_>,
) -> BTreeMap<String, Arc<RunPlan>> {
    loaded
        .keys()
        .map(|id| (id.clone(), Arc::new(RunPlan::seal(id, loaded, effects))))
        .collect()
}

/// The ids of `workflows` the `roots` reach: themselves and every workflow their steps call,
/// directly or through others (what their plans hold).
pub(crate) fn reached(
    roots: &BTreeSet<String>,
    workflows: &[(String, Workflow)],
) -> BTreeSet<String> {
    let by_id: BTreeMap<&str, &Workflow> =
        workflows.iter().map(|(id, wf)| (id.as_str(), wf)).collect();
    let mut found = BTreeSet::new();
    let mut todo: Vec<&str> = roots.iter().map(String::as_str).collect();
    while let Some(id) = todo.pop() {
        let Some(wf) = by_id.get(id) else { continue };
        if found.insert(id.to_owned()) {
            step_nodes(&wf.steps, &mut todo);
        }
    }
    found
}

/// Whether the entries can do something that must not be lost or repeated: a wait, an undo, or
/// a step whose node changes state or is unknown. A sub-workflow's own entries are checked
/// as a workflow of the plan.
fn needs_journal(
    entries: &[Entry],
    workflows: &BTreeMap<String, LoadedWorkflow>,
    effects: &Effects<'_>,
) -> bool {
    entries.iter().any(|entry| match entry {
        Entry::Step(step) => {
            step.undo.as_ref().is_some_and(|undo| !undo.is_empty())
                || (!workflows.contains_key(&step.node) && effects(&step.node).unwrap_or(true))
                || needs_journal(
                    step.on_error.as_deref().unwrap_or_default(),
                    workflows,
                    effects,
                )
        }
        Entry::Conditions { conditions } => conditions.iter().any(|branch| {
            let (Branch::If { steps, .. } | Branch::Else { steps }) = branch;
            needs_journal(steps, workflows, effects)
        }),
        Entry::Parallel { parallel } => needs_journal(parallel, workflows, effects),
        Entry::Transaction(tx) => needs_journal(&tx.steps, workflows, effects),
        Entry::Wait(_) => true,
        Entry::Fail(_) => false,
    })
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
        let effects = |id: &str| Some(id == "n/b@1");
        let plans = seal_plans(&all, &effects);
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
        assert!(!plan.durable(), "n/a@1 has no effects");
        assert!(
            again.durable(),
            "a stored plan is resumed, so it is durable"
        );
        assert_ne!(seal_plans(&all, &effects)["parent@1"].hash(), plan.hash());
        assert!(
            seal_plans(&all, &effects)["parent@1"].durable(),
            "n/b@1, two workflows down, has effects"
        );
        assert_eq!(
            seal_plans(&all, &effects)["other@1"].hash(),
            plans["other@1"].hash()
        );
    }

    #[test]
    fn a_wait_an_undo_or_an_unknown_node_needs_the_journal() {
        let none = |_: &str| Some(false);
        for steps in [
            serde_json::json!([{ "wait": { "event": "paid" } }]),
            serde_json::json!([{ "name": "a", "node": "n/a@1", "undo": [{ "name": "u", "node": "n/u@1" }] }]),
            serde_json::json!([{ "conditions": [{ "else": [{ "name": "a", "node": "n/a@1" }] }] }]),
        ] {
            let all: BTreeMap<_, _> = [loaded("w@1", &steps)].into_iter().collect();
            let unknown = |id: &str| (id != "n/a@1").then_some(false);
            let durable = seal_plans(&all, &none)["w@1"].durable()
                || seal_plans(&all, &unknown)["w@1"].durable();
            assert!(durable, "{steps}");
        }
    }
}
