//! BLOK-184: a line over the worker protocol's limit (`MAX_LINE_BYTES`, 16 MiB). An output that
//! large fails its step once with `output_too_large`, not retryable, and the worker that wrote it
//! keeps serving; an input that large fails with `input_too_large` and is never sent.

use blok_domain::JsonSchema;
use blok_engine::{CallOptions, EngineBuilder, NoopLogger, SqlGateway, SqlResult, SqlStatement};
use std::time::Duration;

use serde_json::{Value, json};

use super::protocol::{MAX_LINE_BYTES, Oversized, frame_head};
use super::*;

/// Over 16 MiB once written as JSON: the ~21 MB of BLOK-184.
const BIG: usize = 21_000_000;

const JS: &str = r#"import { appendFileSync } from "node:fs";
export default async function (input, ctx) {
  if (input.log) appendFileSync(input.log, `${ctx.attempt}\n`);
  if (input.mode === "big") return { big: "x".repeat(21_000_000) };
  if (input.mode === "big-sql") await ctx.sql("SELECT '" + "x".repeat(21_000_000) + "'");
  if (input.mode === "slow") await new Promise((resolve) => setTimeout(resolve, 500));
  return { pid: process.pid };
}
"#;

const PY: &str = r#"import os
def execute(inp, ctx):
    if inp.get("mode") == "big":
        return {"big": "x" * 21_000_000}
    if inp.get("mode") == "big-sql":
        ctx["sql"]("SELECT '" + "x" * 21_000_000 + "'")
    return {"pid": os.getpid()}
"#;

/// Answers every statement: a call over the limit must never reach it.
struct Db;

#[async_trait]
impl SqlGateway for Db {
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        Ok(vec![SqlResult::default(); statements.len()])
    }

    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.run(statements).await
    }
}

fn source(name: &str, file: &str, body: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-oversized-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(file);
    std::fs::write(&path, body).unwrap();
    path
}

fn contract(id: &str) -> NodeContract {
    let open = || JsonSchema::object(BTreeMap::new(), vec![]);
    let input = BTreeMap::from([
        ("mode".to_owned(), JsonSchema::kind("string")),
        ("log".to_owned(), JsonSchema::kind("string")),
    ]);
    let mut contract = NodeContract::new(id, JsonSchema::object(input, vec![]), open());
    contract.effects.push("db".to_owned());
    contract
}

struct Bench {
    pool: Arc<PersistentLocalWorker>,
    path: PathBuf,
}

impl Bench {
    /// One worker process, so every request lands on the worker that wrote the large line.
    fn new(kind: LocalWorkerKind) -> Self {
        let (name, file, body) = match kind {
            LocalWorkerKind::Python3 => ("python", "big.py", PY),
            _ => ("node", "big.mjs", JS),
        };
        Self {
            pool: Arc::new(PersistentLocalWorker::with_pool_size(
                Arc::new(kind.launch()),
                1,
            )),
            path: source(name, file, body),
        }
    }

    async fn call(&self, input: Value) -> Result<Value, BlokError> {
        let mut ctx = NodeContext::new(contract("test/big@1"), Arc::new(NoopLogger));
        ctx.sql = Some(Arc::new(Db));
        let call = self.pool.execute("test/big@1", &self.path, &input, &ctx);
        tokio::time::timeout(Duration::from_secs(30), call)
            .await
            .expect("the request hung")
    }

    async fn pid(&self) -> u64 {
        let out = self.call(json!({})).await.unwrap();
        out["pid"].as_u64().unwrap()
    }
}

fn assert_too_large(err: &BlokError, code: &str, at_least: usize) {
    assert_eq!(err.code, code, "{err:?}");
    assert!(!err.retryable, "{err:?}");
    let details = err.extra.as_ref().and_then(|e| e.details.clone()).unwrap();
    assert_eq!(details["limitBytes"], MAX_LINE_BYTES);
    let bytes = details["bytes"].as_u64().unwrap();
    assert!(bytes >= at_least as u64, "{bytes} bytes reported");
    let remediation = err.extra.as_ref().and_then(|e| e.remediation.clone());
    assert!(remediation.unwrap().contains("reference"));
}

/// The output fails once with `output_too_large`; the same worker serves the next request.
async fn output_too_large_keeps_the_worker(kind: LocalWorkerKind) {
    let bench = Bench::new(kind);
    let pid = bench.pid().await;
    let err = bench.call(json!({ "mode": "big" })).await.unwrap_err();
    assert_too_large(&err, CODE_OUTPUT_TOO_LARGE, BIG);
    assert_eq!(bench.pid().await, pid, "the worker was kept");
    let err = bench.call(json!({ "mode": "big-sql" })).await.unwrap_err();
    assert_too_large(&err, CODE_OUTPUT_TOO_LARGE, BIG);
    assert_eq!(
        bench.pid().await,
        pid,
        "a refused ctx.sql call keeps the worker too"
    );
    // The refused call's handler ends with an error frame of its own, which nobody waits for.
    for _ in 0..100 {
        if bench.pool.in_flight() == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the refused call's request never left the worker");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nodejs_output_too_large_keeps_the_worker() {
    output_too_large_keeps_the_worker(LocalWorkerKind::NodeJs).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn python_output_too_large_keeps_the_worker() {
    output_too_large_keeps_the_worker(LocalWorkerKind::Python3).await;
}

/// On a concurrent worker, the request beside the large one answers on the same process.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_request_beside_a_large_output_still_answers() {
    let bench = Arc::new(Bench::new(LocalWorkerKind::NodeJs));
    let pid = bench.pid().await;
    let beside = Arc::clone(&bench);
    let slow = tokio::spawn(async move { beside.call(json!({ "mode": "slow" })).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let err = bench.call(json!({ "mode": "big" })).await.unwrap_err();
    assert_eq!(err.code, CODE_OUTPUT_TOO_LARGE);
    let slow = slow.await.unwrap().unwrap();
    assert_eq!(slow["pid"].as_u64(), Some(pid));
}

/// An input over the limit is refused before it reaches the worker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_too_large_is_never_sent() {
    let bench = Bench::new(LocalWorkerKind::NodeJs);
    let pid = bench.pid().await;
    let err = bench
        .call(json!({ "blob": "x".repeat(BIG) }))
        .await
        .unwrap_err();
    assert_too_large(&err, CODE_INPUT_TOO_LARGE, BIG);
    assert_eq!(bench.pid().await, pid, "the worker was kept");
}

/// A durable run whose step returns too much fails at once: the step ran once, no retry is due.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_durable_run_does_not_retry_a_large_output() {
    let path = source("durable", "big.mjs", JS);
    let log = path.with_file_name("attempts.log");
    std::fs::write(&log, "").unwrap();
    let mut node = contract("test/big@1");
    node.effects = vec!["network".to_owned()];
    let launch = Arc::new(LocalWorkerKind::NodeJs.launch());
    let pool = Arc::new(LocalWorkerPool::new());
    let handler = LocalScriptNodeHandler::new(node, launch, path, pool);
    let workflow: blok_domain::Workflow = serde_json::from_value(json!({
        "name": "export",
        "steps": [{ "name": "dump", "node": "test/big@1", "inputs": { "mode": "big", "log": log } }],
        "result": { "big": "${dump.big}" }
    }))
    .unwrap();
    let clock = Arc::new(blok_engine::FixedClock::new(1_000_000));
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(handler))
        .workflow("workflows/export@1", workflow)
        .clock(Arc::clone(&clock) as Arc<dyn blok_engine::Clock>)
        .journal(Arc::new(blok_store_memory::MemoryStore::new()))
        .build()
        .unwrap();
    let run = CallOptions {
        run_id: Some("run_export".to_owned()),
        ..CallOptions::default()
    };
    let err = engine
        .call_with_options("workflows/export@1", json!({}), run)
        .await
        .unwrap_err();
    assert_eq!(err.code, CODE_OUTPUT_TOO_LARGE, "{err}");
    clock.advance_ms(600_000);
    let retried = engine.process_claimed(10).await.unwrap();
    assert!(retried.is_empty(), "no retry was scheduled: {retried:?}");
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        "1\n",
        "the step ran once"
    );
}

#[test]
fn a_cut_frame_still_names_its_request() {
    let cases: [(&[u8], Oversized); 5] = [
        (
            br#"{"id":42,"ok":true,"output":{"big":"xxxx"#,
            Oversized {
                id: Some(42),
                ..Oversized::default()
            },
        ),
        (
            br#"{"call": "sql", "id": 7, "statements": [{"sql": "SELECT '"#,
            Oversized {
                id: Some(7),
                call: true,
                ..Oversized::default()
            },
        ),
        (
            br#"{"ok": true, "output": {"id": 9, "call": "x", "s": "a\"}:"#,
            Oversized::default(),
        ),
        (br#"{"ok":true,"output":"}{\"id\":3"#, Oversized::default()),
        (
            br#"{"ok":true,"output":{"a":[1,{"id":5}]},"id":6"#,
            Oversized {
                id: Some(6),
                ..Oversized::default()
            },
        ),
    ];
    for (frame, want) in cases {
        assert_eq!(
            frame_head(frame),
            want,
            "{}",
            String::from_utf8_lossy(frame)
        );
    }
}
