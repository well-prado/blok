//! `trigger.http.refused`: the workflow that hears of a request the host refused before the route's
//! own workflow ran, for an app that keeps every request it was sent (BLOK-386).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::http_lines::waits;
use crate::ir::Workflow;
use crate::problem::{Code, Problem};

/// `"refused": { "run": "workflows/requests/refused@1" }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HttpRefused {
    /// The workflow that gets the refusal as `${request.body}`: `{ status, code, answer, body }`.
    pub run: String,
}

/// The workflow that hears of the requests this one's route refused.
pub(crate) fn hears(workflow: &Workflow) -> Option<&String> {
    let http = workflow.trigger.as_ref()?.http.as_ref()?;
    http.refused.as_ref().map(|refused| &refused.run)
}

/// Whether each trigger's `refused.run` names another workflow, one that does not wait: the caller
/// gets its answer once that run ended.
pub(crate) fn check_targets(workflows: &[(String, Workflow)], problems: &mut Vec<Problem>) {
    let by_id: BTreeMap<&str, &Workflow> =
        workflows.iter().map(|(id, wf)| (id.as_str(), wf)).collect();
    for (id, run) in workflows
        .iter()
        .filter_map(|(id, wf)| Some((id, hears(wf)?)))
    {
        match by_id.get(run.as_str()).filter(|_| run != id) {
            None => {
                let line = format!(
                    "{id}: the trigger's refused.run is \"{run}\", which is not another workflow of this app."
                );
                problems.push(Problem::in_field(
                    Code::UnknownNode,
                    id,
                    "trigger.http.refused.run",
                    line,
                ));
            }
            Some(target) if waits(&target.steps) => {
                let line = format!(
                    "{id}: the trigger's refused.run is {run}, which has a wait, and the refused caller gets its answer once that run ended. Take the wait out."
                );
                problems.push(Problem::in_field(
                    Code::UnfitNode,
                    id,
                    "trigger.http.refused.run",
                    line,
                ));
            }
            Some(_) => {}
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use crate::checker::check_workflows;

    fn found(auth: &str, run: &str, hook: Value) -> String {
        let route = json!({
            "name": "orders", "result": "${request.body}", "steps": [step()],
            "trigger": { "http": {
                "method": "POST", "path": "/orders", "auth": { "mode": auth }, "refused": { "run": run }
            } }
        });
        let set: Vec<_> = [("workflows/orders@1", route), ("workflows/refused@1", hook)]
            .into_iter()
            .map(|(id, wf)| (id.to_owned(), serde_json::from_value(wf).unwrap()))
            .collect();
        let contract = json!({ "id": "test/n@1", "input": { "type": "object" }, "output": { "type": "object" } });
        let contracts = [(
            "test/n@1".to_owned(),
            serde_json::from_value(contract).unwrap(),
        )];
        check_workflows(&set, &contracts.into()).0.join(" | ")
    }

    fn step() -> Value {
        json!({ "name": "n", "node": "test/n@1" })
    }

    #[test]
    fn the_hook_is_another_workflow_that_does_not_wait_and_may_have_no_caller() {
        let hook = |result: &str| json!({ "name": "refused", "steps": [step()], "result": result });
        let good = "workflows/refused@1";
        assert_eq!(found("required", good, hook("${request.body.code}")), "");
        assert!(found("required", "workflows/none@1", hook("x")).contains("not another workflow"));
        assert!(
            found("required", "workflows/orders@1", hook("x")).contains("not another workflow")
        );
        let waits = json!({ "name": "refused", "steps": [step(), { "wait": { "for": "1s" } }] });
        assert!(found("required", good, waits).contains("has a wait"));
        // A refused caller may be nobody, whatever the route asks for.
        assert_eq!(found("required", good, hook("${auth.subject}")), "");
        assert_ne!(found("public", good, hook("${auth.subject}")), "");
    }
}
