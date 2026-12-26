//! The run journal sealed at rest (CORE-11): the whole store conformance and crash-replay suite
//! under a key, no customer data left readable in a journal column, replay after a key rotation,
//! and a boot that refuses open runs it could not read. On SQLite, and on Postgres when
//! `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{
    CallOptions, Engine, EngineBuilder, KeepValues, NodeContext, NodeHandler, RunJournal,
    RunStatus, SignalTarget, SqlGateway, SqlStatement, TraceSpan, TraceStore,
};
use blok_store_memory::conformance::{
    assert_all_store_traits_conformance, assert_durable_crash_replay_wait_and_undo,
};
use blok_store_sql::{JournalSeal, SqlStore};
use serde_json::{Value, json};

const ONE: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
const TWO: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
const CPF: &str = "111.444.777-35";
/// A process does not boot beside open runs it cannot read: the tests on Postgres take turns.
static POSTGRES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn open(url: &str, keys: &[&str]) -> Result<SqlStore, BlokError> {
    let seal = keys
        .split_first()
        .map(|(current, previous)| JournalSeal::new(current, previous.iter().copied()).unwrap());
    let store = SqlStore::connect(url).await?;
    store.with_journal_seal(seal).await
}

fn file(name: &str) -> (std::path::PathBuf, String) {
    let path = std::env::temp_dir().join(format!("blok-seal-{name}-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let url = format!("sqlite://{}?mode=rwc", path.display());
    (path, url)
}

/// `effects: ["db"]`; answers what it got, or fails while `down` is set.
struct Echo {
    contract: NodeContract,
    down: Arc<AtomicBool>,
}

#[async_trait]
impl NodeHandler for Echo {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        if input["last"] == json!(true) && self.down.load(Ordering::SeqCst) {
            return Err(BlokError::unexpected("down", "t/echo@1").with_retryable(true));
        }
        Ok(json!({ "cpf": input["cpf"] }))
    }
}

/// A step, a block, a wait and a last step that fails while `down`: every column data goes to.
fn engine(store: &SqlStore, down: &Arc<AtomicBool>) -> Engine {
    let contract = serde_json::from_value(json!({
        "id": "t/echo@1", "description": "Echoes.", "effects": ["db"],
        "input": { "type": "object" },
        "output": { "type": "object", "properties": { "cpf": { "type": "string" } }, "required": ["cpf"] }
    }))
    .unwrap();
    let cpf = json!({ "cpf": "${request.body.cpf}" });
    let wf: Workflow = serde_json::from_value(json!({ "name": "pay", "version": "1.0.0",
        "steps": [
            { "name": "first", "node": "t/echo@1", "inputs": cpf,
              "undo": [{ "name": "back", "node": "t/echo@1", "inputs": { "cpf": "${first.cpf}" } }] },
            { "transaction": "both", "steps": [
                { "name": "inside", "node": "t/echo@1", "inputs": cpf,
                  "undo": [{ "name": "back2", "node": "t/echo@1", "inputs": { "cpf": "${inside.cpf}" } }] } ] },
            { "name": "paid", "wait": { "event": "paid" } },
            { "name": "last", "node": "t/echo@1",
              "inputs": { "cpf": "${paid.payload.cpf}", "last": true } }
        ],
        "result": { "first": "${first.cpf}", "inside": "${inside.cpf}", "last": "${last.cpf}" } }))
    .unwrap();
    let down = Arc::clone(down);
    let store = Arc::new(store.clone());
    EngineBuilder::new()
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .keep_values(KeepValues::All)
        .sql(store as Arc<dyn SqlGateway>)
        .node(Arc::new(Echo { contract, down }))
        .workflow("workflows/pay@1", wf)
        .build()
        .unwrap()
        .0
}

async fn text_of(store: &SqlStore, sql: &str) -> Vec<String> {
    let statement = SqlStatement {
        sql: sql.to_owned(),
        params: Vec::new(),
        expect: None,
    };
    let done = store.read(&[statement]).await.unwrap();
    let rows = done[0].rows.iter();
    rows.flat_map(|row| row.values().filter_map(|v| v.as_str().map(str::to_owned)))
        .collect()
}

/// Everything the journal keeps of `run_id`.
async fn at_rest(store: &SqlStore, run_id: &str) -> Vec<String> {
    let mut all = Vec::new();
    for (table, columns) in [
        ("blok_runs", "input_json, auth_json, output_json"),
        ("blok_run_steps", "output_json"),
        ("blok_run_undos", "payload_json"),
        ("blok_run_signals", "payload_json"),
    ] {
        let sql = format!("SELECT {columns} FROM {table} WHERE run_id = '{run_id}'");
        let found = text_of(store, &sql).await;
        assert!(!found.is_empty(), "{table} holds nothing of the run");
        all.extend(found);
    }
    all
}

async fn kept_values_are_sealed(store: &SqlStore, run_id: &str) {
    // What `keepValues` keeps is sealed too, and read under the key it was written with.
    let spans = store.get_spans(run_id).await.unwrap();
    let given = |span: &TraceSpan| span.values.as_ref().and_then(|v| v.input.clone());
    let first = spans
        .iter()
        .find(|s| s.span.path.as_deref() == Some("first"));
    assert_eq!(first.and_then(given), Some(json!({ "cpf": CPF })));
    let sql = format!("SELECT span_json FROM blok_trace_spans WHERE run_id = '{run_id}'");
    let at_rest = text_of(store, &sql).await;
    assert!(at_rest.iter().any(|text| text.contains("sealed:v1:")));
    assert!(
        !at_rest.iter().any(|text| text.contains(CPF)),
        "{at_rest:?}"
    );
}

async fn a_run_survives_a_rotation(url: &str, run_id: &str) {
    let down = Arc::new(AtomicBool::new(true));
    let old = open(url, &[ONE]).await.unwrap();
    let request = json!({ "body": { "cpf": CPF } });
    let options = CallOptions {
        run_id: Some(run_id.to_owned()),
        auth: Some(serde_json::from_value(json!({ "subject": CPF })).unwrap()),
        ..CallOptions::default()
    };
    let waits = engine(&old, &down)
        .call_with_options("workflows/pay@1", request, options)
        .await;
    waits.unwrap_err();
    let target = SignalTarget::Run(run_id.to_owned());
    let paid = json!({ "cpf": CPF });
    old.signal(&target, "paid", &paid, "evt_1", 1)
        .await
        .unwrap();
    engine(&old, &down).resume_run(run_id).await.unwrap_err();
    old.close().await;

    let lost = open(url, &[TWO]).await.unwrap_err();
    assert_eq!(lost.code, "journal_sealed", "{}", lost.message);
    assert!(open(url, &[]).await.is_err(), "nor without any key");

    down.store(false, Ordering::SeqCst);
    let new = open(url, &[TWO, ONE]).await.unwrap();
    let out = engine(&new, &down).resume_run(run_id).await.unwrap();
    assert_eq!(out, json!({ "first": CPF, "inside": CPF, "last": CPF }));
    let run = new.get_run(run_id).await.unwrap().unwrap();
    assert_eq!((run.status, run.output), (RunStatus::Completed, Some(out)));
    let kept = at_rest(&new, run_id).await;
    for value in &kept {
        assert!(value.starts_with("sealed:v1:"), "in clear: {value}");
    }
    kept_values_are_sealed(&new, run_id).await;
    new.close().await;
}

#[tokio::test]
async fn a_sealed_journal_passes_the_store_conformance() {
    let store = open("sqlite::memory:", &[ONE]).await.unwrap();
    assert_all_store_traits_conformance(&store).await;
    let (path, url) = file("chaos");
    Box::pin(assert_durable_crash_replay_wait_and_undo(|| {
        let url = url.clone();
        async move { open(&url, &[ONE]).await.unwrap() }
    }))
    .await;
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn a_sealed_run_survives_a_key_rotation_and_leaves_nothing_in_clear() {
    let (path, url) = file("rotation");
    a_run_survives_a_rotation(&url, "run_sealed").await;
    let _ = std::fs::remove_file(path);
    if let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") {
        let _turn = POSTGRES.lock().await;
        a_run_survives_a_rotation(&url, &format!("run_sealed_{}", std::process::id())).await;
    }
}

#[tokio::test]
async fn runs_from_before_the_key_go_on_under_it() {
    let (path, url) = file("before");
    let down = Arc::new(AtomicBool::new(false));
    let plain = open(&url, &[]).await.unwrap();
    let options = CallOptions {
        run_id: Some("run_plain".to_owned()),
        ..CallOptions::default()
    };
    let request = json!({ "body": { "cpf": CPF } });
    let engine_of_plain = engine(&plain, &down);
    let waits = engine_of_plain.call_with_options("workflows/pay@1", request, options);
    waits.await.unwrap_err();
    plain.close().await;
    let store = open(&url, &[ONE]).await.unwrap();
    let target = SignalTarget::Run("run_plain".to_owned());
    let paid = json!({ "cpf": CPF });
    store
        .signal(&target, "paid", &paid, "evt", 1)
        .await
        .unwrap();
    let out = engine(&store, &down).resume_run("run_plain").await.unwrap();
    assert_eq!(out["last"], json!(CPF));
    let _ = std::fs::remove_file(path);
}

/// Two waiting runs that are due, `plain` written without a key and `sealed` under `ONE`.
async fn two_due_runs(url: &str, plain: &str, sealed: &str) {
    let down = Arc::new(AtomicBool::new(false));
    for (run_id, keys) in [(plain, &[][..]), (sealed, &[ONE][..])] {
        let store = open(url, keys).await.unwrap();
        let options = CallOptions {
            run_id: Some(run_id.to_owned()),
            ..CallOptions::default()
        };
        let request = json!({ "body": { "cpf": CPF } });
        let waits = engine(&store, &down)
            .call_with_options("workflows/pay@1", request, options)
            .await;
        waits.unwrap_err();
        let due = format!(
            "UPDATE blok_runs SET next_at_ms = 1, lease_until_ms = NULL, attempt = 1 WHERE run_id = '{run_id}'"
        );
        write(&store, &due).await;
        store.close().await;
    }
}

async fn write(store: &SqlStore, sql: &str) {
    let statement = SqlStatement {
        sql: sql.to_owned(),
        params: Vec::new(),
        expect: None,
    };
    store.run(&[statement]).await.unwrap();
}

/// What `store` claims of `ids`, and the attempts each of them has afterwards.
async fn claimed(store: &SqlStore, ids: [&str; 2]) -> (Vec<String>, Vec<u64>) {
    let mut taken: Vec<String> = store
        .claim_runs("w", 10, 1, 32)
        .await
        .unwrap()
        .into_iter()
        .map(|run| run.run_id)
        .filter(|id| ids.contains(&id.as_str()))
        .collect();
    taken.sort();
    let mut attempts = Vec::new();
    for id in ids {
        let sql = format!("SELECT CAST(attempt AS TEXT) AS a FROM blok_runs WHERE run_id = '{id}'");
        attempts.push(text_of(store, &sql).await[0].parse().unwrap());
    }
    (taken, attempts)
}

/// While an app gains its key, the process without it runs beside the one that has it.
async fn a_claim_leaves_what_it_cannot_read(url: &str, id: &str) {
    let (plain, sealed) = (format!("{id}_a"), format!("{id}_b"));
    let ids = [plain.as_str(), sealed.as_str()];
    // Up before the first sealed run: the boot check passed.
    let old = open(url, &[]).await.unwrap();
    let other = open(url, &[TWO]).await.unwrap();
    two_due_runs(url, &plain, &sealed).await;
    assert_eq!(claimed(&old, ids).await, (vec![plain.clone()], vec![2, 1]));
    let again = format!(
        "UPDATE blok_runs SET next_at_ms = 1, lease_until_ms = NULL WHERE run_id = '{plain}'"
    );
    write(&old, &again).await;
    assert_eq!(
        claimed(&other, ids).await,
        (vec![plain.clone()], vec![3, 1])
    );

    // A run in clear that the new process went on with has a step only that one reads.
    let step = format!(
        "UPDATE blok_run_steps SET output_json = (SELECT s.output_json FROM blok_run_steps s WHERE s.run_id = '{sealed}' AND s.step_key = 'first') WHERE run_id = '{plain}' AND step_key = 'first'"
    );
    write(&old, &step).await;
    write(&old, &again).await;
    assert_eq!(claimed(&old, ids).await, (Vec::new(), vec![3, 1]));

    let new = open(url, &[TWO, ONE]).await.unwrap();
    assert_eq!(claimed(&new, ids).await, (vec![plain, sealed], vec![4, 2]));
    let done = format!("UPDATE blok_runs SET status = 'failed' WHERE run_id LIKE '{id}_%'");
    write(&new, &done).await;
    for store in [old, other, new] {
        store.close().await;
    }
}

#[tokio::test]
async fn a_process_claims_only_the_runs_it_can_open() {
    let (path, url) = file("claim");
    a_claim_leaves_what_it_cannot_read(&url, "run_claim").await;
    let _ = std::fs::remove_file(path);
    if let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") {
        let _turn = POSTGRES.lock().await;
        a_claim_leaves_what_it_cannot_read(&url, &format!("run_claim_{}", std::process::id()))
            .await;
    }
}
