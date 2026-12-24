//! `trigger.stream.source` (ADR 0061): the node must listen to a broker, take the inputs written,
//! have its connections bound and belong to one trigger; and such a node is never a step.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use blok_domain::{NodeContract, Workflow, check_workflows};
use serde_json::{Value, json};

fn contracts() -> BTreeMap<String, NodeContract> {
    let closed = |props: Value, required: Value| {
        json!({ "type": "object", "additionalProperties": false,
            "properties": props, "required": required })
    };
    let input = closed(json!({ "queue": { "type": "string" } }), json!(["queue"]));
    let empty = closed(json!({}), json!([]));
    [
        json!({ "id": "mq/listen@1", "effects": ["stream.source"], "input": input, "output": empty,
            "connections": { "mq": { "provider": "mq" } } }),
        json!({ "id": "mq/get@1", "effects": ["network"], "input": input, "output": empty }),
    ]
    .into_iter()
    .map(|raw| {
        let c: NodeContract = serde_json::from_value(raw).unwrap();
        (c.id.clone(), c)
    })
    .collect()
}

fn consumer(group: &str, source: &Value) -> Workflow {
    serde_json::from_value(json!({
        "name": "consume", "version": "1.0.0",
        "trigger": { "stream": { "name": "s", "group": group, "source": source } },
        "steps": [{ "name": "one", "node": "mq/get@1", "inputs": { "queue": "q" } }], "result": { "ok": true }
    }))
    .unwrap()
}

fn problems(workflows: Vec<Workflow>) -> String {
    let named: Vec<(String, Workflow)> = workflows
        .into_iter()
        .enumerate()
        .map(|(n, w)| (format!("workflows/w{n}@1"), w))
        .collect();
    check_workflows(&named, &contracts()).0.join("\n")
}

#[test]
fn a_source_is_a_listener_with_its_inputs_and_connections() {
    let good =
        json!({ "node": "mq/listen@1", "inputs": { "queue": "q" }, "connect": { "mq": "mq" } });
    assert_eq!(problems(vec![consumer("g", &good)]), "");
    for (source, want) in [
        (json!({ "node": "mq/none@1" }), "is not a known node"),
        (
            json!({ "node": "mq/get@1", "inputs": { "queue": "q" } }),
            "does not listen to a broker",
        ),
        (
            json!({ "node": "mq/listen@1", "inputs": { "queue": "q" } }),
            "requires connection \"mq\"",
        ),
        (
            json!({ "node": "mq/listen@1", "connect": { "mq": "mq" } }),
            "do not fit",
        ),
        (
            json!({ "node": "mq/listen@1", "inputs": { "queue": 3 }, "connect": { "mq": "mq" } }),
            "do not fit",
        ),
        (
            json!({ "node": "mq/listen@1", "inputs": { "queue": "${env.Q}" }, "connect": { "mq": "mq" } }),
            "plain values",
        ),
    ] {
        let found = problems(vec![consumer("g", &source)]);
        assert!(found.contains(want), "{source}: {found}");
    }
}

#[test]
fn a_stream_has_one_source_and_a_listener_is_no_step() {
    let source =
        json!({ "node": "mq/listen@1", "inputs": { "queue": "q" }, "connect": { "mq": "mq" } });
    let found = problems(vec![consumer("a", &source), consumer("b", &source)]);
    assert!(
        found.contains("both give the stream \"s\" a source"),
        "{found}"
    );
    let step: Workflow = serde_json::from_value(json!({
        "name": "w", "version": "1.0.0",
        "steps": [{ "name": "hear", "node": "mq/listen@1", "inputs": { "queue": "q" }, "connect": { "mq": "mq" } }]
    }))
    .unwrap();
    assert!(problems(vec![step]).contains("so it is no step"));
}
