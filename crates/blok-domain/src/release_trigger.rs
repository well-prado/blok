//! `trigger.release` (ADR 0082): a workflow that runs once for each version of the app that is
//! published.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// `"release": {}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReleaseTrigger {}

impl ReleaseTrigger {
    /// A `request.body` of the shape its runs get.
    #[must_use]
    pub fn sample() -> Value {
        json!({ "version": "a", "previous": "a" })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    fn said(reads: &str) -> String {
        let wf = json!({ "name": "prices/sync", "trigger": { "release": {} }, "result": {},
            "steps": [{ "name": "n", "node": "test/n@1", "inputs": { "x": reads } }] });
        let contract = json!({ "id": "test/n@1", "output": { "type": "object" },
            "input": { "type": "object", "required": ["x"], "properties": { "x": { "type": "string" } } } });
        let set = [(
            "workflows/prices/sync@1".to_owned(),
            serde_json::from_value(wf).unwrap(),
        )];
        let contracts = [(
            "test/n@1".to_owned(),
            serde_json::from_value(contract).unwrap(),
        )];
        crate::check_workflows(&set, &contracts.into())
            .0
            .join(" | ")
    }

    #[test]
    fn its_runs_read_what_the_host_writes() {
        assert_eq!(said("${request.body.version}"), "");
        let query = said("${request.query.a}");
        assert!(query.contains("a new version of the app"), "{query}");
        let lacks = said("${request.body.deploy}");
        assert!(lacks.contains("release trigger has no deploy"), "{lacks}");
        let ip = said("${request.ip}");
        assert!(ip.contains("request.ip"), "{ip}");
    }
}
