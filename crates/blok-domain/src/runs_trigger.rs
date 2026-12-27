//! `trigger.runs` (ADR 0075): a workflow that starts when a run of another one fails, gets stuck
//! or misses a deadline.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// What happened to a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// It failed for good: no try is left.
    Failed,
    /// One of its undos failed, so it waits for a person.
    Stuck,
    /// A step was not done by its `deadline`; the run may still end well.
    DeadlineMissed,
}

impl FailureKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::Stuck => "stuck",
            Self::DeadlineMissed => "deadline_missed",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Failed, Self::Stuck, Self::DeadlineMissed]
            .into_iter()
            .find(|kind| kind.as_str() == text)
    }
}

/// `"runs": { "on": ["failed", "stuck"], "workflows": ["billing/*"] }`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunsTrigger {
    /// `failed` and `stuck` when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<Vec<FailureKind>>,
    /// The workflows it hears about, by name (`billing/charge`) or by how the name begins
    /// (`billing/*`); every one when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflows: Option<Vec<String>>,
}

impl RunsTrigger {
    /// Whether it hears that `kind` happened to a run of the workflow `id` (`workflows/a/b@1`).
    #[must_use]
    pub fn hears(&self, kind: FailureKind, id: &str) -> bool {
        let kinds = self.on.as_deref();
        kinds
            .unwrap_or(&[FailureKind::Failed, FailureKind::Stuck])
            .contains(&kind)
            && self
                .workflows
                .as_ref()
                .is_none_or(|names| names.iter().any(|name| fits(name, id)))
    }

    /// A `request.body` of the shape its runs get.
    #[must_use]
    pub fn sample() -> Value {
        json!({
            "runId": "run_1", "workflow": "workflows/a@1", "kind": "failed", "step": "a",
            "error": { "code": "a", "message": "a", "node": "a@1" },
            "startedAt": "2026-01-01T00:00:00.000Z", "at": "2026-01-01T00:00:00.000Z",
            "attempt": 1, "count": 1,
        })
    }

    /// What `blokctl check` refuses in this trigger.
    pub(crate) fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (key, empty) in [
            ("on", self.on.as_ref().is_some_and(Vec::is_empty)),
            (
                "workflows",
                self.workflows.as_ref().is_some_and(Vec::is_empty),
            ),
        ] {
            if empty {
                out.push(format!(
                    "The runs trigger's \"{key}\" is empty, so nothing starts it. Leave it out or name one."
                ));
            }
        }
        for name in self.workflows.iter().flatten() {
            let start = name.strip_suffix('*').unwrap_or(name);
            if name.trim().is_empty() || start.contains('*') || name.contains("${") {
                out.push(format!(
                    "\"{name}\" names no workflow. Write a name (\"billing/charge\"), or how names begin (\"billing/*\")."
                ));
            }
        }
        out
    }
}

/// `name` is written as people say it (`billing/charge`) or as an id (`workflows/billing/charge@1`).
pub(crate) fn fits(name: &str, id: &str) -> bool {
    let name = name.strip_prefix("workflows/").unwrap_or(name);
    let id = id.strip_prefix("workflows/").unwrap_or(id);
    let path = id.rsplit_once('@').map_or(id, |(path, _)| path);
    match name.strip_suffix('*') {
        Some(start) => id.starts_with(start),
        None => name == id || name == path,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use super::{FailureKind, RunsTrigger};
    use crate::checker::NodeShape;

    fn trigger(value: Value) -> RunsTrigger {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn it_hears_the_workflows_it_names() {
        let charge = "workflows/billing/charge@1";
        for (names, hears) in [
            (json!(["billing/charge"]), true),
            (json!(["billing/*"]), true),
            (json!(["*"]), true),
            (json!(["workflows/billing/charge@1"]), true),
            (json!(["billing/charge@2"]), false),
            (json!(["billing"]), false),
            (json!(["mail/*", "billing/charge"]), true),
        ] {
            let on = trigger(json!({ "workflows": names }));
            assert_eq!(on.hears(FailureKind::Failed, charge), hears, "{names}");
        }
        let any = trigger(json!({}));
        assert!(any.hears(FailureKind::Stuck, charge));
        assert!(!any.hears(FailureKind::DeadlineMissed, charge));
        let late = trigger(json!({ "on": ["deadline_missed"] }));
        assert!(late.hears(FailureKind::DeadlineMissed, charge));
        assert!(!late.hears(FailureKind::Failed, charge));
    }

    fn found(runs: &Value, reads: &str) -> String {
        let wf = json!({ "name": "alerts/failed", "trigger": { "runs": runs }, "result": {},
            "steps": [{ "name": "n", "node": "test/n@1", "inputs": { "x": reads } }] });
        let shape = |_: &str| Some(NodeShape::default());
        let found = crate::check_workflow(&serde_json::from_value(wf).unwrap(), &shape).problems;
        let lines: Vec<String> = found.iter().map(ToString::to_string).collect();
        lines.join(" | ")
    }

    #[test]
    fn a_trigger_that_nothing_starts_is_refused() {
        assert_eq!(found(&json!({}), "a"), "");
        assert_eq!(found(&json!({ "workflows": ["billing/*"] }), "a"), "");
        for (runs, says) in [
            (json!({ "on": [] }), "\"on\" is empty"),
            (json!({ "workflows": [] }), "\"workflows\" is empty"),
            (json!({ "workflows": ["*/charge"] }), "names no workflow"),
            (json!({ "workflows": [" "] }), "names no workflow"),
        ] {
            let said = found(&runs, "a");
            assert!(said.contains(says), "{runs}: {said}");
        }
    }

    #[test]
    fn its_runs_read_what_the_host_writes() {
        let said = |reads: &str| {
            let wf = json!({ "name": "alerts/failed", "trigger": { "runs": {} }, "result": {},
                "steps": [{ "name": "n", "node": "test/n@1", "inputs": { "x": reads } }] });
            let contract = json!({ "id": "test/n@1", "output": { "type": "object" },
                "input": { "type": "object", "required": ["x"], "properties": { "x": { "type": "string" } } } });
            let set = [(
                "workflows/alerts/failed@1".to_owned(),
                serde_json::from_value(wf).unwrap(),
            )];
            let contracts = [(
                "test/n@1".to_owned(),
                serde_json::from_value(contract).unwrap(),
            )];
            crate::check_workflows(&set, &contracts.into())
                .0
                .join(" | ")
        };
        assert_eq!(said("${request.body.error.message}"), "");
        assert_eq!(said("Run ${request.body.runId}"), "");
        let query = said("${request.query.a}");
        assert!(query.contains("a run that failed"), "{query}");
        let lacks = said("${request.body.run_id}");
        assert!(lacks.contains("no run_id"), "{lacks}");
    }
}
