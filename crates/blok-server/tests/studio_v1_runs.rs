//! `/__blok/api/v1/runs` and the older lists: a run that waits is no failure (BLOK-422), runs are
//! found by state, time and tag (BLOK-423), and many are compared, run again, exported and
//! deleted (BLOK-435).
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use blok_domain::{BlokError, JsonSchema, NodeContract, Principal, Workflow};
use blok_engine::{
    CallOptions, Engine, EngineBuilder, KeepValues, NodeContext, NodeHandler, RunJournal,
    StudioMetadataStore, TraceStore,
};
use blok_http::{Authenticator, HttpRequest};
use blok_server::{BlokServerBuilder, ServerConfig};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};
use tower::ServiceExt;

struct Operator;

#[async_trait]
impl Authenticator for Operator {
    async fn authenticate(&self, _req: &HttpRequest) -> Option<Principal> {
        Some(Principal {
            subject: "ops_1".to_owned(),
            tenant_id: None,
            roles: vec![],
            scopes: vec!["blok:studio".to_owned()],
            claims: BTreeMap::new(),
        })
    }
}

/// Refuses `v: "bad"` while it is down.
struct Act {
    contract: NodeContract,
    down: Arc<AtomicBool>,
}

#[async_trait]
impl NodeHandler for Act {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        if input["v"] == "bad" && self.down.load(Ordering::SeqCst) {
            let refused = BlokError::business("refused", "No, \"bad\".", "t/act@1");
            return Err(refused.with_retryable(false));
        }
        Ok(input)
    }
}

struct Bench {
    app: Router,
    engine: Arc<Engine>,
    down: Arc<AtomicBool>,
}

fn act(id: &str, effects: &[&str], down: &Arc<AtomicBool>) -> Arc<dyn NodeHandler> {
    let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
    contract.effects = effects.iter().map(|e| (*e).to_owned()).collect();
    contract.errors = vec!["refused".to_owned()];
    let down = Arc::clone(down);
    Arc::new(Act { contract, down })
}

fn bench() -> Bench {
    let store = Arc::new(MemoryStore::new());
    let down = Arc::new(AtomicBool::new(true));
    let tags = json!({ "order": "${request.body.order}", "secret": "${request.body.secret}" });
    let step = |name: &str, node: &str| json!({ "name": name, "node": node, "inputs": { "v": "${request.body.v}" } });
    let workflows = [
        // Has a journal, for its effect.
        (
            "workflows/pay@1",
            json!([step("pay", "t/act@1"), step("say", "t/say@1")]),
        ),
        ("workflows/read@1", json!([step("say", "t/say@1")])),
        (
            "workflows/ask@1",
            json!([step("pay", "t/act@1"), { "name": "answer", "wait": { "event": "go" } }]),
        ),
    ];
    let start = json!([{ "name": "child", "node": "run/start@1", "inputs": {
        "workflow": "workflows/pay@1", "input": { "v": 2, "order": "${request.body.order}" }, "wait": true } }]);
    let workflows = workflows.into_iter().chain([("workflows/starts@1", start)]);
    let parsed: Vec<(String, Workflow)> = workflows
        .map(|(id, steps)| {
            let mut wf = json!({ "name": id, "tags": tags, "steps": steps });
            if id == "workflows/read@1" {
                wf["trigger"] = json!({ "cron": { "schedule": "* * * * *" } });
            }
            (id.to_owned(), serde_json::from_value(wf).unwrap())
        })
        .collect();
    let mut builder = EngineBuilder::new()
        .keep_values(KeepValues::All)
        .redact_keys(["secret"])
        .node(act("t/say@1", &[], &down))
        .node(act("t/act@1", &["email"], &down))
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
        .metadata_store(Arc::clone(&store) as Arc<dyn StudioMetadataStore>)
        .config(ServerConfig {
            studio_require_auth: true,
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        })
        .authenticator(Arc::new(Operator))
        .build()
        .unwrap()
        .into_router();
    Bench { app, engine, down }
}

impl Bench {
    async fn run(&self, id: &str, workflow: &str, body: Value) {
        self.start("http", id, workflow, body).await;
    }

    async fn start(&self, by: &'static str, id: &str, workflow: &str, body: Value) {
        let options = CallOptions {
            run_id: Some(id.to_owned()),
            started_by: Some(by),
            ..CallOptions::default()
        };
        let request = json!({ "body": body });
        let _ = self
            .engine
            .call_with_options(workflow, request, options)
            .await;
        // A list goes by the millisecond each started.
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    async fn raw(&self, method: &str, path: &str, body: Value) -> (u16, String, String) {
        let req = Request::builder()
            .method(method)
            .uri(format!("/__blok{path}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status().as_u16();
        let kind = res.headers()["content-type"].to_str().unwrap().to_owned();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, kind, String::from_utf8(bytes.to_vec()).unwrap())
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        let (status, _, text) = self.raw("GET", path, json!({})).await;
        (status, serde_json::from_str(&text).unwrap())
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let (status, _, text) = self.raw("POST", path, body).await;
        (status, serde_json::from_str(&text).unwrap())
    }

    async fn ids(&self, query: &str) -> Vec<String> {
        let (status, page) = self.get(&format!("/api/v1/runs{query}")).await;
        assert_eq!(status, 200, "{page}");
        let runs = page["runs"].as_array().unwrap().iter();
        runs.map(|run| run["id"].as_str().unwrap().to_owned())
            .collect()
    }
}

/// Newest first: `w1` waits, `r1` ran without a journal, `p2` failed, `p1` passed.
async fn filled() -> Bench {
    let bench = bench();
    bench
        .run(
            "p1",
            "workflows/pay@1",
            json!({ "v": 1, "order": 41, "secret": "s3cret" }),
        )
        .await;
    bench
        .run(
            "p2",
            "workflows/pay@1",
            json!({ "v": "bad", "order": "=42" }),
        )
        .await;
    bench.run("r1", "workflows/read@1", json!({ "v": 1 })).await;
    bench
        .run("w1", "workflows/ask@1", json!({ "v": 1, "order": 41 }))
        .await;
    bench
}

#[tokio::test]
async fn a_waiting_run_is_no_failure_anywhere() {
    let bench = filled().await;
    let (_, list) = bench.get("/api/runs").await;
    let brief: Vec<Value> = list["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| json!([run["runId"], run["status"], run["ok"], run["errorCode"]]))
        .collect();
    assert_eq!(
        json!(brief),
        json!([
            ["w1", "waiting", null, null],
            ["r1", "completed", true, null],
            ["p2", "failed", false, "refused"],
            ["p1", "completed", true, null]
        ])
    );
    let (_, failed) = bench.get("/api/runs?ok=false").await;
    assert_eq!(failed["runs"].as_array().unwrap().len(), 1);
    // The Studio of today sends filters of its own; the API refuses what it does not know.
    let (status, loose) = bench.get("/runs?limit=2&env=dev&offset=0").await;
    assert_eq!((status, loose["runs"].as_array().unwrap().len()), (200, 2));
    let (status, _) = bench.get("/api/runs?env=dev").await;
    assert_eq!(status, 400);

    let (_, metrics) = bench.get("/metrics").await;
    let counts = ["totalRuns", "succeeded", "failed", "waiting", "open"].map(|n| &metrics[n]);
    assert_eq!(json!(counts), json!([4, 2, 1, 1, 1]));
    let (_, counts) = bench.get("/api/v1/runs/count").await;
    let by = json!({ "completed": 2, "failed": 1, "waiting": 1 });
    assert_eq!(counts, json!({ "total": 4, "byStatus": by }));
    let (_, spans) = bench.get("/api/v1/runs/w1").await;
    assert_eq!(spans["run"]["status"], "waiting");
}

#[tokio::test]
async fn the_runs_of_a_schedule_are_joined() {
    let bench = filled().await;
    let (_, none) = bench.get("/api/v1/runs/schedules").await;
    assert_eq!(none, json!({ "schedules": [] }));
    let read = "workflows/read@1";
    bench.start("cron", "c1", read, json!({ "v": 1 })).await;
    let (_, one) = bench.get("/api/v1/runs/schedules").await;
    let said = |of: &Value| {
        let of = &of["schedules"][0];
        json!([of["run"]["id"], of["window"], of["times"], of["failed"]])
    };
    assert_eq!(said(&one), json!(["c1", "day", 1, 0]));
    assert_eq!(one["schedules"][0]["run"]["path"][0]["path"], "say");
    bench.start("cron", "c2", read, json!({ "v": "bad" })).await;
    bench.start("cron", "c3", read, json!({ "v": 1 })).await;
    let (_, more) = bench.get("/api/v1/runs/schedules?dayMs=0").await;
    assert_eq!(said(&more), json!(["c3", "hour", 3, 1]));
    assert_eq!(bench.get("/api/v1/runs/schedules?day=0").await.0, 400);

    // The list beside it leaves them out, and nothing else.
    let others = ["w1", "r1", "p2", "p1"];
    assert_eq!(bench.ids("?startedBy=!cron").await, others);
    assert_eq!(bench.ids("?startedBy=cron").await, ["c3", "c2", "c1"]);
    let (status, _) = bench.get("/api/v1/runs?startedBy=!clock").await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn runs_are_found_page_by_page() {
    let bench = filled().await;
    assert_eq!(bench.ids("").await, ["w1", "r1", "p2", "p1"]);
    assert_eq!(bench.ids("?tag=order:41").await, ["w1", "p1"]);
    assert_eq!(
        bench.ids("?tag=order:41&status=completed,failed").await,
        ["p1"]
    );
    assert_eq!(bench.ids("?q=41").await, ["w1", "p1"]);
    assert_eq!(bench.ids("?q=p2").await, ["p2"]);
    assert_eq!(bench.ids("?workflow=workflows/read@1").await, ["r1"]);
    assert_eq!(bench.ids("?errorCode=refused").await, ["p2"]);
    assert_eq!(bench.ids("?startedBy=cron").await, Vec::<String>::new());
    let (_, first) = bench.get("/api/v1/runs?limit=3").await;
    let next = first["next"].as_str().unwrap();
    assert_eq!(bench.ids(&format!("?limit=3&after={next}")).await, ["p1"]);

    let (_, page) = bench.get("/api/v1/runs?include=path&tag=order:41").await;
    let run = &page["runs"][0];
    assert_eq!(
        run["path"],
        json!([
        { "path": "pay", "state": "succeeded", "kind": "step" }, { "path": "answer", "state": "waiting", "kind": "wait" }])
    );
    assert_eq!(
        (&run["number"], &run["startedBy"]),
        (&json!(1), &json!("http"))
    );
    // The name the project hides keeps no tag.
    assert_eq!(page["runs"][1]["tags"], json!({ "order": "41" }));
    assert_eq!(page["next"], Value::Null);

    for wrong in [
        "statu=failed",
        "status=broken",
        "limit=many",
        "after=x",
        "tag=order",
        "include=steps",
        "startedBy=magic",
        "sinceMs=today",
    ] {
        let (status, answer) = bench.get(&format!("/api/v1/runs?{wrong}")).await;
        assert_eq!(
            (status, &answer["error"]),
            (400, &json!("invalid_request")),
            "{wrong}"
        );
    }
}

#[tokio::test]
async fn two_runs_part_where_one_failed() {
    let bench = filled().await;
    let (status, answer) = bench.get("/api/v1/runs/compare?a=p1&b=p2").await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(answer["partsAt"], "pay");
    assert_eq!(
        (&answer["sameWorkflow"], &answer["sameVersion"]),
        (&json!(true), &json!(true))
    );
    let both = |n: usize| {
        [
            &answer["steps"][n]["a"]["state"],
            &answer["steps"][n]["b"]["state"],
        ]
    };
    assert_eq!(both(0), ["succeeded", "failed"]);
    let (_, same) = bench.get("/api/v1/runs/compare?a=p1&b=p1").await;
    assert_eq!(
        (&same["partsAt"], &same["steps"][0]["sameOutput"]),
        (&Value::Null, &json!(true))
    );
    let (status, _) = bench.get("/api/v1/runs/compare?a=p1&b=gone").await;
    assert_eq!(status, 404);
    let (status, _) = bench.get("/api/v1/runs/compare?a=p1").await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn many_run_again_and_say_how_they_went() {
    let bench = filled().await;
    bench
        .run("p3", "workflows/pay@1", json!({ "v": "bad", "order": 43 }))
        .await;
    let ask = json!({ "filter": { "status": ["failed"] } });
    let (status, answer) = bench.post("/api/v1/runs/rerun", ask.clone()).await;
    assert_eq!(status, 202, "{answer}");
    assert_eq!(answer["started"].as_array().unwrap().len(), 2);
    let batch = answer["batch"].as_str().unwrap().to_owned();
    let mut went = Value::Null;
    for _ in 0..300 {
        went = bench.get(&format!("/api/v1/runs/rerun/{batch}")).await.1;
        if went["open"] == 0 && went["total"] == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        (&went["failed"], &went["passed"]),
        (&json!(2), &json!(0)),
        "{went}"
    );
    assert_eq!(went["runs"][0]["startedBy"], "rerun");
    assert_eq!(went["runs"][0]["subject"], "ops_1");
    // The tag of the request that ran them is no tag of the workflow's: both are kept.
    assert_eq!(bench.ids("?tag=order:43").await.len(), 2);

    // The same runs once more: they ran again already.
    let ask = json!({ "runs": ["p2", "p3", "w1", "gone"] });
    let (_, again) = bench.post("/api/v1/runs/rerun", ask).await;
    assert_eq!(again["started"], json!([]));
    assert_eq!(again["alreadyStarted"].as_array().unwrap().len(), 2);
    assert_eq!(again["skipped"].as_array().unwrap().len(), 2);
    let (status, _) = bench.get("/api/v1/runs/rerun/batch_none").await;
    assert_eq!(status, 404);
    for wrong in [
        json!({}),
        json!({ "filter": {} }),
        json!({ "filter": { "workflow": "x" } }),
        json!({ "filter": { "statu": ["failed"] } }),
    ] {
        let (status, _) = bench.post("/api/v1/runs/rerun", wrong.clone()).await;
        assert_eq!(status, 400, "{wrong}");
    }
    bench.down.store(false, Ordering::SeqCst);
}

#[tokio::test]
async fn an_export_has_every_run_and_no_formula() {
    let bench = filled().await;
    let (status, kind, csv) = bench
        .raw("GET", "/api/v1/runs/export?limit=1", json!({}))
        .await;
    assert_eq!((status, kind.as_str()), (200, "text/csv; charset=utf-8"));
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 5, "{csv}");
    assert!(lines[0].starts_with("number,id,workflow,status,"));
    assert!(lines[3].contains(",p2,workflows/pay@1,failed,") && lines[3].ends_with(",order==42"));
    assert!(!csv.contains("s3cret"));
    let path = "/api/v1/runs/export?format=ndjson&status=failed";
    let (_, _, lines) = bench.raw("GET", path, json!({})).await;
    let run: Value = serde_json::from_str(lines.trim()).unwrap();
    assert_eq!(
        (&run["id"], &run["tags"]["order"]),
        (&json!("p2"), &json!("=42"))
    );
}

#[tokio::test]
async fn a_deletion_is_recorded_and_spares_open_runs() {
    let bench = filled().await;
    let all = json!({ "filter": { "tags": { "order": "41" } }, "reason": "test data" });
    let (_, dry) = bench
        .post(
            "/api/v1/runs/delete",
            json!({
        "filter": all["filter"], "dryRun": true }),
        )
        .await;
    assert_eq!(dry, json!({ "wouldDelete": 1, "open": 1 }));
    let (status, no_reason) = bench
        .post("/api/v1/runs/delete", json!({ "runs": ["p1"] }))
        .await;
    assert_eq!(status, 400, "{no_reason}");
    assert_eq!(bench.ids("").await.len(), 4);

    let (status, answer) = bench.post("/api/v1/runs/delete", all).await;
    assert_eq!((status, &answer["deleted"]), (200, &json!(1)), "{answer}");
    // The deletions are listed by the millisecond.
    tokio::time::sleep(Duration::from_millis(2)).await;
    let named = json!({ "runs": ["r1", "w1", "gone"], "reason": "mine" });
    let (_, answer) = bench.post("/api/v1/runs/delete", named).await;
    assert_eq!(answer["deleted"], 1);
    assert_eq!(answer["kept"], json!({ "not_ended": 1, "not_found": 1 }));
    assert_eq!(bench.ids("").await, ["w1", "p2"]);
    let (status, _) = bench.get("/api/v1/runs/p1").await;
    assert_eq!(status, 404);

    let (_, notes) = bench.get("/api/v1/runs/deletions").await;
    let last = &notes["deletions"][0];
    assert_eq!(
        (&last["by"], &last["reason"]),
        (&json!("ops_1"), &json!("mine"))
    );
    assert_eq!((&last["deleted"], &last["done"]), (&json!(1), &json!(true)));
    assert_eq!(notes["deletions"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_child_and_a_run_that_goes_on_keep_what_they_are_about() {
    let bench = filled().await;
    let (_, before) = bench.get("/api/v1/runs?q=w1").await;
    let said = json!({ "ok": true });
    let (status, _) = bench.post("/api/runs/w1/signals/go", said).await;
    assert!(status < 300);
    bench.post("/api/runs/w1/resume", json!({})).await;
    let mut after = Value::Null;
    for _ in 0..300 {
        after = bench.get("/api/v1/runs?q=w1").await.1;
        if after["runs"][0]["status"] == "completed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    for name in ["id", "number", "startedBy", "tags", "startedAtMs"] {
        assert_eq!(after["runs"][0][name], before["runs"][0][name], "{name}");
    }
    assert_eq!(after["runs"][0]["status"], "completed", "{after}");

    let order = json!({ "order": 77 });
    bench.run("s1", "workflows/starts@1", order).await;
    // As a worker would: its tags are read when it first runs.
    bench.post("/api/runs/s1:child/resume", json!({})).await;
    let mut found = Value::Null;
    for _ in 0..300 {
        let query = "/api/v1/runs?tag=order:77&startedBy=run";
        found = bench.get(query).await.1;
        if found["runs"] != json!([]) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let child = &found["runs"][0];
    assert_eq!(child["parentRunId"], "s1", "{found}");
    assert_eq!(child["workflow"], "workflows/pay@1");
    assert_eq!(bench.ids("?tag=order:77").await.len(), 2);
}
