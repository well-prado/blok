//! `trigger.channel` (ADR 0069): a background workflow that starts when a realtime channel speaks,
//! and looks by itself every so often, since a notice may be lost.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ir::{Entry, Workflow, parse_duration_ms};

/// How often the workflow runs with no channel speaking, and what a trigger may ask.
const EVERY_MS: u64 = 15_000;
const MIN_EVERY_MS: u64 = 1_000;
const MAX_EVERY_MS: u64 = 3_600_000;
/// The longest name `realtime/publish@1` sends to.
const MAX_NAME: usize = 512;
const PUBLISH: &str = "realtime/publish@1";

/// `"channel": { "on": ["jobs"], "every": "15s" }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChannelTrigger {
    /// The channels that start the workflow: plain names, since no request exists to read.
    pub on: Vec<String>,
    /// Runs after this long with no channel speaking (15 s when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every: Option<String>,
    /// The `request.body` of every run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
}

impl ChannelTrigger {
    /// Milliseconds between two runs with no channel speaking.
    #[must_use]
    pub fn every_ms(&self) -> u64 {
        let set = self
            .every
            .as_deref()
            .and_then(|raw| parse_duration_ms(raw).ok());
        set.unwrap_or(EVERY_MS)
    }

    /// The `request.body` of every run.
    #[must_use]
    pub fn body(&self) -> Value {
        self.body.clone().unwrap_or_else(|| json!({}))
    }

    /// What `blokctl check` refuses in this trigger of `workflow`.
    pub(crate) fn problems(&self, workflow: &Workflow) -> Vec<String> {
        let mut out = Vec::new();
        if self.on.is_empty() {
            out.push(
                "The channel trigger's \"on\" is empty. Name the channels that start the workflow."
                    .to_owned(),
            );
        }
        for name in &self.on {
            if name.trim().is_empty() || name.len() > MAX_NAME {
                out.push(format!(
                    "\"{name}\" cannot be a channel. A name has 1 to {MAX_NAME} bytes."
                ));
            } else if name.contains("${") {
                out.push(format!(
                    "The channel trigger's on \"{name}\" reads a value, and no request exists yet to read it from. Write the channel's name."
                ));
            }
        }
        match self.every.as_deref().map(parse_duration_ms) {
            Some(Err(why)) => out.push(format!("The channel trigger's every: {why}")),
            Some(Ok(ms)) if !(MIN_EVERY_MS..=MAX_EVERY_MS).contains(&ms) => out.push(format!(
                "The channel trigger's every is \"{}\". It is from 1s to 1h.",
                self.every.as_deref().unwrap_or_default()
            )),
            _ => {}
        }
        if let Some(name) = self.starts_itself(&workflow.steps) {
            out.push(format!(
                "Every run tells the channel \"{name}\", which starts it again, without end. Publish it under an \"if\" that says there is more to do, or take \"{name}\" out of the trigger."
            ));
        }
        out
    }

    /// A channel of this trigger that `steps` tell in every run.
    fn starts_itself(&self, steps: &[Entry]) -> Option<&str> {
        steps.iter().find_map(|entry| match entry {
            Entry::Step(step) if step.node == PUBLISH && step.condition.is_none() => {
                let inputs = serde_json::to_value(&step.inputs).ok()?;
                let many = inputs["channels"].as_array().into_iter().flatten();
                let mut told = many.chain([&inputs["channel"]]).filter_map(Value::as_str);
                told.find_map(|told| self.on.iter().find(|name| *name == told))
                    .map(String::as_str)
            }
            Entry::Parallel { parallel } => self.starts_itself(parallel),
            Entry::Transaction(tx) => self.starts_itself(&tx.steps),
            _ => None,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use crate::checker::NodeShape;

    fn found(channel: &Value, steps: &Value) -> String {
        let wf = json!({ "name": "jobs/run", "trigger": { "channel": channel }, "steps": steps, "result": {} });
        let shape = |_: &str| Some(NodeShape::default());
        crate::check_workflow(&serde_json::from_value(wf).unwrap(), &shape)
            .problems
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" | ")
    }

    #[test]
    fn a_trigger_names_channels_and_a_bounded_interval() {
        let ok = json!({ "on": ["jobs"], "every": "1s" });
        assert_eq!(
            found(&ok, &json!([{ "name": "n", "node": "test/n@1" }])),
            ""
        );
        for (channel, says) in [
            (json!({ "on": [] }), "is empty"),
            (json!({ "on": [" "] }), "cannot be a channel"),
            (json!({ "on": ["run:${request.body.id}"] }), "reads a value"),
            (json!({ "on": ["jobs"], "every": "2h" }), "from 1s to 1h"),
            (json!({ "on": ["jobs"], "every": "10ms" }), "from 1s to 1h"),
            (json!({ "on": ["jobs"], "every": "soon" }), "every:"),
        ] {
            let said = found(&channel, &json!([{ "name": "n", "node": "test/n@1" }]));
            assert!(said.contains(says), "{channel}: {said}");
        }
    }

    #[test]
    fn its_runs_get_the_body_the_trigger_writes() {
        let said = |channel: Value, reads: &str| {
            let wf = json!({ "name": "jobs/run", "trigger": { "channel": channel }, "result": {},
                "steps": [{ "name": "n", "node": "test/n@1", "inputs": { "x": reads } }] });
            let contract = json!({ "id": "test/n@1", "output": { "type": "object" },
                "input": { "type": "object", "required": ["x"], "properties": { "x": { "type": "string" } } } });
            let set = [(
                "workflows/jobs/run@1".to_owned(),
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
        let bare = json!({ "on": ["jobs"] });
        let query = said(bare.clone(), "${request.query.a}");
        assert!(query.contains("started by a channel"), "{query}");
        let lacks = said(bare, "${request.body.a}");
        assert!(lacks.contains("in the channel trigger's body"), "{lacks}");
        let written = json!({ "on": ["jobs"], "body": { "a": "b" } });
        assert_eq!(said(written, "${request.body.a}"), "");
    }

    #[test]
    fn a_run_that_always_starts_the_next_is_refused() {
        let on = json!({ "on": ["jobs"], "body": { "more": false } });
        let tell = |more: Value| {
            let mut step = json!({ "name": "t", "node": "realtime/publish@1", "inputs": { "channel": "jobs" } });
            step.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            step
        };
        let always = found(&on, &json!([tell(json!({}))]));
        assert!(always.contains("without end"), "{always}");
        let inside = json!([{ "transaction": "w", "steps": [tell(json!({ "inputs": { "channels": ["a", "jobs"] } }))] }]);
        assert!(found(&on, &inside).contains("without end"));
        let when_more = json!([tell(json!({ "if": "${request.body.more} == true" }))]);
        assert_eq!(found(&on, &when_more), "");
        let other = json!([tell(json!({ "inputs": { "channel": "done" } }))]);
        assert_eq!(found(&on, &other), "");
    }
}
