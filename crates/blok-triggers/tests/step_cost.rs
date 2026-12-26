//! What one workflow step costs by where its node runs: in the engine's process (`#[node]`), or in
//! a persistent worker (Rust, Node.js, Bun, Python 3); and what writing each step to the run
//! journal adds. The same node everywhere: `{n}` in, `{n + 1}` out. The last ones also say one
//! `ctx.log` line or one `ctx.metrics` value a step (ADR 0072).
//!
//! `BLOK_BENCH=1 CARGO_NET_OFFLINE=true cargo test --release -p blok-triggers --test step_cost -- --nocapture`
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::needless_pass_by_value
)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use blok::prelude::*;
use blok_domain::{JsonSchema, NodeContract, Workflow};
use blok_engine::{CallOptions, Engine, EngineBuilder, Logger, NodeHandler, NodeLine, RunJournal};
use blok_store_sql::SqlStore;
use blok_triggers::{
    LocalScriptNodeHandler, LocalWorkerKind, LocalWorkerPool, PolyHandler, PolyLang,
    prepare_poly_workers,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

const STEPS: usize = 10;
const CALLS: usize = 2_000;
const IN_FLIGHT: usize = 32;
const NODE: &str = "bench/inc@1";

/// Takes each line and keeps none: what is measured is how a line gets to the host.
struct Quiet;

impl Logger for Quiet {
    fn info(&self, _message: &str) {}
    fn error(&self, _message: &str) {}
    fn line(&self, _line: NodeLine) -> Option<NodeLine> {
        None
    }
}

#[derive(Serialize, Deserialize, Shape)]
struct Count {
    n: i64,
}

#[node(id = "bench/inc@1")]
fn inc(input: Count) -> Count {
    Count { n: input.n + 1 }
}

fn contract() -> NodeContract {
    let count = || {
        let fields = [("n".to_owned(), JsonSchema::kind("integer"))].into();
        JsonSchema::object(fields, vec!["n".to_owned()]).closed()
    };
    NodeContract::new(NODE, count(), count())
}

fn workflow() -> Workflow {
    let steps: Vec<_> = (0..STEPS)
        .map(|i| {
            let from = if i == 0 {
                "${request.body.n}".to_owned()
            } else {
                format!("${{s{}.n}}", i - 1)
            };
            json!({ "name": format!("s{i}"), "node": NODE, "inputs": { "n": from } })
        })
        .collect();
    let last = format!("${{s{}.n}}", STEPS - 1);
    serde_json::from_value(json!({ "name": "bench", "steps": steps, "result": { "n": last } }))
        .unwrap()
}

async fn engine(node: Option<Arc<dyn NodeHandler>>, durable: bool) -> Arc<Engine> {
    let mut builder = EngineBuilder::new()
        .logger(Arc::new(Quiet))
        .workflow("workflows/bench@1", workflow());
    builder = match node {
        Some(handler) => builder.node(handler),
        None => builder.add_node(inc),
    };
    if durable {
        let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
        builder = builder.journal(store as Arc<dyn RunJournal>);
    }
    Arc::new(builder.build().unwrap().0)
}

async fn run(engine: &Engine, i: usize, durable: bool) {
    let options = CallOptions {
        run_id: durable.then(|| format!("run-{i}")),
        ..CallOptions::default()
    };
    let out = engine
        .call_with_options("workflows/bench@1", json!({ "body": { "n": 0 } }), options)
        .await
        .unwrap();
    assert_eq!(out["n"], json!(STEPS));
}

/// Microseconds per step, one run at a time; and steps per second with `IN_FLIGHT` runs at once.
async fn measure(label: &str, engine: Arc<Engine>, durable: bool) {
    for i in 0..100 {
        run(&engine, 1_000_000 + i, durable).await;
    }
    let started = Instant::now();
    for i in 0..CALLS {
        run(&engine, i, durable).await;
    }
    let per_step = started.elapsed().as_secs_f64() * 1e6 / (CALLS * STEPS) as f64;
    let started = Instant::now();
    let mut tasks = tokio::task::JoinSet::new();
    for lane in 0..IN_FLIGHT {
        let engine = Arc::clone(&engine);
        tasks.spawn(async move {
            for i in (lane..CALLS).step_by(IN_FLIGHT) {
                run(&engine, 2_000_000 + i, durable).await;
            }
        });
    }
    while tasks.join_next().await.is_some() {}
    let per_second = (CALLS * STEPS) as f64 / started.elapsed().as_secs_f64();
    println!(
        "{label:<34} {per_step:>9.1} µs/step   {per_second:>9.0} steps/s ({IN_FLIGHT} runs at once)"
    );
}

fn ready(program: &str) -> bool {
    std::process::Command::new(program)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn handler(
    file: &Path,
    launch: Arc<blok_triggers::WorkerLaunch>,
    pool: &Arc<LocalWorkerPool>,
) -> Arc<dyn NodeHandler> {
    Arc::new(LocalScriptNodeHandler::new(
        contract(),
        launch,
        file.to_path_buf(),
        Arc::clone(pool),
    ))
}

/// The same node as a handler file in each language: (label, program, file, source).
fn sources(dir: &Path) -> Vec<(&'static str, &'static str, PathBuf, &'static str)> {
    let js = "export default function execute(input) { return { n: input.n + 1 }; }\n";
    vec![
        ("Node.js worker", "node", dir.join("node/inc.mjs"), js),
        ("Bun worker", "bun", dir.join("bun/inc.mjs"), js),
        (
            "Python 3 worker",
            "python3",
            dir.join("python/inc.py"),
            "def execute(input, ctx):\n    return {\"n\": input[\"n\"] + 1}\n",
        ),
        (
            "Node.js worker, one log line",
            "node",
            dir.join("node/log.mjs"),
            "export default function execute({ n }, ctx) { ctx.log.info(\"step\", { n }); return { n: n + 1 }; }\n",
        ),
        (
            "Node.js worker, one metric",
            "node",
            dir.join("node/metric.mjs"),
            "export default function execute({ n }, ctx) { ctx.metrics.count(\"steps\", 1, { plan: \"pro\" }); return { n: n + 1 }; }\n",
        ),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn step_cost_by_where_the_node_runs() {
    if std::env::var("BLOK_BENCH").as_deref() != Ok("1") {
        eprintln!("skip: set BLOK_BENCH=1 to measure");
        return;
    }
    let dir = std::env::temp_dir().join(format!("blok-step-cost-{}", std::process::id()));
    let pool = Arc::new(LocalWorkerPool::new());
    println!("{STEPS} steps per run, {CALLS} runs");
    measure("in process (#[node])", engine(None, false).await, false).await;
    measure(
        "in process, journal (SQLite)",
        engine(None, true).await,
        true,
    )
    .await;

    let rust_file = dir.join("nodes/v1/inc/inc.rs");
    std::fs::create_dir_all(rust_file.parent().unwrap()).unwrap();
    let rust = "pub fn execute(input: Value, _ctx: Value) -> Result<Value, NodeError> {\n    Ok(json!({ \"n\": input[\"n\"].as_i64().unwrap_or(0) + 1 }))\n}\n";
    std::fs::write(&rust_file, rust).unwrap();
    let handlers = [PolyHandler {
        lang: PolyLang::Rust,
        node_id: NODE.to_owned(),
        path: rust_file.clone(),
        types: None,
    }];
    match prepare_poly_workers(&dir, &handlers)
        .await
        .remove(&PolyLang::Rust)
    {
        Some(Ok(launch)) => {
            let node = handler(&rust_file, launch, &pool);
            measure(
                "Rust worker",
                engine(Some(Arc::clone(&node)), false).await,
                false,
            )
            .await;
            measure(
                "Rust worker, journal (SQLite)",
                engine(Some(node), true).await,
                true,
            )
            .await;
        }
        other => println!("Rust worker: not built ({:?})", other.map(Result::err)),
    }
    for (label, program, file, source) in sources(&dir) {
        if !ready(program) {
            println!("{label}: {program} not installed");
            continue;
        }
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, source).unwrap();
        let kind = match program {
            "node" => LocalWorkerKind::NodeJs,
            "bun" => LocalWorkerKind::Bun,
            _ => LocalWorkerKind::Python3,
        };
        let node = handler(&file, Arc::new(kind.launch()), &pool);
        measure(label, engine(Some(node), false).await, false).await;
    }
    let _ = std::fs::remove_dir_all(&dir);
}
