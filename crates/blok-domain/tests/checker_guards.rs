//! The static checker reads a workflow's guards: an `if` (a step's or a `conditions` branch's)
//! narrows a nullable value it proves is there (BLOK-141, BLOK-145), lets a step read a step
//! skipped by the same or a weaker `if` (BLOK-151), and a step answers only for the errors it can
//! raise (BLOK-144).
#![allow(clippy::unwrap_used)]

use blok_domain::{NodeContract, NodeShape, Workflow, check_workflow, check_workflows};
use serde_json::{Value, json};

fn contract(raw: &Value) -> NodeContract {
    serde_json::from_value(raw.clone()).unwrap()
}

/// `t/give@1` answers `{id: string | null, n: integer}`; `t/take@1` needs `{id: string}`;
/// `t/tz@1` fails with `unknown_timezone` only when given `timezone`.
fn node(id: &str) -> Option<NodeContract> {
    let raw = match id {
        "t/give@1" => json!({
            "id": id,
            "input": { "type": "object" },
            "output": { "type": "object", "additionalProperties": false, "required": ["id", "n"],
                "properties": { "id": { "type": ["string", "null"] }, "n": { "type": "integer" } } }
        }),
        "t/take@1" => json!({
            "id": id,
            "input": { "type": "object", "additionalProperties": false, "required": ["id"],
                "properties": { "id": { "type": "string" } } },
            "output": { "type": "object", "additionalProperties": false, "properties": {} }
        }),
        "t/nest@1" => json!({
            "id": id,
            "input": { "type": "object" },
            "output": { "type": "object", "additionalProperties": false, "required": ["customer"],
                "properties": { "customer": { "type": ["object", "null"], "required": ["id"],
                    "additionalProperties": false, "properties": { "id": { "type": "string" } } } } }
        }),
        "t/tz@1" => json!({
            "id": id,
            "input": { "type": "object", "additionalProperties": false,
                "properties": { "timezone": { "type": "string" } } },
            "output": { "type": "object", "additionalProperties": false, "properties": {} },
            "errors": ["unknown_timezone", "boom"],
            "errorInputs": { "unknown_timezone": ["timezone"] }
        }),
        "t/start@1" => json!({
            "id": id,
            "input": { "type": "object", "additionalProperties": false, "properties": {
                "wait": { "type": "boolean", "default": true },
                "onBusy": { "type": "string", "default": "queue" } } },
            "output": { "type": "object", "additionalProperties": false, "properties": {} },
            "errors": ["busy", "child_failed"],
            "errorInputs": { "busy": ["onBusy=fail"], "child_failed": ["wait=true"] }
        }),
        "t/list@1" => json!({
            "id": id,
            "input": { "type": "object" },
            "output": { "type": "array", "items": { "type": "string" } }
        }),
        _ => return None,
    };
    Some(contract(&raw))
}

fn lookup(id: &str) -> Option<NodeShape> {
    node(id).as_ref().map(NodeShape::from)
}

fn problems(steps: &Value) -> Vec<String> {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "guards",
        "trigger": { "http": { "method": "POST", "path": "/g", "errors": { "boom": 500 } } },
        "steps": steps,
        "result": { "ok": true }
    }))
    .unwrap();
    let found = check_workflow(&wf, &lookup).problems;
    found.iter().map(ToString::to_string).collect()
}

#[test]
fn a_run_with_a_timeout_has_room_for_its_waits_and_deadlines() {
    let found = |timeout: Value, steps: Value| -> Vec<String> {
        let wf = json!({ "name": "limits", "timeout": timeout, "steps": steps, "result": {} });
        let checked = check_workflow(&serde_json::from_value(wf).unwrap(), &lookup);
        checked.problems.iter().map(ToString::to_string).collect()
    };
    let wait = || json!([{ "name": "paid", "wait": { "event": "paid", "timeout": "1h" } }]);
    let late = || json!([{ "name": "g", "node": "t/give@1", "inputs": {}, "deadline": "20m" }]);
    assert_eq!(found(json!("2h"), wait()), Vec::<String>::new());
    assert_eq!(
        found(json!({ "running": "10m" }), wait()),
        Vec::<String>::new()
    );
    assert_eq!(found(json!("30m"), late()), Vec::<String>::new());
    let told = |problems: Vec<String>, says: &str| {
        assert!(
            problems.len() == 1 && problems[0].contains(says),
            "{problems:?}"
        );
    };
    told(found(json!("1h"), wait()), "the whole run take");
    told(found(json!("10m"), late()), "deadline");
    told(found(json!({ "running": "10m" }), late()), "deadline");
    told(found(json!("soon"), json!([give()])), "invalid \"timeout\"");
}

fn give() -> Value {
    json!({ "name": "g", "node": "t/give@1", "inputs": {} })
}

fn take(guard: Option<&str>) -> Value {
    let mut step = json!({ "name": "t", "node": "t/take@1", "inputs": { "id": "${g.id}" } });
    if let Some(guard) = guard {
        step["if"] = json!(guard);
    }
    step
}

#[test]
fn a_step_if_narrows_what_it_proves_is_there() {
    let unguarded = problems(&json!([give(), take(None)]));
    assert!(
        unguarded.iter().any(|p| p.contains("may be null")),
        "{unguarded:?}"
    );
    for guard in [
        "${g.id} != null",
        "${g.id} == 'x'",
        "!(${g.id} == null)",
        "${g.n} > 0 && ${g.id} != null",
        "(${g.id} != null && ${g.n} > 0) || (${g.id} != null && ${g.n} < 0)",
    ] {
        let found = problems(&json!([give(), take(Some(guard))]));
        assert!(found.is_empty(), "{guard}: {found:?}");
    }
    for guard in [
        "${g.id} == null",
        "${g.id} != null || ${g.n} > 0",
        "${g.n} > 0",
    ] {
        let found = problems(&json!([give(), take(Some(guard))]));
        assert!(
            found.iter().any(|p| p.contains("may be null")),
            "{guard}: {found:?}"
        );
    }
}

#[test]
fn a_conditions_branch_narrows_like_an_if() {
    let branches = json!([give(), { "conditions": [
        { "if": "${g.id} != null", "steps": [take(None)] },
        { "else": [{ "name": "u", "node": "t/take@1", "inputs": { "id": "${g.id}" } }] }
    ] }]);
    let found = problems(&branches);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("step \"u\"") && found[0].contains("may be null"),
        "{found:?}"
    );
}

#[test]
fn a_step_reads_a_skipped_step_only_under_the_same_or_a_stronger_if() {
    let skipped =
        json!({ "name": "s", "node": "t/give@1", "if": "${request.body.more}", "inputs": {} });
    let reader = |name: &str, guard: Option<&str>| {
        let mut step = json!({ "name": name, "node": "t/take@1", "inputs": { "id": "x${s.n}" } });
        if let Some(guard) = guard {
            step["if"] = json!(guard);
        }
        step
    };
    for guard in [
        "${request.body.more}",
        "${request.body.more} && ${request.body.other} == 1",
        "${s.n} != null",
        "${s.n} != null && ${s.n} > 2",
    ] {
        let found = problems(&json!([skipped, reader("r", Some(guard))]));
        assert!(found.is_empty(), "{guard}: {found:?}");
    }
    let in_branch = json!([skipped, { "conditions": [
        { "if": "${request.body.more}", "steps": [reader("r", None)] }
    ] }]);
    assert_eq!(problems(&in_branch), Vec::<String>::new());
    for guard in [
        None,
        Some("${request.body.other} == 1"),
        Some("${request.body.more} || ${request.body.other} == 1"),
        Some("${s.n} > 2"),
    ] {
        let found = problems(&json!([skipped, reader("r", guard)]));
        assert!(
            found
                .iter()
                .any(|p| p.contains("reads step \"s\"") && p.contains("\"if\"")),
            "{guard:?}: {found:?}"
        );
    }
}

#[test]
fn a_step_answers_only_for_errors_its_inputs_can_raise() {
    let tz = |inputs: Value| json!([{ "name": "now", "node": "t/tz@1", "inputs": inputs }]);
    assert_eq!(problems(&tz(json!({}))), Vec::<String>::new());
    let given = problems(&tz(json!({ "timezone": "America/Sao_Paulo" })));
    assert!(
        given.len() == 1 && given[0].contains("\"unknown_timezone\""),
        "{given:?}"
    );
}

/// `"onBusy=fail"` in `errorInputs` is that input with that value (BLOK-521).
#[test]
fn an_error_may_need_an_input_with_one_value() {
    let raised = |inputs: Value| {
        let steps = json!([{ "name": "s", "node": "t/start@1", "inputs": inputs }]);
        let found = problems(&steps).join("\n");
        (
            found.contains("\"busy\""),
            found.contains("\"child_failed\""),
        )
    };
    assert_eq!(
        raised(json!({ "wait": false, "onBusy": "queue" })),
        (false, false)
    );
    assert_eq!(raised(json!({})), (false, true), "the default waits");
    assert_eq!(
        raised(json!({ "wait": true, "onBusy": "fail" })),
        (true, true)
    );
    let read = json!({ "wait": "${request.body.wait}", "onBusy": "${request.body.busy}" });
    assert_eq!(raised(read), (true, true), "a template may read any value");
}

/// A later branch knows every earlier condition failed: `else` after `== null` proves the value
/// is there (BLOK-180).
#[test]
fn an_else_knows_the_earlier_conditions_failed() {
    let u = json!({ "name": "u", "node": "t/take@1", "inputs": { "id": "${g.id}" } });
    let after_null = json!([give(), { "conditions": [
        { "if": "${g.id} == null", "steps": [] },
        { "else": [u.clone()] }
    ] }]);
    assert_eq!(problems(&after_null), Vec::<String>::new());
    let after_either = json!([give(), { "conditions": [
        { "if": "${g.n} > 1 || ${g.id} == null", "steps": [] },
        { "if": "${g.n} > 0", "steps": [u.clone()] }
    ] }]);
    assert_eq!(problems(&after_either), Vec::<String>::new());
    let after_other = json!([give(), { "conditions": [
        { "if": "${g.n} > 0", "steps": [] },
        { "else": [u] }
    ] }]);
    let found = problems(&after_other);
    assert!(found.iter().any(|p| p.contains("may be null")), "{found:?}");
}

/// A field read through an object that may be null may be null itself (BLOK-180).
#[test]
fn a_field_of_a_nullable_object_may_be_null() {
    let read = |guard: Option<&str>| {
        let mut step =
            json!({ "name": "t", "node": "t/take@1", "inputs": { "id": "${c.customer.id}" } });
        if let Some(guard) = guard {
            step["if"] = json!(guard);
        }
        problems(&json!([{ "name": "c", "node": "t/nest@1", "inputs": {} }, step]))
    };
    let found = read(None);
    assert!(found.iter().any(|p| p.contains("may be null")), "{found:?}");
    assert_eq!(read(Some("${c.customer} != null")), Vec::<String>::new());
    assert_eq!(read(Some("${c.customer.id} != null")), Vec::<String>::new());
}

/// A field of a null fails the run, wherever a template reads it: in a node's answer and in a
/// called workflow's, a text and the result included (BLOK-466). A condition reads it as null.
#[test]
fn a_template_may_not_read_a_field_of_what_may_be_null() {
    let called: Workflow = serde_json::from_value(json!({
        "name": "t1", "steps": [{ "name": "g", "node": "t/give@1" }],
        "result": { "o": null, "c": "${g.id}" }
    }))
    .unwrap();
    let with = |steps: Value, result: Value| {
        let wf: Workflow =
            serde_json::from_value(json!({ "name": "w", "steps": steps, "result": result }))
                .unwrap();
        let all = [
            ("workflows/t1@1".to_owned(), called.clone()),
            ("workflows/w@1".to_owned(), wf),
        ];
        let nodes =
            ["t/give@1", "t/take@1", "t/nest@1"].map(|id| (id.to_owned(), node(id).unwrap()));
        check_workflows(&all, &nodes.into()).0
    };
    let d = json!({ "name": "d", "node": "workflows/t1@1" });
    let take = |id: &str| json!({ "name": "t", "node": "t/take@1", "inputs": { "id": id } });
    for id in ["${d.o.id}", "by ${d.o.id}"] {
        let found = with(json!([d, take(id)]), json!({}));
        assert!(
            found
                .iter()
                .any(|p| p.contains("reads \"id\" of ${d.o}, which may be null")),
            "{found:?}"
        );
    }
    let found = with(json!([d]), json!({ "by": "${d.o.id}" }));
    assert_eq!(found.len(), 1, "{found:?}");

    let nest = json!({ "name": "c", "node": "t/nest@1" });
    let mut read = take("by ${c.customer.id}");
    assert_eq!(with(json!([nest, read]), json!({})).len(), 1);
    read["if"] = json!("${c.customer} != null");
    assert_eq!(with(json!([nest, read]), json!({})), Vec::<String>::new());
    read["inputs"]["id"] = json!("x");
    read["if"] = json!("${c.customer.id} == \"a\"");
    assert_eq!(with(json!([nest, read]), json!({})), Vec::<String>::new());
}

/// Past a `fail` with an `if`, that `if` did not hold (BLOK-466); one in a branch that goes on, or
/// in a step's `onError`, rules out nothing after it.
#[test]
fn a_fail_proves_what_it_ruled_out() {
    let nest = json!({ "name": "c", "node": "t/nest@1" });
    let read =
        json!({ "name": "t", "node": "t/take@1", "inputs": { "id": "by ${c.customer.id}" } });
    let gone = json!({ "fail": "boom", "if": "${c.customer} == null" });
    let stop = json!([{ "fail": "boom" }]);
    let on = json!([give()]);
    let branch =
        |cond: &str, steps: &Value| json!({ "conditions": [{ "if": cond, "steps": steps }] });
    for steps in [
        json!([nest, gone, read]),
        json!([nest, { "transaction": "tx", "steps": [gone] }, read]),
        json!([nest, branch("${c.customer} == null", &stop), read]),
    ] {
        assert_eq!(problems(&steps), Vec::<String>::new(), "{steps}");
    }
    let mut caught = give();
    caught["onError"] = json!([gone]);
    for steps in [
        json!([nest, read, gone]),
        json!([nest, caught, read]),
        json!([nest, branch("${c.customer} == null", &on), read]),
        json!([nest, branch("${c.customer} != null", &json!([gone])), read]),
        json!([nest, { "conditions": [
            { "if": "${c.customer.id} == 'a'", "steps": on },
            { "if": "${c.customer} == null", "steps": stop },
        ] }, read]),
    ] {
        let found = problems(&steps);
        assert!(
            found.iter().any(|p| p.contains("may be null")),
            "{steps}: {found:?}"
        );
    }
}

/// CORE-28: one branch runs, so two of them may name a step alike, and each reads its own.
#[test]
fn exclusive_branches_may_use_the_same_step_names() {
    let same = json!([give(), { "conditions": [
        { "if": "${g.n} == 1", "steps": [
            { "name": "s", "node": "t/give@1", "if": "${g.n} == 5", "inputs": {} },
            { "name": "r", "node": "t/take@1", "if": "${s.n} != null", "inputs": { "id": "x" } }
        ] },
        { "if": "${g.n} == 2", "steps": [
            { "name": "s", "node": "t/nest@1", "inputs": {} },
            { "name": "r", "node": "t/take@1", "inputs": { "id": "x${s.customer}" } }
        ] },
        { "else": [{ "name": "s", "node": "t/give@1", "inputs": {} }] }
    ] }]);
    assert_eq!(problems(&same), Vec::<String>::new());

    // Not with a step outside the branches, before or after, nor twice in one branch.
    let branch = |steps: Value| json!({ "conditions": [{ "if": "${g.n} == 1", "steps": steps }] });
    let named = |name: &str| json!({ "name": name, "node": "t/give@1", "inputs": {} });
    for steps in [
        json!([give(), branch(json!([named("g")]))]),
        json!([give(), branch(json!([named("s")])), named("s")]),
        json!([give(), branch(json!([named("s"), named("s")]))]),
    ] {
        let found = problems(&steps);
        assert!(
            found.iter().any(|p| p.contains("Two steps are named")),
            "{found:?}"
        );
    }
}

#[test]
fn an_http_path_starts_with_a_slash() {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "orders",
        "trigger": { "http": { "method": "GET", "path": "orders" } },
        "steps": [{ "name": "a", "node": "t/give@1" }],
        "result": { "ok": true }
    }))
    .unwrap();
    let problems = check_workflow(&wf, &lookup).problems;
    assert!(
        problems
            .iter()
            .any(|p| p.to_string().contains("A path starts with")),
        "{problems:?}"
    );
}

/// `if ${g.n} > 0` runs `one`, `else` runs `other`, then `t/take@1` takes `reads`.
fn after(one: &Value, other: Option<&Value>, reads: &str) -> Vec<String> {
    let mut branches = vec![json!({ "if": "${g.n} > 0", "steps": one })];
    branches.extend(other.map(|steps| json!({ "else": steps })));
    problems(&json!([
        give(),
        { "conditions": branches },
        { "name": "t", "node": "t/take@1", "inputs": { "id": reads } }
    ]))
}

fn named(name: &str, node: &str) -> Value {
    json!({ "name": name, "node": node, "inputs": {} })
}

/// BLOK-313.
#[test]
fn a_step_every_branch_makes_is_read_after_a_block_with_an_else() {
    let nest = json!([named("made", "t/nest@1")]);
    let give = json!([named("made", "t/give@1")]);
    let stop = json!([{ "fail": "boom" }]);
    // The same output in both, and a branch that ends the run makes no difference.
    let same = after(&give, Some(&give), "${made.id}");
    assert!(
        same.len() == 1 && same[0].contains("may be null"),
        "{same:?}"
    );
    let ended = after(&give, Some(&stop), "${made.n}");
    assert!(
        ended.len() == 1 && ended[0].contains("expects string"),
        "{ended:?}"
    );
    // A field only one branch gives is null when the other ran; one neither gives is not there.
    let other = after(&nest, Some(&give), "${made.n}");
    assert!(other.len() == 1, "{other:?}");
    let neither = after(&nest, Some(&give), "${made.nope}");
    assert!(neither[0].contains("has no field \"nope\""), "{neither:?}");
    // Without an `else`, in one branch only, or behind an `if` of its own, it may not have run.
    let mut maybe = give.clone();
    maybe[0]["if"] = json!("${g.id} != null");
    let elsewhere = json!([named("else-made", "t/give@1")]);
    for (one, other) in [
        (&give, None),
        (&give, Some(&elsewhere)),
        (&give, Some(&maybe)),
    ] {
        let found = after(one, other, "${made.id}");
        assert!(
            found.iter().any(|p| p.contains("may not have run")),
            "{other:?}: {found:?}"
        );
    }
    // A list and an object have nothing in common to read.
    let list = json!([named("made", "t/list@1")]);
    let mixed = after(&give, Some(&list), "${made.id}");
    assert!(mixed[0].contains("different kinds"), "{mixed:?}");
}

/// BLOK-346: a workflow whose every read of a value tests it for null takes null, so a step that
/// calls it may hand over one that may be null.
#[test]
fn a_called_workflow_takes_null_where_it_tests_for_it() {
    let found = |inner: &Value| {
        let of = |raw: Value| serde_json::from_value::<Workflow>(raw).unwrap();
        let inside = of(json!({ "name": "inner", "steps": inner, "result": { "ok": true } }));
        let outside = of(json!({ "name": "outer", "steps": [give(),
            { "name": "c", "node": "workflows/inner@1", "inputs": { "key": "${g.id}" } }],
            "result": { "ok": true } }));
        let both = [
            ("workflows/inner@1".to_owned(), inside),
            ("workflows/outer@1".to_owned(), outside),
        ];
        let nodes = ["t/give@1", "t/take@1"].map(|id| (id.to_owned(), node(id).unwrap()));
        check_workflows(&both, &nodes.into()).0
    };
    let step = |name: &str, guard: Option<&str>| {
        let inputs = json!({ "id": "${request.body.key}" });
        let mut step = json!({ "name": name, "node": "t/take@1", "inputs": inputs });
        if let Some(guard) = guard {
            step["if"] = json!(guard);
        }
        step
    };
    let tested = "${request.body.key} != null";
    for fine in [
        json!([step("a", Some(tested))]),
        json!([
            step("a", Some(tested)),
            step("b", Some("${request.body.key} == 'x'"))
        ]),
        json!([{ "conditions": [{ "if": tested, "steps": [step("a", None)] }] }]),
    ] {
        assert_eq!(found(&fine), [] as [&str; 0], "{fine}");
    }
    for fails_on_null in [
        json!([step("a", None)]),
        json!([step("a", Some(tested)), step("b", None)]),
        json!([step("a", Some("${request.body.other} != null"))]),
        json!([step(
            "a",
            Some("${request.body.key} != null || ${request.body.other} == 1")
        )]),
    ] {
        let problems = found(&fails_on_null);
        assert!(
            problems.iter().any(|p| p.contains("may be null")),
            "{fails_on_null}: {problems:?}"
        );
    }
}

#[test]
fn an_on_error_that_always_fails_leaves_only_its_own_code() {
    let ending = |on_error: Value| {
        let inner = json!({ "name": "inner", "steps": [
            { "name": "at", "node": "t/tz@1", "inputs": {}, "onError": on_error }
        ] });
        let outer = json!({ "name": "outer", "result": { "ok": true },
            "trigger": { "http": { "method": "POST", "path": "/x" } },
            "steps": [{ "name": "call", "node": "workflows/inner@1", "inputs": {} }] });
        let set = [("workflows/inner@1", inner), ("workflows/outer@1", outer)]
            .map(|(id, wf)| (id.to_owned(), serde_json::from_value(wf).unwrap()));
        let nodes = [("t/tz@1".to_owned(), node("t/tz@1").unwrap())];
        let said = check_workflows(&set, &nodes.into()).0.join(" | ");
        ["boom", "swapped", "other"].map(|code| said.contains(&format!("with \"{code}\"")))
    };
    let swap = json!({ "fail": "swapped" });
    assert_eq!(ending(json!([swap])), [false, true, false]);
    let when = json!({ "fail": "swapped", "if": "${error.code} == \"boom\"" });
    assert_eq!(ending(json!([when])), [true, true, false]);
    let either = json!({ "conditions": [
        { "if": "${error.retryable} == true", "steps": [swap] }, { "else": [{ "fail": "other" }] }
    ] });
    assert_eq!(ending(json!([either])), [false, true, true]);
    let half = json!({ "conditions": [{ "if": "${error.code} == \"x\"", "steps": [swap] }] });
    assert_eq!(ending(json!([half])), [true, true, false]);
}

/// BLOK-448: nothing reads a step that is turned off, not even to ask whether it ran, unless it
/// is off too. What the step itself holds is not checked until it is on again.
#[test]
fn a_step_turned_off_is_read_by_nobody() {
    let give = |off: bool| json!({ "name": "g", "node": "t/give@1", "inputs": {}, "off": off });
    let take = |off: bool| json!({ "name": "t", "node": "t/tz@1", "off": off, "inputs": { "timezone": "${g.n}" } });
    let only = json!({ "name": "t", "node": "t/list@1", "if": "${g.id} != null", "inputs": {} });
    for reads in [take(false), only.clone()] {
        let found = problems(&json!([give(true), reads]));
        let said = |problem: &&String| problem.contains("reads step \"g\", which is turned off");
        assert_eq!(found.iter().filter(said).count(), 1, "{found:?}");
    }
    let alone = json!({ "name": "a", "node": "t/list@1", "inputs": {} });
    let unfinished = json!({ "name": "u", "node": "nobody/has-it@1", "off": true });
    for fine in [
        json!([give(true), take(true), alone]),
        json!([unfinished, alone]),
        json!([give(false), only]),
    ] {
        assert_eq!(problems(&fine), Vec::<String>::new(), "{fine}");
    }
}
