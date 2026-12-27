//! `GET /__blok/api/v1/runs/:id` (ADR 0073) says of each step what the engine did with it: every
//! handler here notes its own calls, and the answer is compared with those notes.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    CallOptions, Engine, EngineBuilder, KeepValues, NodeContext, NodeHandler, RunJournal,
    TraceStore,
};
use blok_server::BlokServerBuilder;
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};
use tower::ServiceExt;

/// The values each call was given, in order: what really ran.
type Notes = Arc<Mutex<Vec<Value>>>;

/// Returns `{ v }` as given; `v: "boom"` is refused and `v: "lost"` fails for a passing reason.
struct Note {
    contract: NodeContract,
    notes: Notes,
}

#[async_trait]
impl NodeHandler for Note {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        self.notes.lock().unwrap().push(input["v"].clone());
        if input["v"] == "boom" {
            let id = self.contract.id.clone();
            return Err(BlokError::new(
                "refused",
                "No.",
                id,
                ErrorCategory::Conflict,
            ));
        }
        if input["v"] == "lost" {
            let id = self.contract.id.clone();
            let lost = BlokError::new("worker_lost", "Gone.", id, ErrorCategory::Dependency);
            return Err(lost.with_retryable(true));
        }
        Ok(input)
    }
}

struct Bench {
    app: Router,
    engine: Arc<Engine>,
    notes: Notes,
}

const ROOT: &str = "workflows/bench@1";

fn node(id: &str, effects: &[&str], notes: &Notes) -> Arc<dyn NodeHandler> {
    let shape = || {
        let v = BTreeMap::from([("v".to_owned(), JsonSchema::default())]);
        JsonSchema::object(v, vec!["v".to_owned()]).closed()
    };
    let mut contract = NodeContract::new(id, shape(), shape());
    contract.effects = effects.iter().map(|e| (*e).to_owned()).collect();
    contract.errors = vec!["refused".to_owned()];
    let notes = Arc::clone(notes);
    Arc::new(Note { contract, notes })
}

/// An app with the pure node `t/say@1`, `t/act@1` which has an effect, and these workflows.
fn bench(workflows: &[(&str, Value)]) -> Bench {
    bench_keeping(KeepValues::None, workflows)
}

fn bench_keeping(keep: KeepValues, workflows: &[(&str, Value)]) -> Bench {
    let store = Arc::new(MemoryStore::new());
    let notes = Notes::default();
    let parsed: Vec<(String, Workflow)> = workflows
        .iter()
        .map(|(id, steps)| {
            let wf = json!({ "name": id, "steps": steps });
            ((*id).to_owned(), serde_json::from_value(wf).unwrap())
        })
        .collect();
    let mut builder = EngineBuilder::new()
        .keep_values(keep)
        .node(node("t/say@1", &[], &notes))
        .node(node("t/act@1", &["db"], &notes))
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>);
    for (id, wf) in &parsed {
        builder = builder.workflow(id, wf.clone());
    }
    let (engine, shapes) = builder.build().unwrap();
    let engine = Arc::new(engine);
    let app = BlokServerBuilder::new(Arc::clone(&engine), parsed, shapes)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .build()
        .unwrap()
        .into_router();
    Bench { app, engine, notes }
}

impl Bench {
    async fn run(&self, id: &str) -> Result<Value, BlokError> {
        self.run_with(id, json!({ "body": {} })).await
    }

    async fn run_with(&self, id: &str, request: Value) -> Result<Value, BlokError> {
        let options = CallOptions {
            run_id: Some(id.to_owned()),
            ..CallOptions::default()
        };
        self.engine.call_with_options(ROOT, request, options).await
    }

    async fn call(&self, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await;
        (status, serde_json::from_slice(&bytes.unwrap()).unwrap())
    }

    async fn view(&self, id: &str) -> Value {
        let uri = format!("/__blok/api/v1/runs/{id}");
        let (status, answer) = self.call("GET", &uri, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        answer
    }

    fn ran(&self) -> Vec<Value> {
        self.notes.lock().unwrap().clone()
    }
}

/// `path state` of every step, in the order answered.
fn states(answer: &Value) -> Vec<String> {
    let steps = answer["steps"].as_array().unwrap().iter();
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    steps
        .map(|s| format!("{} {}", text(&s["path"]), text(&s["state"])))
        .collect()
}

fn step<'a>(answer: &'a Value, path: &str) -> &'a Value {
    let mut steps = answer["steps"].as_array().unwrap().iter();
    let found = steps.find(|s| s["path"] == path);
    found.unwrap_or_else(|| panic!("no step {path} in {answer}"))
}

fn say(name: &str, v: &Value) -> Value {
    json!({ "name": name, "node": "t/say@1", "inputs": { "v": v } })
}

fn act(name: &str, v: &Value) -> Value {
    json!({ "name": name, "node": "t/act@1", "inputs": { "v": v } })
}

#[tokio::test]
async fn a_durable_run_shows_what_ran_what_did_not_and_every_output() {
    let skipped = {
        let mut step = act("left", &json!("left"));
        step["if"] = json!("${one.v} == 2");
        step
    };
    let mut fan = act("fan", &json!("${item}"));
    fan["each"] = json!("${list.v}");
    let bench = bench(&[(
        ROOT,
        json!([
            say("one", &json!(1)),
            say("list", &json!(["a", "b"])),
            skipped,
            { "conditions": [
                { "if": "${one.v} == 1", "steps": [act("yes", &json!("yes"))] },
                { "else": [act("no", &json!("no"))] }
            ] },
            fan,
        ]),
    )]);
    bench.run("r1").await.unwrap();
    assert_eq!(
        bench.ran(),
        [
            1.into(),
            json!(["a", "b"]),
            "yes".into(),
            "a".into(),
            "b".into()
        ]
    );

    let answer = bench.view("r1").await;
    assert_eq!(answer["run"]["status"], "completed");
    assert_eq!(answer["run"]["durable"], true);
    assert_eq!(answer["workflowFrom"], "run");
    assert_eq!(
        states(&answer),
        [
            "one succeeded",
            "list succeeded",
            "left not_run",
            "c3:yes succeeded",
            "c3:no not_run",
            "fan[0] succeeded",
            "fan[1] succeeded",
        ]
    );
    for (path, v) in [
        ("one", json!(1)),
        ("c3:yes", json!("yes")),
        ("fan[1]", json!("b")),
    ] {
        let output = json!({ "kept": true, "value": { "v": v } });
        assert_eq!(step(&answer, path)["output"], output, "{path}");
    }
    let left = step(&answer, "left");
    assert_eq!(left["output"], json!({ "kept": false }));
    assert_eq!(left["attempts"], 0);
    assert_eq!(left["startedAtMs"], Value::Null);
}

/// When a step ended, by when it began and how long it took.
fn ended(step: &Value) -> Option<f64> {
    Some(step["startedAtMs"].as_f64()? + step["durationMs"].as_f64()?)
}

#[tokio::test]
async fn a_waiting_run_is_not_a_failed_one_and_the_signal_is_its_waits_output() {
    let sub = "workflows/ask@1";
    let bench = bench(&[
        (
            ROOT,
            json!([
                act("before", &json!("before")),
                { "name": "ask", "node": sub, "inputs": {} },
                act("after", &json!("after")),
            ]),
        ),
        (
            sub,
            json!([
                { "name": "answer", "wait": { "event": "answered", "timeout": "1h" } },
                act("heard", &json!("${answer.payload.text}")),
            ]),
        ),
    ]);
    bench.run("r2").await.unwrap_err();
    let answer = bench.view("r2").await;
    assert_eq!(answer["run"]["status"], "waiting");
    assert_eq!(answer["run"]["endedAtMs"], Value::Null);
    assert_eq!(
        states(&answer),
        [
            "before succeeded",
            "ask waiting",
            "ask:answer waiting",
            "ask:heard not_run",
            "after not_run",
        ]
    );
    let wait = step(&answer, "ask:answer");
    assert_eq!(wait["event"], "answered");
    assert_eq!(wait["untilMs"], answer["run"]["waitingUntilMs"]);
    assert_eq!(wait["output"], json!({ "kept": false }));

    let signal = "/__blok/api/runs/r2/signals/answered";
    let (status, body) = bench.call("POST", signal, json!({ "text": "oi" })).await;
    assert!(status.is_success(), "{body}");
    let (status, body) = bench
        .call("POST", "/__blok/api/runs/r2/resume", json!({}))
        .await;
    assert!(status.is_success(), "{body}");
    assert_eq!(bench.ran(), ["before", "oi", "after"]);

    let answer = bench.view("r2").await;
    assert_eq!(answer["run"]["status"], "completed");
    assert_eq!(
        states(&answer),
        [
            "before succeeded",
            "ask succeeded",
            "ask:answer succeeded",
            "ask:heard succeeded",
            "after succeeded",
        ]
    );
    let heard = step(&answer, "ask:answer");
    assert_eq!(ended(heard), heard["output"]["value"]["at"].as_f64());
    let payload = &heard["output"]["value"]["payload"];
    assert_eq!(payload, &json!({ "text": "oi" }));
    // One start each: the replay after the signal read them back and did not run them again.
    assert_eq!(step(&answer, "before")["attempts"], 1);
}

#[tokio::test]
async fn a_failed_run_names_the_step_its_undos_and_the_steps_it_never_reached() {
    let mut pay = act("pay", &json!("pay"));
    pay["undo"] = json!([act("refund", &json!("refund"))]);
    let mut soft = act("soft", &json!("boom"));
    soft["catch"] = json!({ "as": "softly", "codes": ["refused"] });
    let bench = bench(&[(
        ROOT,
        json!([
            pay,
            soft,
            act("ship", &json!("boom")),
            act("tell", &json!("tell"))
        ]),
    )]);
    bench.run("r3").await.unwrap_err();
    assert_eq!(bench.ran(), ["pay", "boom", "boom", "refund"]);

    let answer = bench.view("r3").await;
    assert_eq!(answer["run"]["status"], "compensated");
    assert_eq!(answer["run"]["message"], "No.");
    assert_eq!(
        states(&answer),
        [
            "pay succeeded",
            "soft failed",
            "ship failed",
            "tell not_run",
            "undo:pay:refund succeeded",
        ]
    );
    assert_eq!(step(&answer, "pay")["undo"], "done");
    assert_eq!(step(&answer, "soft")["caught"], true);
    assert_eq!(step(&answer, "ship")["error"], "refused");
    assert_eq!(step(&answer, "undo:pay:refund")["kind"], "undo");
}

/// The engine names an undo by its step alone; a block around the step must not hide it (BLOK-519).
#[tokio::test]
async fn a_step_inside_a_block_says_its_own_undo() {
    let undone = |name: &str, undo: &str| {
        let mut step = act(name, &json!(name));
        step["undo"] = json!([act(&format!("back_{name}"), &json!(undo))]);
        step
    };
    let mut fan = undone("fan", "back");
    fan["each"] = json!("${list.v}");
    let sub = "workflows/sub@1";
    let bench = bench(&[
        (
            ROOT,
            json!([
                { "conditions": [
                    { "if": "${request.body.pix} == true", "steps": [undone("pay", "back")] },
                    { "else": [undone("pay", "boom")] }
                ] },
                { "transaction": "both", "steps": [undone("keep", "back")] },
                { "conditions": [{ "if": "${request.body.pix} != true", "steps": [{ "name": "call", "node": sub, "inputs": {} }] }] },
                say("list", &json!([1, 2])),
                fan,
                act("ship", &json!("boom"))
            ]),
        ),
        (
            sub,
            json!([{ "conditions": [{ "if": "${request.body.pix} != true", "steps": [undone("pay", "back")] }] }, say("done", &json!(1))]),
        ),
    ]);
    bench.run("blocks").await.unwrap_err();
    let answer = bench.view("blocks").await;
    let steps = answer["steps"].as_array().unwrap();
    let of = |step: &Value| {
        let text = |key: &str| step[key].as_str().unwrap_or("-").to_owned();
        format!("{} {} {}", text("path"), text("state"), text("undo"))
    };
    let shown: Vec<String> = steps
        .iter()
        .filter(|s| s["kind"] == "step")
        .map(of)
        .collect();
    assert_eq!(
        shown,
        [
            "c0:pay not_run -",
            "c0:pay succeeded failed",
            "t1:keep succeeded done",
            "c2:call succeeded -",
            "c2:call:c0:pay succeeded done",
            "c2:call:done succeeded -",
            "list succeeded -",
            "fan[0] succeeded done",
            "fan[1] succeeded done",
            "ship failed -",
        ]
    );
}

#[tokio::test]
async fn a_plain_run_shows_its_steps_and_says_that_no_value_was_kept() {
    let mut skipped = say("skipped", &json!(0));
    skipped["if"] = json!("${one.v} == 2");
    let bench = bench(&[(
        ROOT,
        json!([
            say("one", &json!(1)),
            skipped,
            say("two", &json!("boom")),
            say("three", &json!(3))
        ]),
    )]);
    bench.run("r4").await.unwrap_err();
    assert_eq!(bench.ran(), [json!(1), json!("boom")]);

    let answer = bench.view("r4").await;
    assert_eq!(answer["run"]["status"], "failed");
    assert_eq!(answer["run"]["durable"], false);
    assert_eq!(answer["workflowFrom"], "now");
    assert_eq!(
        states(&answer),
        [
            "one succeeded",
            "skipped not_run",
            "two failed",
            "three not_run"
        ]
    );
    for value in ["input", "output"] {
        assert_eq!(answer["run"][value], json!({ "kept": false }));
    }
    assert_eq!(step(&answer, "one")["output"], json!({ "kept": false }));
    assert_eq!(step(&answer, "two")["error"], "refused");
}

#[tokio::test]
async fn the_api_says_its_version_and_what_it_allows() {
    let bench = bench(&[(ROOT, json!([say("one", &json!(1))]))]);
    let (status, about) = bench.call("GET", "/__blok/api/v1", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(about["api"], 1);
    assert_eq!(about["blok"], env!("CARGO_PKG_VERSION"));
    assert_eq!(about["can"]["edit"], false);
    let (_, health) = bench.call("GET", "/__blok/health", json!({})).await;
    assert_eq!(health["version"], env!("CARGO_PKG_VERSION"));
    let (status, gone) = bench
        .call("GET", "/__blok/api/v1/runs/none", json!({}))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(gone["error"], "run_not_found");
}

#[tokio::test]
async fn steps_inside_blocks_are_found_under_the_engines_own_keys() {
    let bench = bench(&[(
        ROOT,
        json!([
            { "parallel": [
                act("p", &json!("p")),
                { "wait": { "for": "1h" } },
                { "transaction": "both", "steps": [act("t", &json!("t"))] },
                { "conditions": [{ "else": [act("c", &json!("c"))] }] },
            ] },
            act("end", &json!("end")),
        ]),
    )]);
    bench.run("r5").await.unwrap_err();
    assert_eq!(bench.ran().len(), 3);
    let answer = bench.view("r5").await;
    // Every one in its place, and none left over at the end under a key the walk did not know.
    let states = states(&answer);
    assert_eq!(states.len(), 5, "{states:?}");
    for (at, state) in ["succeeded", "waiting", "succeeded", "succeeded", "not_run"]
        .iter()
        .enumerate()
    {
        assert!(states[at].ends_with(state), "{states:?}");
    }
}

/// BLOK-525: two branches may name a step alike, and the journal knows them by one key.
#[tokio::test]
async fn a_branch_not_taken_did_not_run_though_its_steps_share_their_names() {
    let is = |turn: u32| format!("${{request.body.turn}} == {turn}");
    let inner = |v: &str| {
        json!({ "conditions": [
            { "if": is(9), "steps": [act("pay", &json!("no"))] },
            { "else": [act("pay", &json!(v))] }
        ] })
    };
    let outer = json!({ "conditions": [
        { "if": is(0), "steps": [inner("first")] },
        { "if": is(1), "steps": [inner("second")] },
        { "else": [act("only", &json!("last"))] }
    ] });
    let bench = bench(&[(ROOT, json!([outer]))]);
    let request = json!({ "body": { "turn": 1 } });
    bench.run_with("r1", request).await.unwrap();
    assert_eq!(*bench.notes.lock().unwrap(), ["second"]);
    let answer = bench.view("r1").await;
    let steps = answer["steps"].as_array().unwrap();
    assert_eq!(steps.len(), 5, "{answer}");
    let ran: Vec<&Value> = steps.iter().filter(|s| s["state"] != "not_run").collect();
    assert_eq!(ran.len(), 1, "{answer}");
    let at = "/steps/0/conditions/1/steps/0/conditions/1/else/0";
    assert_eq!(
        (&ran[0]["at"], &ran[0]["path"]),
        (&json!(at), &json!("c0:c0:pay"))
    );
    assert_eq!(ran[0]["output"]["value"]["v"], "second");
}

#[tokio::test]
async fn a_run_let_go_after_a_passing_error_is_retrying_not_failed() {
    let bench = bench(&[(
        ROOT,
        json!([act("a", &json!("a")), act("lost", &json!("lost"))]),
    )]);
    let err = bench.run("r6").await.unwrap_err();
    assert_eq!(err.code, "run_retrying");
    let answer = bench.view("r6").await;
    assert_eq!(answer["run"]["status"], "retrying");
    assert!(answer["run"]["retryAtMs"].is_u64(), "{answer}");
    assert_eq!(answer["run"]["endedAtMs"], Value::Null);
    assert_eq!(states(&answer), ["a succeeded", "lost failed"]);
}

#[tokio::test]
async fn a_kept_value_shows_what_each_step_was_given_and_never_a_secret() {
    let sub = "workflows/inner@1";
    let bench = bench_keeping(
        KeepValues::All,
        &[
            (
                ROOT,
                json!([
                    say("one", &json!("${request.body.name}")),
                    say("quiet", &json!("${request.body.password}")),
                    say("cookie", &json!("sid is ${request.cookies.sid}")),
                    { "name": "in", "node": sub, "inputs": { "n": 7 } },
                    say("end", &json!("boom")),
                ]),
            ),
            (sub, json!([say("seven", &json!("${request.body.n}"))])),
        ],
    );
    let request = json!({
        "body": { "name": "ana", "password": "hunter22" }, "cookies": { "sid": "sess-1234" }
    });
    bench.run_with("r7", request).await.unwrap_err();
    // The steps got the real ones.
    assert_eq!(
        bench.ran()[1..3],
        [json!("hunter22"), json!("sid is sess-1234")]
    );

    let answer = bench.view("r7").await;
    assert_eq!(answer["run"]["durable"], false);
    let given = |path: &str| step(&answer, path)["input"].clone();
    let value = |v: Value| json!({ "kept": true, "value": v });
    assert_eq!(given("one"), value(json!({ "v": "ana" })));
    assert_eq!(step(&answer, "one")["output"], value(json!({ "v": "ana" })));
    assert_eq!(given("quiet"), value(json!({ "v": "[REDACTED]" })));
    assert_eq!(given("cookie"), value(json!({ "v": "sid is [REDACTED]" })));
    assert_eq!(given("in"), value(json!({ "n": 7 })));
    assert_eq!(given("in:seven"), value(json!({ "v": 7 })));
    assert_eq!(step(&answer, "end")["message"], "No.");
    assert_eq!(answer["run"]["message"], "No.");
    let body = &answer["run"]["input"]["value"]["body"];
    assert_eq!(body, &json!({ "name": "ana", "password": "[REDACTED]" }));
    let text = answer.to_string();
    assert!(
        !text.contains("hunter22") && !text.contains("sess-1234"),
        "{text}"
    );
}

#[tokio::test]
async fn failures_keeps_the_values_of_the_failed_run_alone() {
    let steps = json!([say("one", &json!("${request.body.v}"))]);
    let bench = bench_keeping(KeepValues::Failures, &[(ROOT, steps)]);
    let request = |v: &str| json!({ "body": { "v": v } });
    bench.run_with("fine", request("ok")).await.unwrap();
    bench.run_with("bad", request("boom")).await.unwrap_err();
    let fine = bench.view("fine").await;
    assert_eq!(step(&fine, "one")["input"], json!({ "kept": false }));
    let bad = bench.view("bad").await;
    let kept = json!({ "kept": true, "value": { "v": "boom" } });
    assert_eq!(step(&bad, "one")["input"], kept);
}

/// `"onTimeout": "continue"` (BLOK-420): the wait passed, with no signal and no error.
#[tokio::test]
async fn a_wait_the_run_went_on_after_passed_and_says_its_time_ran_out() {
    let steps = json!([
        { "name": "answer", "wait": { "event": "answered", "timeout": "5ms", "onTimeout": "continue" } },
        { "name": "after", "node": "t/say@1", "inputs": { "v": "${answer.timedOut}" } },
    ]);
    let bench = bench(&[(ROOT, steps)]);
    bench.run("r9").await.unwrap_err();
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let (status, body) = bench
        .call("POST", "/__blok/api/runs/r9/resume", json!({}))
        .await;
    assert!(status.is_success(), "{body}");
    let answer = bench.view("r9").await;
    assert_eq!(states(&answer), ["answer succeeded", "after succeeded"]);
    let output = &step(&answer, "answer")["output"]["value"];
    assert_eq!(output["timedOut"], true, "{output}");
}

/// BLOK-448: every run goes past a step that is turned off, and says that is why it did not run.
#[tokio::test]
async fn a_step_turned_off_did_not_run() {
    let mut off = json!({ "name": "off", "node": "t/act@1", "inputs": { "v": "boom" } });
    off["off"] = json!(true);
    let steps = json!([say("one", &json!(1)), off, say("two", &json!("${prev.v}"))]);
    let bench = bench(&[(ROOT, steps)]);
    bench.run("r-off").await.unwrap();
    assert_eq!(bench.ran(), [json!(1), json!(1)]);

    let answer = bench.view("r-off").await;
    assert_eq!(
        states(&answer),
        ["one succeeded", "off not_run", "two succeeded"]
    );
    assert_eq!(step(&answer, "off")["off"], true);
    assert_eq!(step(&answer, "one")["off"], Value::Null);
    let uri = format!("/__blok/api/v1/workflows/{ROOT}");
    let (_, graph) = bench.call("GET", &uri, json!({})).await;
    assert_eq!(graph["entries"][1]["off"], true, "{graph}");
}
