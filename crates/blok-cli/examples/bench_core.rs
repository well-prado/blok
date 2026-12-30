//! Phase 6 real micro-benchmarks for the Rust Blok 3 core (run with `--release`).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::cast_precision_loss
)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use blok_domain::{
    BlokError, CapabilityClassification, CapabilityDeterminism, CapabilityEffect,
    CapabilityIdempotency, CapabilityManifestV1, CapabilityMaturity, Entry, HttpMethod,
    HttpTrigger, JsonSchema, NodeContract, OrderedInputs, Sha256Digest, SignatureConfig,
    SignatureScheme, Step, Trigger, WasiComponentArtifact, WasiComponentManifestV1,
    WasiComponentWorld, Workflow,
};
use blok_engine::{CallOptions, EngineBuilder, NodeContext, NodeHandler, RunJournal};
use blok_http::{AnswerOptions, HeaderValue, HttpRequest, answer, http_binding, sign_hmac_hex};
use blok_runtime_wasm::{WasiNodeHandler, WasmHost, WasmHostConfig, compute_sha256_digest};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

const BENCH_WASI_WAT: &str = r#"
(component
  (core module $guest
    (memory (export "memory") 1)
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32) (i32.const 1024))
    (data (i32.const 64) "{\"ok\":true}")
    (func (export "execute") (param i32 i32) (result i32)
      (i32.store (i32.const 256) (i32.const 0))
      (i32.store (i32.const 260) (i32.const 64))
      (i32.store (i32.const 264) (i32.const 11))
      (i32.const 256)
    )
  )
  (core instance $guest_inst (instantiate $guest))
  (alias core export $guest_inst "memory" (core memory $memory))
  (alias core export $guest_inst "cabi_realloc" (core func $realloc))
  (func (export "execute") (param "input-json" string) (result (result string (error string)))
    (canon lift
      (core func $guest_inst "execute")
      (memory $memory)
      (realloc $realloc)
      string-encoding=utf8
    )
  )
)
"#;

struct AddNode(NodeContract);

#[async_trait]
impl NodeHandler for AddNode {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let x = input["x"].as_i64().unwrap_or(0);
        Ok(json!({ "y": x + 1 }))
    }
}

fn add_contract() -> NodeContract {
    let mut inp = BTreeMap::new();
    inp.insert("x".to_owned(), JsonSchema::kind("integer"));
    let mut out = BTreeMap::new();
    out.insert("y".to_owned(), JsonSchema::kind("integer"));
    NodeContract::new(
        "bench/add@1",
        JsonSchema::object(inp, vec!["x".to_owned()]),
        JsonSchema::object(out, vec!["y".to_owned()]).closed(),
    )
}

#[tokio::main]
async fn main() {
    // 1. Native Rust 2-step workflow
    let wf = Workflow {
        input: None,
        schema: None,
        name: "BenchTwoStep".to_owned(),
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
                method: HttpMethod::Post,
                path: "/bench".to_owned(),
                accept: None,
                status: Some(200),
                errors: BTreeMap::new(),
                signature: Some(SignatureConfig {
                    scheme: SignatureScheme::Github,
                    secret: "WH_SECRET".to_owned(),
                    header: None,
                    encoding: None,
                    prefix: None,
                }),
                auth: None,
            }),
            ..Trigger::default()
        }),
        steps: vec![
            Entry::Step(Step {
                name: "s1".to_owned(),
                node: "bench/add@1".to_owned(),
                inputs: OrderedInputs::from([("x".to_owned(), json!("${request.body.x}"))]),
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
            }),
            Entry::Step(Step {
                name: "s2".to_owned(),
                node: "bench/add@1".to_owned(),
                inputs: OrderedInputs::from([("x".to_owned(), json!("${s1.y}"))]),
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
            }),
        ],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };

    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(AddNode(add_contract())))
        .workflow("workflows/bench@1", wf.clone())
        .build()
        .unwrap();

    let n_native: u32 = 10_000;
    let t0 = Instant::now();
    for i in 0..n_native {
        let out = engine
            .call("workflows/bench@1", json!({ "body": { "x": i } }))
            .await
            .unwrap();
        assert_eq!(out["y"], i64::from(i) + 2);
    }
    let dt_native = t0.elapsed();
    let native_us = dt_native.as_secs_f64() * 1_000_000.0 / f64::from(n_native);
    let native_rps = f64::from(n_native) / dt_native.as_secs_f64();
    println!(
        "BENCH_NATIVE_2STEP: {n_native} runs in {:.1}ms -> {:.2} us/workflow ({:.0} workflows/sec)",
        dt_native.as_secs_f64() * 1000.0,
        native_us,
        native_rps
    );

    // 2. HTTP answer + HMAC-SHA256 verification
    let env = BTreeMap::from([("WH_SECRET".to_owned(), "super-secret-bench".to_owned())]);
    let binding = http_binding("workflows/bench@1", &wf, &env)
        .unwrap()
        .unwrap();
    let raw = br#"{"x":40}"#.to_vec();
    let sig = format!("sha256={}", sign_hmac_hex(b"super-secret-bench", &raw));
    let mut headers = BTreeMap::new();
    headers.insert("x-hub-signature-256".to_owned(), HeaderValue::Single(sig));
    let req = HttpRequest {
        method: "POST".to_owned(),
        body: json!({ "x": 40 }),
        query: json!({}),
        params: json!({}),
        headers,
    };
    let opts = AnswerOptions {
        raw: Some(raw),
        ..AnswerOptions::default()
    };
    let n_http: u32 = 5_000;
    let t1 = Instant::now();
    for _ in 0..n_http {
        let ans = answer(&binding, &engine, &req, &opts).await;
        assert_eq!(ans.status, 200);
    }
    let dt_http = t1.elapsed();
    println!(
        "BENCH_HTTP_HMAC: {n_http} reqs in {:.1}ms -> {:.2} us/req ({:.0} req/sec)",
        dt_http.as_secs_f64() * 1000.0,
        dt_http.as_secs_f64() * 1_000_000.0 / f64::from(n_http),
        f64::from(n_http) / dt_http.as_secs_f64()
    );

    // 3. Sandboxed WASI 0.2 Component Model (cached component, fresh isolated Store per call)
    let wasm_bytes = BENCH_WASI_WAT.as_bytes().to_vec();
    let host = Arc::new(WasmHost::new(WasmHostConfig::default()).unwrap());
    let mut wasi_out = BTreeMap::new();
    wasi_out.insert("ok".to_owned(), JsonSchema::kind("boolean"));
    let wasi_contract = NodeContract::new(
        "bench/wasi@1",
        JsonSchema::object(BTreeMap::new(), vec![]),
        JsonSchema::object(wasi_out, vec!["ok".to_owned()]).closed(),
    );
    let wasi_manifest = WasiComponentManifestV1 {
        version: "1".to_owned(),
        artifact: WasiComponentArtifact {
            uri: "memory://bench.wasm".to_owned(),
            digest: Sha256Digest::parse(compute_sha256_digest(&wasm_bytes)).unwrap(),
            media_type: "application/wasm-component".to_owned(),
            size_bytes: Some(wasm_bytes.len() as u64),
        },
        world: WasiComponentWorld {
            package: "blok:runtime".to_owned(),
            world: "blok-node".to_owned(),
            version: "1.0.0".to_owned(),
        },
        wasi_version: "0.2".to_owned(),
        export_name: "execute".to_owned(),
        capability_manifest: CapabilityManifestV1 {
            version: "1".to_owned(),
            classification: CapabilityClassification::AgentCompatible,
            effects: vec![CapabilityEffect::Read],
            capabilities: vec![],
            secrets: vec![],
            determinism: CapabilityDeterminism::Deterministic,
            idempotency: CapabilityIdempotency::Idempotent,
            maturity: CapabilityMaturity::Stable,
            resources: None,
            runtimes: vec!["runtime.wasi".to_owned()],
            triggers: vec![],
        },
        limits: None,
    };
    let (wasi_engine, _) = EngineBuilder::new()
        .node(Arc::new(WasiNodeHandler::new(
            wasi_contract,
            wasi_manifest,
            wasm_bytes,
            host,
        )))
        .build()
        .unwrap();
    // Warm up compile cache once
    let _ = wasi_engine.call("bench/wasi@1", json!({})).await.unwrap();
    let n_wasi: u32 = 500;
    let t2 = Instant::now();
    for _ in 0..n_wasi {
        let out = wasi_engine.call("bench/wasi@1", json!({})).await.unwrap();
        assert_eq!(out["ok"], true);
    }
    let dt_wasi = t2.elapsed();
    println!(
        "BENCH_WASI_SANDBOX: {n_wasi} isolated runs in {:.1}ms -> {:.2} us/call ({:.0} calls/sec)",
        dt_wasi.as_secs_f64() * 1000.0,
        dt_wasi.as_secs_f64() * 1_000_000.0 / f64::from(n_wasi),
        f64::from(n_wasi) / dt_wasi.as_secs_f64()
    );

    // 4. Durable RunJournal replay memoization (0 re-executions on replay)
    let store = Arc::new(MemoryStore::new());
    let (durable_engine, _) = EngineBuilder::new()
        .node(Arc::new(AddNode(add_contract())))
        .workflow("workflows/bench@1", wf)
        .journal(store as Arc<dyn RunJournal>)
        .build()
        .unwrap();
    let opts_replay = CallOptions {
        run_id: Some("bench_durable_1".to_owned()),
        ..CallOptions::default()
    };
    let _ = durable_engine
        .call_with_options(
            "workflows/bench@1",
            json!({ "body": { "x": 10 } }),
            opts_replay.clone(),
        )
        .await
        .unwrap();
    let n_replay: u32 = 5_000;
    let t3 = Instant::now();
    for _ in 0..n_replay {
        let out = durable_engine
            .call_with_options(
                "workflows/bench@1",
                json!({ "body": { "x": 10 } }),
                opts_replay.clone(),
            )
            .await
            .unwrap();
        assert_eq!(out["y"], 12);
    }
    let dt_replay = t3.elapsed();
    println!(
        "BENCH_DURABLE_REPLAY: {n_replay} memoized replays in {:.1}ms -> {:.2} us/replay ({:.0} replays/sec)",
        dt_replay.as_secs_f64() * 1000.0,
        dt_replay.as_secs_f64() * 1_000_000.0 / f64::from(n_replay),
        f64::from(n_replay) / dt_replay.as_secs_f64()
    );
}
