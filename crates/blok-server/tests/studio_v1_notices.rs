//! `GET /__blok/api/v1/search` and `/notices` (BLOK-440): one search over what the app has, and
//! what needs a look now, each notice gone with its problem and read by each person apart.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract, Principal, Workflow};
use blok_engine::releases::{ReleaseAbout, Releases};
use blok_engine::{
    CallOptions, Clock, DeadReason, DispatchItem, DispatchStore, Engine, EngineBuilder, FixedClock,
    NodeContext, NodeHandler, RunJournal, SqlGateway, StudioMetadataStore, TraceStore,
};
use blok_http::{Authenticator, HttpRequest};
use blok_server::studio_api::edge::EdgeStatus;
use blok_server::{BlokServerBuilder, ServerConfig};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};
use tower::ServiceExt;

const NOON: u64 = 1_772_463_600_000;
const ROOT: &str = "workflows/orders/pay@1";
const RUNS: &str = "/__blok/api/runs";

/// Each token is a person who may use Studio.
struct People;

#[async_trait]
impl Authenticator for People {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let token = req.headers.get("authorization")?.first()?;
        Some(Principal {
            subject: token.strip_prefix("Bearer ")?.to_owned(),
            tenant_id: None,
            roles: vec![],
            scopes: vec!["blok:studio".to_owned()],
            claims: BTreeMap::new(),
        })
    }
}

/// A node that has an effect; `v: "boom"` is refused.
struct Act(NodeContract);

#[async_trait]
impl NodeHandler for Act {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        if input["v"] == "boom" {
            let conflict = ErrorCategory::Conflict;
            return Err(BlokError::new("refused", "No.", "bank/act@1", conflict));
        }
        Ok(input)
    }
}

fn act_node() -> Arc<dyn NodeHandler> {
    let shape = || {
        let v = BTreeMap::from([("v".to_owned(), JsonSchema::default())]);
        JsonSchema::object(v, vec!["v".to_owned()]).closed()
    };
    let mut contract = NodeContract::new("bank/act@1", shape(), shape());
    contract.effects = vec!["db".to_owned()];
    contract.errors = vec!["refused".to_owned()];
    Arc::new(Act(contract))
}

struct OldCertificate;

#[async_trait]
impl EdgeStatus for OldCertificate {
    async fn status(&self) -> Value {
        json!({ "certificates": [
            { "hosts": ["shop.example.com"], "notAfter": "2026-03-07T00:00:00Z", "daysLeft": 5, "expiresSoon": true },
            { "hosts": ["www.example.com"], "notAfter": "2026-06-07T00:00:00Z", "daysLeft": 90, "expiresSoon": false }
        ] })
    }
}

struct Bench {
    app: Router,
    engine: Arc<Engine>,
    store: Arc<SqlStore>,
    clock: Arc<FixedClock>,
}

/// Charging, then a step that fails; the charge's undo fails too, so its run ends stuck.
fn workflows() -> Vec<(String, Workflow)> {
    let act =
        |name: &str, v: &str| json!({ "name": name, "node": "bank/act@1", "inputs": { "v": v } });
    let mut charge = act("charge-card", "ok");
    charge["undo"] = json!([act("give-back", "boom")]);
    let pay = json!({
        "name": "orders/pay", "description": "Charges a card.",
        "trigger": { "http": { "method": "POST", "path": "/checkout", "errors": { "refused": 409 } } },
        "tags": { "order": "${request.body.order}" },
        "steps": [charge, act("ship", "boom")]
    });
    let quiet = json!({ "name": "orders/list", "steps": [act("find", "ok")] });
    [(ROOT, pay), ("workflows/orders/list@1", quiet)]
        .into_iter()
        .map(|(id, wf)| (id.to_owned(), serde_json::from_value(wf).unwrap()))
        .collect()
}

async fn bench() -> Bench {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let clock = Arc::new(FixedClock::new(NOON));
    let mut builder = EngineBuilder::new()
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .node(act_node())
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>);
    for (id, workflow) in workflows() {
        builder = builder.workflow(&id, workflow);
    }
    let (engine, shapes) = builder.build().unwrap();
    let engine = Arc::new(engine);
    let releases = Releases::new(Arc::clone(&store) as Arc<dyn SqlGateway>);
    let app = BlokServerBuilder::new(Arc::clone(&engine), workflows(), shapes)
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .metadata_store(Arc::clone(&store) as Arc<dyn StudioMetadataStore>)
        .dispatch_store(Arc::clone(&store) as Arc<dyn DispatchStore>)
        .releases(Arc::new(releases))
        .edge_status(Arc::new(OldCertificate))
        .config(ServerConfig {
            studio_require_auth: true,
            enforce_runtime_readiness: false,
            ..ServerConfig::default()
        })
        .authenticator(Arc::new(People))
        .build()
        .unwrap()
        .into_router();
    Bench {
        app,
        engine,
        store,
        clock,
    }
}

impl Bench {
    async fn call(&self, who: &str, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {who}"))
            .body(Body::from(body.to_string()))
            .unwrap();
        let answer = self.app.clone().oneshot(request).await.unwrap();
        let status = answer.status();
        let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
        (status, serde_json::from_slice(&bytes.unwrap()).unwrap())
    }

    async fn search(&self, ask: &str) -> Value {
        let uri = format!("/__blok/api/v1/search?{ask}");
        let (status, body) = self.call("ana", "GET", &uri, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn notices(&self, who: &str) -> Value {
        let uri = "/__blok/api/v1/notices";
        let (status, body) = self.call(who, "GET", uri, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn read(&self, who: &str, body: Value) -> Value {
        let uri = "/__blok/api/v1/notices/read";
        let (status, body) = self.call(who, "POST", uri, body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    async fn stuck(&self, id: &str) {
        let options = CallOptions {
            run_id: Some(id.to_owned()),
            ..CallOptions::default()
        };
        let request = json!({ "body": { "order": "1042" } });
        let ran = self.engine.call_with_options(ROOT, request, options).await;
        ran.unwrap_err();
    }

    async fn dead(&self, id: &str) {
        let item = DispatchItem {
            id: id.to_owned(),
            queue: "emails".to_owned(),
            created_at_ms: NOON,
            ..DispatchItem::default()
        };
        self.store.enqueue(&item).await.unwrap();
        let claimed = self.store.claim_ranked("emails", "w1", 1_000, NOON).await;
        claimed.unwrap();
        let (why, error) = (DeadReason::AttemptsExhausted, json!({ "code": "down" }));
        let dead = self.store.dead_letter(id, "w1", why, &error, NOON).await;
        assert!(dead.unwrap());
    }

    async fn release(&self, by: &str) {
        let about = ReleaseAbout {
            by: Some(by.to_owned()),
            blok: Some(by.to_owned()),
            ..ReleaseAbout::default()
        };
        let releases = Releases::new(Arc::clone(&self.store) as Arc<dyn SqlGateway>);
        let now = i64::try_from(NOON).unwrap();
        releases.record(&about, &[], now).await.unwrap().unwrap();
    }
}

fn hits(found: &Value, kind: &str, key: &str) -> Vec<String> {
    let hits = found[kind]["hits"].as_array().unwrap().iter();
    hits.map(|hit| hit[key].as_str().unwrap().to_owned())
        .collect()
}

fn ids(notices: &Value, kind: &str) -> Vec<String> {
    let all = notices["notices"].as_array().unwrap().iter();
    let of = all.filter(|notice| notice["kind"] == kind);
    of.map(|notice| notice["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn one_search_finds_everything_the_app_has() {
    let bench = bench().await;
    bench.stuck("run-1").await;

    // A workflow by its name, its address or what it does.
    for q in ["pay", "/checkout", "charges"] {
        let found = bench.search(&format!("q={q}")).await;
        assert_eq!(hits(&found, "workflows", "id"), [ROOT], "{q}");
    }
    // A block by its name, undos included, with where it is.
    let found = bench.search("q=give-back").await;
    let block = &found["blocks"]["hits"][0];
    assert_eq!(
        (&block["workflow"], &block["at"], &block["node"]),
        (
            &json!(ROOT),
            &json!("/steps/0/undo/0"),
            &json!("bank/act@1")
        )
    );
    assert_eq!(found["workflows"]["total"], 0);
    // A node BLOK comes with, a run by a tag, and by its id.
    let found = bench.search("q=uuid&in=nodes").await;
    assert_eq!(hits(&found, "nodes", "id")[0], "id/uuid@1");
    assert!(found.get("runs").is_none());
    for q in ["1042", "run-1"] {
        let found = bench.search(&format!("q={q}")).await;
        assert_eq!(hits(&found, "runs", "id"), ["run-1"], "{q}");
    }
    // A page of one says how many there are.
    let found = bench.search("q=act&in=blocks&limit=1").await;
    assert_eq!(found["blocks"]["hits"].as_array().unwrap().len(), 1);
    assert_eq!(found["blocks"]["total"], 4);
    let (status, _) = bench
        .call("ana", "GET", "/__blok/api/v1/search?in=users", json!({}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn an_action_shows_only_to_who_may_do_it() {
    let bench = bench().await;
    let found = bench.search("").await;
    let actions = hits(&found, "actions", "id");
    // This server has no project folder to write in, and no tests to run.
    assert_eq!(actions, ["runs.failed", "runs.stuck", "workflow.pause"]);
    assert_eq!(found["workflows"]["total"], 0, "nothing was typed");
    let found = bench.search("q=new").await;
    assert_eq!(found["actions"]["total"], 0);
}

#[tokio::test]
async fn a_notice_is_gone_with_its_problem() {
    let bench = bench().await;
    let quiet = bench.notices("ana").await;
    assert_eq!(quiet["failed"], json!([]), "{quiet:#}");
    assert_eq!(quiet["notices"][0]["kind"], "certificate");
    assert_eq!(quiet["notices"].as_array().unwrap().len(), 1, "{quiet:#}");

    bench.stuck("run-1").await;
    bench.dead("job-1").await;
    bench.release("Ana").await;
    let first = ids(&bench.notices("ana").await, "release");
    assert_eq!(first, Vec::<String>::new(), "the first one is no news");
    bench.release("Bia").await;
    let now = bench.notices("ana").await;
    let kinds: Vec<&Value> = now["notices"].as_array().unwrap().iter().collect();
    let kinds: Vec<_> = kinds.iter().map(|n| n["kind"].as_str().unwrap()).collect();
    // Problems first, news last.
    assert_eq!(&kinds[2..], ["certificate", "release"], "{now:#}");
    let stuck = &now["notices"].as_array().unwrap()[..2];
    let stuck = stuck.iter().find(|n| n["kind"] == "run_stuck").unwrap();
    assert_eq!(stuck["to"], json!({ "run": "run-1", "workflow": ROOT }));
    assert_eq!(ids(&now, "release"), ["release:2"]);
    assert_eq!(now["unread"], 4);

    // Somebody gives the run up and puts the message back: both notices go.
    let abandon = format!("{RUNS}/run-1/abandon");
    let (status, body) = bench
        .call("ana", "POST", &abandon, json!({ "reason": "paid by hand" }))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(bench.store.redrive("job-1", NOON).await.unwrap());
    let now = bench.notices("ana").await;
    assert_eq!(now["notices"].as_array().unwrap().len(), 2, "{now:#}");
}

#[tokio::test]
async fn each_person_reads_for_themselves() {
    let bench = bench().await;
    bench.stuck("run-1").await;
    assert_eq!(bench.read("ana", json!({})).await["marked"], 2);
    assert_eq!(bench.notices("ana").await["unread"], 0);
    assert_eq!(bench.notices("bia").await["unread"], 2);

    // One more stuck run of the same workflow is one notice that counts two, and it is new.
    bench.clock.advance_ms(1_000);
    bench.stuck("run-2").await;
    let now = bench.notices("ana").await;
    assert_eq!(now["unread"], 1, "{now:#}");
    let stuck = ids(&now, "run_stuck");
    assert_eq!(stuck.len(), 1);
    assert_eq!(now["notices"][0]["count"], 2);

    bench.read("bia", json!({ "ids": stuck })).await;
    assert_eq!(bench.notices("bia").await["unread"], 1);
    let back = json!({ "ids": stuck, "read": false });
    bench.read("bia", back).await;
    assert_eq!(bench.notices("bia").await["unread"], 2);
    // A notice nobody has leaves no mark.
    let none = bench.read("bia", json!({ "ids": ["made-up"] })).await;
    assert_eq!(none["marked"], 0);
}
