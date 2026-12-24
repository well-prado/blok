//! CORE-39 (ADR 0030 addendum): a durable run's stored input keeps its secrets while the run can
//! still resume (a retry replays it), and loses them once the run has ended; a failed run whose
//! input lost them is not replayed with `"[REDACTED]"` in their place.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{
    CallOptions, Engine, EngineBuilder, Logger, NodeContext, NodeHandler, RunJournal,
};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

// The value the signup carries, checked before and after the run ends (not a secret; named so scanners leave it alone).
const PLAIN: &str = "plain-core-39";

/// Signs up: fails once with a retryable outage, then succeeds, or refuses when `refuse`.
struct Signup {
    contract: NodeContract,
    calls: AtomicU32,
    refuse: bool,
    seen: std::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl NodeHandler for Signup {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let password = input["password"].as_str().unwrap_or_default().to_owned();
        self.seen.lock().unwrap().push(password);
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(ctx.fail("db_down", "outage"));
        }
        if self.refuse {
            return Err(ctx.fail("email_taken", "taken"));
        }
        Ok(json!({ "userId": "usr_1" }))
    }
}

fn signup(refuse: bool) -> Arc<Signup> {
    let contract: NodeContract = serde_json::from_value(json!({
        "id": "auth/signup@1",
        "input": { "type": "object" },
        "output": { "type": "object" },
        "effects": ["db"],
        "errors": ["db_down", "email_taken"],
        "retryable": ["db_down"]
    }))
    .unwrap();
    Arc::new(Signup {
        contract,
        calls: AtomicU32::new(0),
        refuse,
        seen: std::sync::Mutex::new(Vec::new()),
    })
}

fn engine(store: &Arc<SqlStore>, node: &Arc<Signup>) -> Engine {
    builder(store, node).build().unwrap().0
}

fn builder(store: &Arc<SqlStore>, node: &Arc<Signup>) -> EngineBuilder {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "signup", "version": "1.0.0",
        "steps": [{ "name": "user", "node": "auth/signup@1",
                    "inputs": { "email": "${request.body.email}", "password": "${request.body.password}" } }],
        "result": "${user}"
    }))
    .unwrap();
    EngineBuilder::new()
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .node(Arc::clone(node) as Arc<dyn NodeHandler>)
        .workflow("workflows/signup@1", wf)
}

#[derive(Default)]
struct Lines(std::sync::Mutex<Vec<String>>);

impl Logger for Lines {
    fn info(&self, _: &str) {}
    fn error(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_owned());
    }
}

/// BLOK-310: `serve` without a journal key says once that open runs hold such values in clear.
#[tokio::test]
async fn an_unsealed_journal_is_told_once() {
    for (unsealed, want) in [(true, 1), (false, 0)] {
        let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
        let lines = Arc::new(Lines::default());
        let engine = builder(&store, &signup(true))
            .logger(Arc::clone(&lines) as Arc<dyn Logger>)
            .journal_unsealed(unsealed)
            .build()
            .unwrap()
            .0;
        for run in ["run_told_1", "run_told_2"] {
            start(&engine, run).await;
        }
        let lines = lines.0.lock().unwrap();
        let told = lines.iter().filter(|l| l.contains("BLOK_JOURNAL_KEY"));
        assert_eq!(told.count(), want, "{lines:?}");
    }
}

async fn start(engine: &Engine, run_id: &str) -> BlokError {
    let body = json!({ "body": { "email": "a@b.dev", "password": PLAIN } });
    let options = CallOptions {
        run_id: Some(run_id.to_owned()),
        ..CallOptions::default()
    };
    engine
        .call_with_options("workflows/signup@1", body, options)
        .await
        .unwrap_err()
}

#[tokio::test]
async fn a_retry_replays_the_real_input_and_the_ended_run_forgets_it() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let node = signup(false);
    let engine = engine(&store, &node);
    let first = start(&engine, "run_retry").await;
    assert_eq!(first.code, "run_retrying", "{first}");
    let open = store.get_run("run_retry").await.unwrap().unwrap();
    assert_eq!(open.input["body"]["password"], PLAIN);

    let out = engine.resume_run("run_retry").await.unwrap();
    assert_eq!(out, json!({ "userId": "usr_1" }));
    assert_eq!(*node.seen.lock().unwrap(), [PLAIN, PLAIN]);
    let ended = store.get_run("run_retry").await.unwrap().unwrap();
    assert_eq!(ended.input["body"]["password"], "[REDACTED]");
    assert_eq!(ended.input["body"]["email"], "a@b.dev");
}

#[tokio::test]
async fn a_failed_run_that_forgot_its_secrets_is_not_replayed() {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let node = signup(true);
    let engine = engine(&store, &node);
    start(&engine, "run_failed").await;
    let failed = engine.resume_run("run_failed").await.unwrap_err();
    assert_eq!(failed.code, "email_taken");
    let ended = store.get_run("run_failed").await.unwrap().unwrap();
    assert_eq!(ended.input["body"]["password"], "[REDACTED]");

    let replay = engine.resume_run("run_failed").await.unwrap_err();
    assert_eq!(replay.code, "run_input_redacted", "{replay}");
    assert_eq!(
        node.seen.lock().unwrap().len(),
        2,
        "no step ran with the redacted value"
    );
}
