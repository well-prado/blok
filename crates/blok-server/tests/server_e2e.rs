//! End-to-end Composition Root & Modular Studio API integration tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_domain::{
    BlokError, Entry, HostOs, HttpMethod, HttpTrigger, JsonSchema, NodeContract, OrderedInputs,
    ProjectRuntimeConfig, RUNTIME_GO, RUNTIME_WASI, Step, Trigger, Workflow,
};
use blok_engine::{
    EngineBuilder, FakeBinaryProbe, HostBinaryProbe, NodeContext, NodeHandler, StudioMetadataStore,
    TraceRun, TraceStore,
};
use blok_server::BlokServerBuilder;
use blok_server::studio_api::screens::Screens;
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};
use tower::ServiceExt;

struct PingNode(NodeContract);

#[async_trait]
impl NodeHandler for PingNode {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "pong": true }))
    }
}

fn ping_workflow() -> Workflow {
    Workflow {
        input: None,
        schema: None,
        name: "Ping".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: Some(Trigger {
            http: Some(HttpTrigger {
                form: None,
                aliases: vec![],
                lines: None,
                frames: None,
                max_body_bytes: None,
                require_body: false,
                from_any_site: false,
                error_body: None,
                live: None,
                stream: None,
                refused: None,
                cors: None,
                named_limit: false,
                query: None,
                body: None,
                idempotency: None,
                rate_limit: None,
                method: HttpMethod::Get,
                path: "/ping".to_owned(),
                accept: None,
                status: None,
                errors: BTreeMap::new(),
                signature: None,
                auth: None,
            }),
            ..Trigger::default()
        }),
        steps: vec![Entry::Step(Step {
            name: "p".to_owned(),
            node: "demo/ping@1".to_owned(),
            inputs: OrderedInputs::new(),
            connect: BTreeMap::new(),
            sealed: BTreeMap::new(),
            stream: None,
            condition: None,
            each: None,
            concurrency: None,
            until: None,
            retries: None,
            deadline: None,
            off: false,
            never_store: false,
            on_error: None,
            catch: None,
            undo: None,
            output: None,
        })],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    }
}

#[tokio::test]
async fn blok_server_enforces_runtime_readiness_and_serves_http_health_and_studio_api() {
    let mut out = BTreeMap::new();
    out.insert("pong".to_owned(), JsonSchema::kind("boolean"));
    let contract = NodeContract::new(
        "demo/ping@1",
        JsonSchema::object(BTreeMap::new(), vec![]),
        JsonSchema::object(out, vec!["pong".to_owned()]).closed(),
    );
    let store = Arc::new(MemoryStore::new());
    let wf = ping_workflow();
    let (engine, shapes) = EngineBuilder::new()
        .node(Arc::new(PingNode(contract.clone())))
        .workflow("workflows/ping@1", wf.clone())
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .build()
        .unwrap();
    let engine = Arc::new(engine);

    // 1. Fail-closed if project enables Go runtime on a host without `go` installed
    let missing_go_probe =
        Arc::new(FakeBinaryProbe::new(HostOs::Linux)) as Arc<dyn HostBinaryProbe>;
    let go_project = ProjectRuntimeConfig::default()
        .with_default_runtime(RUNTIME_WASI)
        .with_default_runtime(RUNTIME_GO);
    let boot_err = BlokServerBuilder::new(
        Arc::clone(&engine),
        vec![("workflows/ping@1".to_owned(), wf.clone())],
        shapes.clone(),
    )
    .project_runtimes(go_project)
    .binary_probe(missing_go_probe)
    .build()
    .unwrap_err();
    assert_eq!(boot_err.code, "missing_host_runtime");
    assert!(boot_err.message.contains("golang-go"));

    // 2. When host has Go 1.23 installed, server boots cleanly and serves HTTP + Studio API
    let ready_probe = Arc::new(
        FakeBinaryProbe::new(HostOs::MacOs).with_binary("go", "go version go1.23.4 darwin/arm64"),
    ) as Arc<dyn HostBinaryProbe>;
    store
        .save_run(&TraceRun {
            run_id: "r1".to_owned(),
            workflow_id: "workflows/ping@1".to_owned(),
            ok: true,
            error_code: None,
            duration_ms: 1.5,
            started_at_ms: 5_000,
            trace_id: None,
            parent_span_id: None,
            facts: blok_engine::RunFacts::default(),
        })
        .await
        .unwrap();

    let studio_dist = std::env::temp_dir().join(format!("blok-studio-dist-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&studio_dist);
    std::fs::create_dir_all(studio_dist.join("assets")).unwrap();
    std::fs::write(
        studio_dist.join("index.html"),
        "<!doctype html><div id=\"studio\">Blok Studio</div>",
    )
    .unwrap();
    std::fs::write(studio_dist.join("assets/app.js"), "console.log('studio');").unwrap();

    let server = BlokServerBuilder::new(engine, vec![("workflows/ping@1".to_owned(), wf)], shapes)
        .contracts(vec![contract])
        .studio_screens(Screens::Folder(studio_dist.clone()))
        .project_runtimes(
            ProjectRuntimeConfig::default()
                .with_default_runtime(RUNTIME_WASI)
                .with_default_runtime(RUNTIME_GO),
        )
        .binary_probe(ready_probe)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .metadata_store(Arc::clone(&store) as Arc<dyn StudioMetadataStore>)
        .build()
        .unwrap();
    let app = server.into_router();

    // Health
    let health = app
        .clone()
        .oneshot(Request::get("/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);

    // Workflow HTTP route
    let ping = app
        .clone()
        .oneshot(Request::get("/ping").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(ping.status(), StatusCode::OK);

    // Studio static SPA serving + path traversal rejection
    let spa = app
        .clone()
        .oneshot(Request::get("/__blok/studio").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(spa.status(), StatusCode::OK);
    let spa_body = axum::body::to_bytes(spa.into_body(), 64 * 1024)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&spa_body).contains("Blok Studio"));

    let asset = app
        .clone()
        .oneshot(
            Request::get("/__blok/studio/assets/app.js")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(asset.status(), StatusCode::OK);

    let traversal = app
        .clone()
        .oneshot(
            Request::get("/__blok/studio/assets/..%2Findex.html")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(traversal.status(), StatusCode::NOT_FOUND);

    // Studio API (`apps/studio` direct `/__blok/*` contract)
    let st_health = app
        .clone()
        .oneshot(Request::get("/__blok/health").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let st_health_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(st_health.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(st_health_json["engine"], "rust");
    assert_eq!(st_health_json["workflows"], 1);
    assert_eq!(st_health_json["nodes"], 1);

    let wfs = app
        .clone()
        .oneshot(
            Request::get("/__blok/workflows")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let wfs_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(wfs.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(wfs_json["workflows"][0]["name"], "Ping");

    let wf_detail = app
        .clone()
        .oneshot(
            Request::get("/__blok/workflows/Ping")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wf_detail.status(), StatusCode::OK);

    let nodes = app
        .clone()
        .oneshot(Request::get("/__blok/nodes").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let nodes_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(nodes.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(nodes_json["nodes"][0]["id"], "demo/ping@1");

    let metrics = app
        .clone()
        .oneshot(Request::get("/__blok/metrics").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let metrics_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(metrics.into_body(), 64 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    // Both seeded run `r1` AND live HTTP `/ping` run are recorded in TraceStore!
    assert_eq!(metrics_json["totalRuns"], 2);
    assert_eq!(metrics_json["succeeded"], 2);

    let save_filter = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/__blok/saved-filters")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"id":"errors-only","ok":false}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(save_filter.status(), StatusCode::OK);

    // Studio API: runs, correlated spans for live `/ping` run, metadata CRUD, and runtimes catalog
    let runs_res = app
        .clone()
        .oneshot(Request::get("/__blok/runs").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let runs_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(runs_res.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(runs_json["runs"].as_array().unwrap().len(), 2);
    let live_run_id = runs_json["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|r| {
            let id = r["runId"].as_str()?;
            (id != "r1").then(|| id.to_owned())
        })
        .unwrap();
    let spans_res = app
        .clone()
        .oneshot(
            Request::get(format!("/__blok/runs/{live_run_id}/spans"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let spans_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(spans_res.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(spans_json["spans"].as_array().unwrap().len() >= 2);

    // `/ping` has no effects, so its run is only in the trace: the detail reads it from there.
    let detail = app
        .clone()
        .oneshot(
            Request::get(format!("/__blok/runs/{live_run_id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(detail.status(), StatusCode::OK);
    let detail_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(detail.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(detail_json["run"]["runId"], live_run_id.as_str());
    assert_eq!(detail_json["durable"], false);

    // A signal for a key no unfinished run holds (ADR 0022).
    let signal_res = app
        .clone()
        .oneshot(
            Request::post("/__blok/api/keys/order-9/signals/paid")
                .body(Body::from(r#"{"ok":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(signal_res.status(), StatusCode::NOT_FOUND);

    let put_meta = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/__blok/api/metadata/dashboards/main")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"pinned":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put_meta.status(), StatusCode::OK);

    // No edge in front of this server: Studio's edge panel says it is off.
    let edge_res = app
        .clone()
        .oneshot(
            Request::get("/__blok/api/edge")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(edge_res.status(), StatusCode::OK);
    let edge_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(edge_res.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(edge_json["enabled"], false);

    let rt_res = app
        .oneshot(
            Request::get("/__blok/runtimes")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let rt_json: Value = serde_json::from_slice(
        &axum::body::to_bytes(rt_res.into_body(), 1024 * 64)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(rt_json["projectReadiness"]["ready"], true);

    let _ = std::fs::remove_dir_all(&studio_dist);
}
