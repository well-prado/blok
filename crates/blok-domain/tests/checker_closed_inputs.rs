//! A closed input takes its own fields only: the checker names an extra one a step's output
//! always carries, directly or through a sub-workflow's `request.body` (CORE-46), and checks
//! the node an `auth.verify` names (CORE-49).
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use blok_domain::{NodeContract, Workflow, check_workflows};
use serde_json::{Value, json};

fn contracts() -> BTreeMap<String, NodeContract> {
    let charge = |extra: bool| {
        let mut schema = json!({ "type": "object", "additionalProperties": false,
            "required": ["id"], "properties": { "id": { "type": "string" } } });
        if extra {
            schema["required"] = json!(["id", "anticipation"]);
            schema["properties"]["anticipation"] = json!({ "type": "string" });
        }
        schema
    };
    let holds = |extra: bool| {
        json!({ "type": "object", "additionalProperties": false,
        "required": ["charge"], "properties": { "charge": charge(extra) } })
    };
    let caller = |effect: &str| {
        json!({ "id": "", "effects": [effect],
        "input": { "type": "object", "additionalProperties": false, "required": ["credential"],
            "properties": { "credential": { "type": "string" } } },
        "output": { "type": "object", "additionalProperties": false, "required": ["subject"],
            "properties": { "subject": { "type": "string" } } } })
    };
    let nodes = [
        (
            "a/wide@1",
            json!({ "input": { "type": "object" }, "output": holds(true) }),
        ),
        (
            "a/exact@1",
            json!({ "input": { "type": "object" }, "output": holds(false) }),
        ),
        (
            "a/take@1",
            json!({ "input": holds(false), "output": { "type": "object" } }),
        ),
        ("k/verify@1", caller("db.read")),
        ("k/writes@1", caller("db")),
    ];
    nodes
        .into_iter()
        .map(|(id, mut raw)| {
            raw["id"] = json!(id);
            (id.to_owned(), serde_json::from_value(raw).unwrap())
        })
        .collect()
}

fn workflow(raw: Value) -> Workflow {
    serde_json::from_value(raw).unwrap()
}

fn take(name: &str, node: &str, from: &str) -> Value {
    json!({ "name": name, "node": node, "inputs": { "charge": from } })
}

fn child(step: &Value) -> (String, Workflow) {
    let wf = json!({ "name": "child", "steps": [step], "result": { "ok": true } });
    ("workflows/child@1".to_owned(), workflow(wf))
}

fn parent(source: &str, target: &str) -> (String, Workflow) {
    let steps =
        json!([{ "name": "s", "node": source, "inputs": {} }, take("t", target, "${s.charge}")]);
    let wf = json!({ "name": "parent", "steps": steps, "result": { "ok": true } });
    ("workflows/parent@1".to_owned(), workflow(wf))
}

#[test]
fn an_extra_field_is_named_through_a_sub_workflow_and_directly() {
    let body = take("x", "a/take@1", "${request.body.charge}");
    let nodes = contracts();
    for target in ["workflows/child@1", "a/take@1"] {
        let (problems, _) = check_workflows(&[child(&body), parent("a/wide@1", target)], &nodes);
        assert_eq!(problems.len(), 1, "{target}: {problems:?}");
        assert!(problems[0].contains("\"anticipation\""), "{problems:?}");
        let (problems, _) = check_workflows(&[child(&body), parent("a/exact@1", target)], &nodes);
        assert_eq!(problems, Vec::<String>::new(), "{target}: {problems:?}");
    }
    // A step the child may skip does not close its request.
    let mut skipped = body;
    skipped["if"] = json!("${request.body.apply} == true");
    let (problems, _) = check_workflows(
        &[child(&skipped), parent("a/wide@1", "workflows/child@1")],
        &nodes,
    );
    assert_eq!(problems, Vec::<String>::new(), "{problems:?}");
}

#[test]
fn a_verify_node_exists_only_reads_and_names_the_caller() {
    let found = |auth: Value| {
        let wf = workflow(json!({
            "name": "route",
            "trigger": { "http": { "method": "GET", "path": "/r", "auth": auth } },
            "steps": [{ "name": "s", "node": "a/exact@1", "inputs": {} }]
        }));
        check_workflows(&[("workflows/route@1".to_owned(), wf)], &contracts()).0
    };
    let verify = |node: &str| found(json!({ "mode": "optional", "verify": node }));
    assert_eq!(verify("k/verify@1"), Vec::<String>::new());
    for (node, why) in [
        ("k/none@1", "is not a known node"),
        ("k/writes@1", "may only read"),
        ("a/exact@1", "\"subject\""),
        ("a/take@1", "does not take that"),
    ] {
        let problems = verify(node);
        assert!(
            problems.len() == 1 && problems[0].contains(why),
            "{node}: {problems:?}"
        );
    }
    let public = found(json!({ "verify": "k/verify@1" }));
    assert!(public[0].contains("never runs"), "{public:?}");
}

/// BLOK-281: a check that reads a secret names its connection, as a step does.
#[test]
fn a_verify_node_binds_the_connections_it_needs() {
    let mut contracts = contracts();
    let mut bound = serde_json::to_value(&contracts["k/verify@1"]).unwrap();
    bound["id"] = json!("k/signed@1");
    bound["connections"] = json!({ "key": { "provider": "jwt" } });
    contracts.insert("k/signed@1".into(), serde_json::from_value(bound).unwrap());
    let verify = |verify: Value| {
        let wf = workflow(json!({
            "name": "route",
            "trigger": { "http": { "method": "GET", "path": "/r",
                "auth": { "mode": "optional", "verify": verify } } },
            "steps": [{ "name": "s", "node": "a/exact@1", "inputs": {} }]
        }));
        let written = serde_json::to_value(&wf).unwrap();
        assert_eq!(written["trigger"]["http"]["auth"]["verify"], verify);
        check_workflows(&[("workflows/route@1".to_owned(), wf)], &contracts).0
    };
    let with = |connect: Value| verify(json!({ "node": "k/signed@1", "connect": connect }));
    assert_eq!(with(json!({ "key": "signing" })), Vec::<String>::new());
    let unbound = verify(json!("k/signed@1"));
    assert!(
        unbound[0].contains("needs the connection \"key\""),
        "{unbound:?}"
    );
    let unknown = with(json!({ "key": "signing", "other": "x" }));
    assert!(
        unknown[0].contains("no connection \"other\""),
        "{unknown:?}"
    );
}

/// BLOK-316: a check that reads headers says which, and its input takes them.
#[test]
fn a_verify_node_takes_the_headers_the_trigger_names() {
    let mut contracts = contracts();
    let mut scoped = serde_json::to_value(&contracts["k/verify@1"]).unwrap();
    scoped["id"] = json!("k/scoped@1");
    scoped["input"]["properties"]["headers"] = json!({ "type": "object", "additionalProperties": false,
        "properties": { "x-project": { "type": "string" } } });
    contracts.insert("k/scoped@1".into(), serde_json::from_value(scoped).unwrap());
    let verify = |node: &str, headers: Value| {
        let verify = json!({ "node": node, "headers": headers });
        let wf = workflow(json!({
            "name": "route",
            "trigger": { "http": { "method": "GET", "path": "/r",
                "auth": { "mode": "optional", "verify": verify } } },
            "steps": [{ "name": "s", "node": "a/exact@1", "inputs": {} }]
        }));
        let written = serde_json::to_value(&wf).unwrap();
        assert_eq!(written["trigger"]["http"]["auth"]["verify"], verify);
        check_workflows(&[("workflows/route@1".to_owned(), wf)], &contracts).0
    };
    let fits = verify("k/scoped@1", json!(["X-Project"]));
    assert_eq!(fits, Vec::<String>::new());
    for (node, header, why) in [
        ("k/verify@1", "x-project", "{ credential, headers }"),
        ("k/scoped@1", "x-other", "x-other"),
        ("k/scoped@1", "x project", "is not a header name"),
    ] {
        let problems = verify(node, json!([header]));
        assert!(
            problems.len() == 1 && problems[0].contains(why),
            "{node} {header}: {problems:?}"
        );
    }
}

/// BLOK-335: a check that asks for the caller's address has an input that takes it.
#[test]
fn a_verify_node_takes_the_callers_address_when_the_trigger_asks() {
    let mut contracts = contracts();
    let mut doors = serde_json::to_value(&contracts["k/verify@1"]).unwrap();
    doors["id"] = json!("k/doors@1");
    doors["input"]["properties"]["ip"] = json!({ "type": "string" });
    contracts.insert("k/doors@1".into(), serde_json::from_value(doors).unwrap());
    let verify = |node: &str| {
        let verify = json!({ "node": node, "ip": true });
        let wf = workflow(json!({
            "name": "route",
            "trigger": { "http": { "method": "GET", "path": "/r",
                "auth": { "mode": "optional", "verify": verify } } },
            "steps": [{ "name": "s", "node": "a/exact@1", "inputs": {} }]
        }));
        let written = serde_json::to_value(&wf).unwrap();
        assert_eq!(written["trigger"]["http"]["auth"]["verify"], verify);
        check_workflows(&[("workflows/route@1".to_owned(), wf)], &contracts).0
    };
    assert_eq!(verify("k/doors@1"), Vec::<String>::new());
    let problems = verify("k/verify@1");
    assert!(
        problems.len() == 1 && problems[0].contains("{ credential, ip }"),
        "{problems:?}"
    );
}

/// BLOK-664: the node of `form.from` takes the page's address and only reads.
#[test]
fn a_node_that_says_a_form_fits_its_place() {
    let mut contracts = contracts();
    let object = json!({ "type": "object" });
    let input = json!({ "type": "object", "required": ["params"],
        "properties": { "params": object, "query": object } });
    for (id, effects) in [
        ("k/page@1", json!(["db.read"])),
        ("k/keeps@1", json!(["db"])),
    ] {
        let page = json!({ "id": id, "input": input, "output": object, "effects": effects });
        contracts.insert(id.into(), serde_json::from_value(page).unwrap());
    }
    let found = |form: Value, body: Option<Value>| {
        let mut http = json!({ "method": "POST", "path": "/r/:run", "form": form });
        if let Some(body) = body {
            http["body"] = body;
        }
        let wf = workflow(json!({ "name": "route", "trigger": { "http": http },
            "steps": [{ "name": "s", "node": "a/exact@1", "inputs": {} }] }));
        check_workflows(&[("workflows/route@1".to_owned(), wf)], &contracts).0
    };
    let from = |node: &str| found(json!({ "title": "T", "from": node }), None);
    assert_eq!(from("k/page@1"), Vec::<String>::new());
    for (node, why) in [
        ("k/none@1", "is not a known node"),
        ("k/keeps@1", "only read"),
        ("k/verify@1", "{ params, query }"),
    ] {
        let problems = from(node);
        assert!(
            problems.len() == 1 && problems[0].contains(why),
            "{node}: {problems:?}"
        );
    }
    let body = json!({ "type": "object", "properties": { "a": { "type": "string" } } });
    let both = found(json!({ "title": "T", "from": "k/page@1" }), Some(body));
    assert!(
        both.len() == 1 && both[0].contains("Take one out"),
        "{both:?}"
    );
}

/// BLOK-303: `auth.header` names a header of its own, whose credential a node checks.
#[test]
fn a_credential_header_is_checked_by_a_node_and_is_a_header_name() {
    let found = |auth: Value| {
        let wf = workflow(json!({
            "name": "route",
            "trigger": { "http": { "method": "GET", "path": "/r", "auth": auth } },
            "steps": [{ "name": "s", "node": "a/exact@1", "inputs": {} }]
        }));
        check_workflows(&[("workflows/route@1".to_owned(), wf)], &contracts()).0
    };
    let header =
        |name: &str| found(json!({ "mode": "required", "verify": "k/verify@1", "header": name }));
    assert_eq!(header("X-Api-Key"), Vec::<String>::new());
    // BLOK-366: the whole of it, for a scheme that is not Bearer.
    assert_eq!(header("Authorization"), Vec::<String>::new());
    for (name, why) in [
        ("", "is not a header name"),
        ("x api key", "is not a header name"),
        ("cookie", "is read already"),
    ] {
        let problems = header(name);
        assert!(
            problems.len() == 1 && problems[0].contains(why),
            "{name}: {problems:?}"
        );
    }
    let unchecked = found(json!({ "mode": "required", "header": "x-api-key" }));
    assert!(unchecked[0].contains("auth.verify"), "{unchecked:?}");
}

/// BLOK-376: the keys of an object written in a step, at any depth.
#[test]
fn an_object_written_in_a_step_has_the_keys_its_node_takes() {
    let found = |charge: Value| {
        let wf = workflow(json!({ "name": "pay", "steps": [
            { "name": "t", "node": "a/take@1", "inputs": { "charge": charge } }
        ] }));
        check_workflows(&[("workflows/pay@1".to_owned(), wf)], &contracts()).0
    };
    assert_eq!(found(json!({ "id": "c1" })), Vec::<String>::new());
    let extra = found(json!({ "id": "c1", "runId": "r1" }));
    assert!(
        extra.len() == 1 && extra[0].contains("has \"runId\"") && extra[0].contains("takes: id"),
        "{extra:?}"
    );
    let missing = found(json!({}));
    assert!(
        missing.len() == 1 && missing[0].contains("needs \"id\""),
        "{missing:?}"
    );
}

/// BLOK-372: what a verify node says for the limits is not part of the caller.
#[test]
fn auth_has_the_callers_fields_only() {
    let found = |text: &str| {
        let wf = workflow(json!({
            "name": "route",
            "trigger": { "http": { "method": "GET", "path": "/r", "auth": { "mode": "required" } } },
            "steps": [{ "name": "s", "node": "a/exact@1", "inputs": { "x": text } }]
        }));
        check_workflows(&[("workflows/route@1".to_owned(), wf)], &contracts()).0
    };
    for text in ["${auth.subject}", "${auth.tenantId}", "${auth.claims.plan}"] {
        assert_eq!(found(text), Vec::<String>::new(), "{text}");
    }
    let refused = found("${auth.rateLimit.key}");
    assert!(
        refused.len() == 1 && refused[0].contains("rateLimit"),
        "{refused:?}"
    );
}

/// BLOK-719: a value written in the workflow is held to the bounds of its field, which would
/// refuse it at each run; one that is read at run time is not known here.
#[test]
fn a_fixed_value_keeps_to_the_bounds_of_its_field() {
    let node: NodeContract = serde_json::from_value(json!({
        "id": "crypto/random@1", "output": { "type": "object" },
        "input": { "type": "object", "properties": {
            "bytes": { "type": "integer", "minimum": 8, "maximum": 64 },
            "name": { "type": "string", "minLength": 2, "maxLength": 5, "pattern": "^[a-z]+$" }
        } }
    }))
    .unwrap();
    let nodes = BTreeMap::from([(node.id.clone(), node)]);
    let found = |inputs: Value| {
        let wf = workflow(json!({ "name": "w", "steps": [
            { "name": "made", "node": "crypto/random@1", "inputs": inputs }
        ] }));
        check_workflows(&[("workflows/w@1".to_owned(), wf)], &nodes).0
    };
    for (inputs, why) in [
        (json!({ "bytes": 6 }), "must be >= 8"),
        (json!({ "bytes": 65 }), "must be <= 64"),
        (json!({ "name": "a" }), "must have length >= 2"),
        (json!({ "name": "abcdef" }), "must have length <= 5"),
        (json!({ "name": "AB" }), "must match pattern"),
    ] {
        let said = found(inputs.clone());
        assert!(
            said.len() == 1 && said[0].contains(why),
            "{inputs}: {said:?}"
        );
    }
    for fine in [
        json!({ "bytes": 8, "name": "abc" }),
        json!({ "bytes": "${request.body.bytes}", "name": "${request.body.name}" }),
        json!({ "name": "A${request.body.name}" }),
    ] {
        assert!(found(fine.clone()).is_empty(), "{fine}");
    }
}
