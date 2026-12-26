//! ADR 0027: a workflow `transaction` block is one database transaction, and a `ctx.sql` list can
//! assert the rows each statement touches. Every scenario runs on SQLite (a file, so a "crash"
//! drops the connection) and on Postgres when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    BlockJournal, CODE_SQL_EXPECT_FAILED, CODE_WRITE_OUTCOME_UNKNOWN, CallOptions, Engine,
    EngineBuilder, Fence, NodeContext, NodeHandler, RunEventKind, RunJournal, RunStatus,
    SqlGateway, SqlResult, SqlStatement, SqlTransaction, lost_answer,
};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

/// What a test node does when called.
#[derive(Clone, Copy)]
enum Act {
    /// Runs `input.statements` with `ctx.sql`.
    Sql,
    /// Fails with the declared business error `boom`.
    Boom,
    /// Never answers while `hang` is set: the process "dies" there.
    Hang,
    /// Runs `input.statements`, swallows its failure, then runs `input.then`.
    TryThen,
    /// Runs `input.statements`, then never answers while `hang` is set.
    SqlThenHang,
    /// Runs `input.statements`, then refuses with "refused" (kept), or "boom" (rolled
    /// back) when `input.then` is given.
    SqlThenRefuse,
    /// Runs `input.statements`, then loses its worker while `hang` is set (once).
    SqlThenLost,
    /// Runs `input.statements`, then takes `input.waitMs`, as a call to a provider would.
    SqlThenWait,
}

struct TestNode {
    contract: NodeContract,
    act: Act,
    calls: Arc<AtomicU32>,
    hang: Arc<AtomicBool>,
    probes: Probes,
}

/// What the measurements read from inside a node: how long its first `ctx.sql` took (its wait
/// for a connection included), and a signal once it wrote.
#[derive(Clone, Default)]
struct Probes {
    sql_took: Arc<std::sync::Mutex<Vec<Duration>>>,
    wrote: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl NodeHandler for TestNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let sql = |key: &str| -> Vec<SqlStatement> {
            serde_json::from_value(input.get(key).cloned().unwrap_or(json!([]))).unwrap()
        };
        let touched = match self.act {
            Act::Boom => return Err(ctx.fail("boom", "the third step failed")),
            Act::Hang if self.hang.load(Ordering::SeqCst) => std::future::pending().await,
            Act::Hang => 0,
            Act::Sql => touched(ctx.sql.as_ref().unwrap().run(&sql("statements")).await?),
            Act::TryThen => {
                let db = ctx.sql.as_ref().unwrap();
                assert!(db.run(&sql("statements")).await.is_err());
                touched(db.run(&sql("then")).await?)
            }
            Act::SqlThenWait => {
                let start = std::time::Instant::now();
                let done = touched(ctx.sql.as_ref().unwrap().run(&sql("statements")).await?);
                self.probes.sql_took.lock().unwrap().push(start.elapsed());
                self.probes.wrote.notify_one();
                let ms = input.get("waitMs").and_then(Value::as_u64).unwrap_or(0);
                tokio::time::sleep(Duration::from_millis(ms)).await;
                done
            }
            Act::SqlThenRefuse => {
                ctx.sql.as_ref().unwrap().run(&sql("statements")).await?;
                let kept = input.get("then").is_none();
                return Err(ctx.fail(if kept { "refused" } else { "boom" }, "no"));
            }
            Act::SqlThenLost => {
                let done = touched(ctx.sql.as_ref().unwrap().run(&sql("statements")).await?);
                if self.hang.swap(false, Ordering::SeqCst) {
                    return Err(BlokError::new(
                        "worker_lost",
                        "gone",
                        "t/lost@1",
                        ErrorCategory::Dependency,
                    )
                    .with_retryable(true));
                }
                done
            }
            Act::SqlThenHang => {
                let done = touched(ctx.sql.as_ref().unwrap().run(&sql("statements")).await?);
                if self.hang.load(Ordering::SeqCst) {
                    std::future::pending::<()>().await;
                }
                done
            }
        };
        Ok(json!({ "touched": touched }))
    }
}

fn touched(results: Vec<blok_engine::SqlResult>) -> u64 {
    results.iter().map(|r| r.rows_affected).sum()
}

/// The nodes of every scenario, sharing call counters across "processes".
#[derive(Clone, Default)]
struct Nodes {
    calls: BTreeMap<&'static str, Arc<AtomicU32>>,
    hang: Arc<AtomicBool>,
    probes: Probes,
}

const NODES: &[(&str, Act, &[&str])] = &[
    ("t/debit@1", Act::Sql, &["db"]),
    ("t/credit@1", Act::Sql, &["db"]),
    ("t/sql@1", Act::Sql, &["db"]),
    ("t/read@1", Act::Sql, &["db.read"]),
    ("t/touch@1", Act::Sql, &["db.touch"]),
    ("t/boom@1", Act::Boom, &["db"]),
    ("t/hang@1", Act::Hang, &["db"]),
    ("t/try@1", Act::TryThen, &["db"]),
    ("t/refuse@1", Act::SqlThenRefuse, &["db"]),
    ("t/charge@1", Act::SqlThenHang, &["db"]),
    ("t/lost@1", Act::SqlThenLost, &["db"]),
    ("t/hold@1", Act::SqlThenWait, &["db"]),
    ("t/pay-http@1", Act::SqlThenWait, &["db", "http"]),
    ("t/queue@1", Act::Sql, &["queue"]),
    ("t/http@1", Act::Sql, &["network"]),
];

impl Nodes {
    fn new() -> Self {
        let calls = NODES.iter().map(|(id, ..)| (*id, Arc::default())).collect();
        Self {
            calls,
            ..Self::default()
        }
    }

    fn calls(&self, id: &str) -> u32 {
        self.calls[id].load(Ordering::SeqCst)
    }

    fn engine(&self, store: &Arc<SqlStore>, workflow: &Workflow, lease_ms: u64) -> Engine {
        self.engine_apart(store, store, workflow, lease_ms)
    }

    /// The journal in `journal`, the database in `db`: the same store, or two (another database).
    fn engine_apart(
        &self,
        journal: &Arc<SqlStore>,
        db: &Arc<SqlStore>,
        workflow: &Workflow,
        lease_ms: u64,
    ) -> Engine {
        let builder = self.builder(journal, db, workflow, lease_ms);
        builder.build().map_err(|p| p.join("; ")).unwrap().0
    }

    /// The engine's builder, before `build`, for a scenario that adds a workflow.
    fn builder(
        &self,
        journal: &Arc<SqlStore>,
        db: &Arc<SqlStore>,
        workflow: &Workflow,
        lease_ms: u64,
    ) -> EngineBuilder {
        let mut builder = EngineBuilder::new()
            .journal(Arc::clone(journal) as Arc<dyn RunJournal>)
            .sql(Arc::clone(db) as Arc<dyn SqlGateway>)
            .run_lease_ms(lease_ms)
            .workflow("workflows/pay@1", workflow.clone());
        for (id, act, effects) in NODES {
            let mut out = BTreeMap::new();
            out.insert("touched".to_owned(), JsonSchema::kind("integer"));
            let mut contract =
                NodeContract::new(*id, inputs(), JsonSchema::object(out, vec![]).closed());
            contract.effects = effects.iter().map(|e| (*e).to_owned()).collect();
            contract.errors = vec!["boom".to_owned(), CODE_SQL_EXPECT_FAILED.to_owned()];
            if matches!(act, Act::SqlThenRefuse) {
                contract.errors.push("refused".to_owned());
                contract.keeps_writes = vec!["refused".to_owned()];
            }
            builder = builder.node(Arc::new(TestNode {
                contract,
                act: *act,
                calls: Arc::clone(&self.calls[id]),
                hang: Arc::clone(&self.hang),
                probes: self.probes.clone(),
            }));
        }
        builder
    }
}

/// The inputs of every test node: the lists it runs.
fn inputs() -> JsonSchema {
    let mut props = BTreeMap::new();
    props.insert("statements".to_owned(), JsonSchema::kind("array"));
    props.insert("then".to_owned(), JsonSchema::kind("array"));
    props.insert("waitMs".to_owned(), JsonSchema::kind("integer"));
    JsonSchema::object(props, vec![])
}

/// The lease of the runs the crash scenarios kill. Long enough that a slow renewal on a busy
/// machine never stops a run before its "death" (a third of it between renewals); short enough
/// that the replay can take the run over soon after.
const LEASE_MS: u64 = 1_500;

/// The run is still held by the execution that "died": `lease_lost` when the replay finds it
/// so, `run_retrying` when it lost the lease to it on the way.
fn still_held(err: &BlokError) -> bool {
    err.code == "lease_lost" || err.code == "run_retrying"
}

/// Resumes `run` once the lease of the execution that "died" has run out. A renewal it had in
/// flight can still land after the death, so the replay retries while the run is held, instead
/// of trusting a fixed sleep (BLOK-207).
async fn resume(engine: &Engine, run: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(LEASE_MS * 6);
    loop {
        match engine.resume_run(run).await {
            Err(err) if still_held(&err) && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(LEASE_MS / 10)).await;
            }
            out => return out.unwrap(),
        }
    }
}

fn run_opts(run_id: &str) -> CallOptions {
    CallOptions {
        run_id: Some(run_id.to_owned()),
        ..CallOptions::default()
    }
}

/// A call whose caller waits for the answer, as an http request does (ADR 0059).
fn waited(run_id: &str) -> CallOptions {
    CallOptions {
        caller_waits: true,
        ..run_opts(run_id)
    }
}

/// One statement, optionally with `expect`.
fn st(sql: &str, expect: Option<u64>) -> Value {
    match expect {
        Some(rows) => json!({ "sql": sql, "params": [], "expect": { "rows": rows } }),
        None => json!({ "sql": sql, "params": [] }),
    }
}

fn step(name: &str, node: &str, statements: Vec<Value>) -> Value {
    json!({ "name": name, "node": node, "inputs": { "statements": statements } })
}

fn workflow(steps: Vec<Value>) -> Workflow {
    serde_json::from_value(json!({ "name": "pay", "version": "1.0.0", "steps": steps })).unwrap()
}

fn tx(steps: Vec<Value>) -> Value {
    json!({ "transaction": "pay", "steps": steps })
}

/// A table of accounts `a` (100) and `b` (0), its name unique to the scenario.
async fn accounts(store: &SqlStore, table: &str) {
    store
        .run(&[
            stmt(&format!("DROP TABLE IF EXISTS {table}")),
            stmt(&format!(
                "CREATE TABLE {table} (id TEXT PRIMARY KEY, balance BIGINT NOT NULL)"
            )),
            stmt(&format!(
                "INSERT INTO {table} (id, balance) VALUES ('a', 100), ('b', 0)"
            )),
        ])
        .await
        .unwrap();
}

fn stmt(sql: &str) -> SqlStatement {
    serde_json::from_value(st(sql, None)).unwrap()
}

async fn balances(store: &SqlStore, table: &str) -> (i64, i64) {
    let rows = store
        .run(&[stmt(&format!(
            "SELECT id, balance FROM {table} ORDER BY id"
        ))])
        .await
        .unwrap()
        .remove(0)
        .rows;
    let at = |i: usize| rows[i]["balance"].as_i64().unwrap();
    (at(0), at(1))
}

fn debit(table: &str) -> Value {
    step(
        "debit",
        "t/debit@1",
        vec![st(
            &format!("UPDATE {table} SET balance = balance - 10 WHERE id = 'a'"),
            Some(1),
        )],
    )
}

fn credit(table: &str) -> Value {
    step(
        "credit",
        "t/credit@1",
        vec![st(
            &format!("UPDATE {table} SET balance = balance + 10 WHERE id = 'b'"),
            Some(1),
        )],
    )
}

/// Every scenario against one database; `open` is a fresh connection, as a restarted process.
async fn all_scenarios<F, Fut>(open: F, tag: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    blocks_side_by_side_both_commit(&open, &format!("{tag}_side")).await;
    a_failing_third_step_undoes_the_first_two(&open, &format!("{tag}_fail")).await;
    a_crash_after_a_step_wrote_never_writes_twice(&open, &format!("{tag}_lone")).await;
    a_crash_mid_block_replays_it_whole(&open, &format!("{tag}_crash")).await;
    a_crash_after_commit_never_runs_the_block_again(&open, &format!("{tag}_after")).await;
    a_failed_expect_rolls_back_its_list(&open, &format!("{tag}_expect")).await;
    a_failed_list_leaves_the_block_usable(&open, &format!("{tag}_try")).await;
    a_read_node_sees_the_block_and_cannot_write(&open, &format!("{tag}_read")).await;
    effects_a_rollback_cannot_undo_are_refused(&open, &format!("{tag}_fx")).await;
    a_touch_writes_without_a_journaled_run(&open, &format!("{tag}_touch")).await;
    a_refusal_that_keeps_its_writes_keeps_them_once(&open, &format!("{tag}_keep")).await;
    a_kept_refusal_is_replayed_not_written_again(&open, &format!("{tag}_kept")).await;
    a_waited_for_single_commit_needs_no_journal(&open, &format!("{tag}_once")).await;
    let calls = format!("{tag}_calls");
    Box::pin(a_reader_called_before_the_commit_needs_no_journal(
        &open, &calls,
    ))
    .await;
    a_single_commit_cut_short_leaves_nothing(&open, &format!("{tag}_cut")).await;
    a_single_commit_that_may_pass_goes_on_as_a_durable_run(&open, &format!("{tag}_pass")).await;
    a_commit_with_no_answer_is_never_run_again(&open, &format!("{tag}_lost")).await;
    an_unwinding_run_never_runs_the_failed_step_again(&open, &format!("{tag}_unwind")).await;
}

async fn a_failing_third_step_undoes_the_first_two<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let store = open().await;
    accounts(&store, table).await;
    let nodes = Nodes::new();
    let third = json!({ "name": "third", "node": "t/boom@1" });

    // Before ADR 0027 the block was only a scope: the same steps leave the money moved.
    let loose = workflow(vec![debit(table), credit(table), third.clone()]);
    let engine = nodes.engine(&store, &loose, 30_000);
    let run = format!("{table}_loose");
    let err = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
    assert_eq!(err.await.unwrap_err().code, "boom");
    assert_eq!(balances(&store, table).await, (90, 10));

    accounts(&store, table).await;
    let atomic = workflow(vec![tx(vec![debit(table), credit(table), third])]);
    let engine = nodes.engine(&store, &atomic, 30_000);
    let run = format!("{table}_atomic");
    let err = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
    assert_eq!(err.await.unwrap_err().code, "boom");
    assert_eq!(
        balances(&store, table).await,
        (100, 0),
        "the block rolled back"
    );
    assert_eq!(store.get_step(&run, "t0:debit").await.unwrap(), None);
    assert_eq!(store.get_step(&run, "t0:__committed").await.unwrap(), None);
    // The history still shows what ran.
    let kinds: Vec<(String, RunEventKind)> = store
        .list_events(&run)
        .await
        .unwrap()
        .into_iter()
        .map(|e| (e.step_key, e.kind))
        .collect();
    assert!(kinds.contains(&("t0:debit".to_owned(), RunEventKind::Started)));
    assert!(kinds.contains(&("t0:third".to_owned(), RunEventKind::Failed)));
}

/// A1: a step's `ctx.sql` writes and its journal row commit together. A process that dies after
/// the step wrote, before its row, leaves nothing: the replay writes once. With the journal in
/// another store (as before ADR 0027, or another database), the same death writes twice.
async fn a_crash_after_a_step_wrote_never_writes_twice<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let charge = st(
        &format!("UPDATE {table} SET balance = balance + 1 WHERE id = 'b'"),
        Some(1),
    );
    let wf = workflow(vec![step("charge", "t/charge@1", vec![charge])]);
    for (apart, after_crash, after_replay) in [(true, 1, 2), (false, 0, 1)] {
        let nodes = Nodes::new();
        let run = format!("{table}_{apart}");
        let journal = open().await;
        {
            let db = if apart {
                open().await
            } else {
                Arc::clone(&journal)
            };
            accounts(&db, table).await;
            nodes.hang.store(true, Ordering::SeqCst);
            let engine = nodes.engine_apart(&journal, &db, &wf, LEASE_MS);
            let call = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
            let died = tokio::time::timeout(Duration::from_millis(500), call).await;
            assert!(!matches!(died, Ok(Ok(_))), "{died:?}");
        }
        drop(journal);
        let store = open().await;
        assert_eq!(
            balances(&store, table).await,
            (100, after_crash),
            "apart: {apart}"
        );
        nodes.hang.store(false, Ordering::SeqCst);
        resume(&nodes.engine(&store, &wf, LEASE_MS), &run).await;
        assert_eq!(
            balances(&store, table).await,
            (100, after_replay),
            "apart: {apart}"
        );
        assert_eq!(nodes.calls("t/charge@1"), 2);
    }
}

async fn a_crash_mid_block_replays_it_whole<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let wf = workflow(vec![tx(vec![
        debit(table),
        credit(table),
        json!({ "name": "third", "node": "t/hang@1" }),
    ])]);
    let nodes = Nodes::new();
    let run = format!("{table}_run");
    {
        let store = open().await;
        accounts(&store, table).await;
        nodes.hang.store(true, Ordering::SeqCst);
        let engine = nodes.engine(&store, &wf, LEASE_MS);
        let call = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
        // The process dies inside the block, after two writes. On SQLite the block holds the
        // one connection, so the lease cannot renew: a run that stops on it is a death too.
        let died = tokio::time::timeout(Duration::from_millis(500), call).await;
        assert!(!matches!(died, Ok(Ok(_))), "{died:?}");
        assert_eq!(nodes.calls("t/credit@1"), 1);
    }
    let store = open().await;
    assert_eq!(
        balances(&store, table).await,
        (100, 0),
        "nothing half-applied"
    );
    nodes.hang.store(false, Ordering::SeqCst);
    resume(&nodes.engine(&store, &wf, LEASE_MS), &run).await;
    assert_eq!(balances(&store, table).await, (90, 10), "applied once");
    assert_eq!(nodes.calls("t/debit@1"), 2, "the block ran again whole");
    let status = store.get_run(&run).await.unwrap().unwrap().status;
    assert_eq!(status, RunStatus::Completed);
}

async fn a_crash_after_commit_never_runs_the_block_again<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let wf = workflow(vec![
        tx(vec![debit(table), credit(table)]),
        json!({ "name": "after", "node": "t/hang@1" }),
    ]);
    let nodes = Nodes::new();
    let run = format!("{table}_run");
    {
        let store = open().await;
        accounts(&store, table).await;
        nodes.hang.store(true, Ordering::SeqCst);
        let engine = nodes.engine(&store, &wf, LEASE_MS);
        let call = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
        let died = tokio::time::timeout(Duration::from_millis(500), call).await;
        assert!(!matches!(died, Ok(Ok(_))), "{died:?}");
    }
    let store = open().await;
    assert_eq!(
        balances(&store, table).await,
        (90, 10),
        "the block committed"
    );
    nodes.hang.store(false, Ordering::SeqCst);
    let out = resume(&nodes.engine(&store, &wf, LEASE_MS), &run).await;
    assert_eq!(out, json!({ "touched": 0 }));
    assert_eq!(balances(&store, table).await, (90, 10), "never twice");
    assert_eq!(nodes.calls("t/debit@1"), 1, "replayed from the journal");
    assert_eq!(nodes.calls("t/hang@1"), 2);
}

/// Takes 10 from account `a`.
fn spend(table: &str) -> Value {
    let sql = format!("UPDATE {table} SET balance = balance - 10 WHERE id = 'a'");
    st(&sql, Some(1))
}

/// A step that fails with an error its contract lists in `keepsWrites` commits what it wrote
/// (BLOK-236: a counted login try); any other error of the same step rolls it back, a block
/// around it still rolls back whole, and a replay answers the refusal without writing again.
async fn a_refusal_that_keeps_its_writes_keeps_them_once<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let store = open().await;
    accounts(&store, table).await;
    let nodes = Nodes::new();
    let refuse = step("try", "t/refuse@1", vec![spend(table)]);
    let mut boom = refuse.clone();
    boom["inputs"]["then"] = json!([]);
    let cases = [
        ("kept", refuse.clone(), "refused", 90),
        ("rolled", boom, "boom", 90),
        ("block", tx(vec![refuse.clone()]), "refused", 90),
    ];
    for (name, entry, code, left) in cases {
        let engine = nodes.engine(&store, &workflow(vec![entry]), LEASE_MS);
        let run = format!("{table}_{name}");
        let call = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
        assert_eq!(call.await.unwrap_err().code, code, "{name}");
        assert_eq!(balances(&store, table).await, (left, 0), "{name}");
    }
}

/// `onError` runs after a kept refusal, and the process dies in it: the replay reads the refusal.
async fn a_kept_refusal_is_replayed_not_written_again<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let store = open().await;
    accounts(&store, table).await;
    let nodes = Nodes::new();
    let mut handled = step("try", "t/refuse@1", vec![spend(table)]);
    handled["onError"] = json!([{ "name": "wait", "node": "t/hang@1" }]);
    let wf = workflow(vec![handled]);
    let run = format!("{table}_replay");
    {
        nodes.hang.store(true, Ordering::SeqCst);
        let engine = nodes.engine(&store, &wf, LEASE_MS);
        let call = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
        let died = tokio::time::timeout(Duration::from_millis(500), call).await;
        assert!(!matches!(died, Ok(Ok(_))), "{died:?}");
    }
    assert_eq!(balances(&store, table).await, (90, 0));
    nodes.hang.store(false, Ordering::SeqCst);
    let engine = nodes.engine(&store, &wf, LEASE_MS);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(LEASE_MS * 6);
    let ended = loop {
        let err = engine.resume_run(&run).await.unwrap_err();
        if !still_held(&err) || tokio::time::Instant::now() > deadline {
            break err;
        }
        tokio::time::sleep(Duration::from_millis(LEASE_MS / 10)).await;
    };
    assert_eq!(ended.code, "refused");
    assert_eq!(nodes.calls("t/hang@1"), 2, "onError ran again");
    assert_eq!(balances(&store, table).await, (90, 0), "written once");
    assert_eq!(nodes.calls("t/refuse@1"), 1);
}

/// ADR 0059: a run whose one change is one commit writes no journal when its caller waits; the
/// same workflow called by anyone else, or changing something after that commit, still does.
async fn a_waited_for_single_commit_needs_no_journal<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let store = open().await;
    let nodes = Nodes::new();
    let lone = workflow(vec![debit(table)]);
    let block = workflow(vec![tx(vec![debit(table), credit(table)])]);
    let twice = workflow(vec![debit(table), credit(table)]);
    let cases = [
        ("lone", &lone, true, false, (90, 0)),
        ("block", &block, true, false, (90, 10)),
        ("twice", &twice, true, true, (90, 10)),
        ("unwaited", &lone, false, true, (90, 0)),
    ];
    for (name, wf, waits, journaled, after) in cases {
        accounts(&store, table).await;
        let run = format!("{table}_{name}");
        let opts = if waits { waited(&run) } else { run_opts(&run) };
        let engine = nodes.engine(&store, wf, 30_000);
        let out = engine.call_with_options("workflows/pay@1", json!({}), opts);
        out.await.unwrap();
        assert_eq!(balances(&store, table).await, after, "{name}");
        let kept = store.get_run(&run).await.unwrap().is_some();
        assert_eq!(kept, journaled, "{name}");
    }
    // A refusal rolls its writes back and answers its own error, still with no run.
    accounts(&store, table).await;
    let boom = json!({ "name": "third", "node": "t/boom@1" });
    let refused = workflow(vec![tx(vec![debit(table), boom])]);
    let run = format!("{table}_refused");
    let engine = nodes.engine(&store, &refused, 30_000);
    let err = engine.call_with_options("workflows/pay@1", json!({}), waited(&run));
    assert_eq!(err.await.unwrap_err().code, "boom");
    assert_eq!(balances(&store, table).await, (100, 0));
    assert!(store.get_run(&run).await.unwrap().is_none());
}

/// BLOK-383: calling a workflow that only reads before the commit asks for no journal either.
async fn a_reader_called_before_the_commit_needs_no_journal<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let store = open().await;
    let nodes = Nodes::new();
    accounts(&store, table).await;
    let looks: Workflow = serde_json::from_value(json!({
        "name": "look", "steps": [{ "name": "m", "node": "data/map@1", "inputs": { "value": 1 } }],
        "result": "${m.value}"
    }))
    .unwrap();
    let caller = workflow(vec![
        json!({ "name": "seen", "node": "workflows/look@1" }),
        debit(table),
    ]);
    let run = format!("{table}_calls_a_reader");
    let builder = nodes.builder(&store, &store, &caller, 30_000);
    let engine = builder.workflow("workflows/look@1", looks).build();
    let engine = engine.map_err(|p| p.join("; ")).unwrap().0;
    let out = engine.call_with_options("workflows/pay@1", json!({}), waited(&run));
    out.await.unwrap();
    assert_eq!(balances(&store, table).await, (90, 0));
    assert!(store.get_run(&run).await.unwrap().is_none());
}

/// The process dies after the step wrote and before its commit: nothing stays.
async fn a_single_commit_cut_short_leaves_nothing<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let sql = format!("UPDATE {table} SET balance = balance + 1 WHERE id = 'b'");
    let wf = workflow(vec![step("charge", "t/charge@1", vec![st(&sql, Some(1))])]);
    let nodes = Nodes::new();
    {
        let store = open().await;
        accounts(&store, table).await;
        nodes.hang.store(true, Ordering::SeqCst);
        let engine = nodes.engine(&store, &wf, LEASE_MS);
        let call = engine.call_with_options("workflows/pay@1", json!({}), waited(table));
        let died = tokio::time::timeout(Duration::from_millis(500), call).await;
        assert!(died.is_err(), "{died:?}");
    }
    let store = open().await;
    assert_eq!(balances(&store, table).await, (100, 0));
    assert!(store.get_run(table).await.unwrap().is_none());
}

/// A passing failure (a lost worker) with nothing committed: the run goes on as a durable one,
/// which writes once and leaves its row.
async fn a_single_commit_that_may_pass_goes_on_as_a_durable_run<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let sql = format!("UPDATE {table} SET balance = balance + 1 WHERE id = 'b'");
    let wf = workflow(vec![step("charge", "t/lost@1", vec![st(&sql, Some(1))])]);
    let store = open().await;
    accounts(&store, table).await;
    let nodes = Nodes::new();
    nodes.hang.store(true, Ordering::SeqCst);
    let engine = nodes.engine(&store, &wf, 30_000);
    let out = engine.call_with_options("workflows/pay@1", json!({}), waited(table));
    out.await.unwrap();
    assert_eq!(nodes.calls("t/lost@1"), 2);
    assert_eq!(balances(&store, table).await, (100, 1), "written once");
    let run = store.get_run(table).await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Completed);
}

/// A database whose commits land and whose answers are lost.
struct Unanswered(Arc<SqlStore>);
struct UnansweredTx(Arc<dyn SqlTransaction>);

#[async_trait]
impl SqlGateway for Unanswered {
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        SqlGateway::run(self.0.as_ref(), statements).await
    }
    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.0.read(statements).await
    }
    async fn begin(&self) -> Result<Arc<dyn SqlTransaction>, BlokError> {
        Ok(Arc::new(UnansweredTx(self.0.begin().await?)))
    }
}

#[async_trait]
impl SqlTransaction for UnansweredTx {
    async fn run(
        &self,
        statements: &[SqlStatement],
        read_only: bool,
    ) -> Result<Vec<SqlResult>, BlokError> {
        self.0.run(statements, read_only).await
    }
    async fn commit(&self, journal: Option<(&Fence, &BlockJournal)>) -> Result<(), BlokError> {
        self.0.commit(journal).await?;
        let gone = BlokError::new("store_sql_error", "eof", "db", ErrorCategory::Dependency);
        Err(lost_answer(gone.with_retryable(true)))
    }
    async fn rollback(&self) -> Result<(), BlokError> {
        self.0.rollback().await
    }
}

/// Nobody can tell whether the commit landed, so the run ends with an error that says so and is
/// not started again: a second write is worse than an honest answer.
async fn a_commit_with_no_answer_is_never_run_again<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let store = open().await;
    for wf in [
        workflow(vec![debit(table)]),
        workflow(vec![tx(vec![debit(table)])]),
    ] {
        accounts(&store, table).await;
        let nodes = Nodes::new();
        let builder = nodes.builder(&store, &store, &wf, 30_000);
        let builder = builder.sql(Arc::new(Unanswered(Arc::clone(&store))));
        let engine = builder.build().map_err(|p| p.join("; ")).unwrap().0;
        let call = engine.call_with_options("workflows/pay@1", json!({}), waited(table));
        let err = call.await.unwrap_err();
        assert_eq!(err.code, CODE_WRITE_OUTCOME_UNKNOWN);
        assert!(!err.retryable);
        assert_eq!(nodes.calls("t/debit@1"), 1);
        assert_eq!(balances(&store, table).await, (90, 0), "written once");
        assert!(store.get_run(table).await.unwrap().is_none());
    }
}

/// BLOK-253: the process dies while the run undoes its steps. The resume finishes the undos and
/// runs neither a failed step that writes the database nor a failed block again.
async fn an_unwinding_run_never_runs_the_failed_step_again<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let boom = step("fail", "t/boom@1", vec![]);
    for (kind, failing) in [("alone", boom.clone()), ("block", tx(vec![boom]))] {
        let nodes = Nodes::new();
        let store = open().await;
        let mut paid = step("pay", "t/sql@1", vec![]);
        paid["undo"] = json!([step("refund", "t/hang@1", vec![])]);
        let wf = workflow(vec![paid, failing]);
        let run = format!("unwind_{table}_{kind}");
        nodes.hang.store(true, Ordering::SeqCst);
        let first = nodes.engine(&store, &wf, LEASE_MS);
        let id = run.clone();
        let dying = tokio::spawn(async move {
            let call = first.call_with_options("workflows/pay@1", json!({}), run_opts(&id));
            call.await
        });
        while nodes.calls("t/hang@1") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        dying.abort();
        nodes.hang.store(false, Ordering::SeqCst);
        let second = nodes.engine(&store, &wf, LEASE_MS);
        let err = loop {
            match second.resume_run(&run).await {
                Err(err) if still_held(&err) => {
                    tokio::time::sleep(Duration::from_millis(LEASE_MS / 10)).await;
                }
                ended => break ended.unwrap_err(),
            }
        };
        assert_eq!(err.code, "boom", "{kind}: {err:?}");
        assert_eq!(nodes.calls("t/boom@1"), 1, "{kind}: it ran again");
        assert_eq!(nodes.calls("t/hang@1"), 2, "{kind}: the undo finished");
        let ended = store.get_run(&run).await.unwrap().unwrap();
        assert_eq!(ended.status, RunStatus::Compensated, "{kind}");
    }
}

async fn a_failed_expect_rolls_back_its_list<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let store = open().await;
    accounts(&store, table).await;
    let guarded = |amount: i64| {
        st(
            &format!(
                "UPDATE {table} SET balance = balance - {amount} WHERE id = 'a' AND balance >= {amount}"
            ),
            Some(1),
        )
    };
    let credit_b = st(
        &format!("UPDATE {table} SET balance = balance + 1000 WHERE id = 'b'"),
        Some(1),
    );
    let list: Vec<SqlStatement> =
        serde_json::from_value(json!([credit_b.clone(), guarded(1000)])).unwrap();
    let err = store.run(&list).await.unwrap_err();
    assert_eq!(err.code, CODE_SQL_EXPECT_FAILED);
    assert!(!err.retryable);
    assert_eq!(
        balances(&store, table).await,
        (100, 0),
        "the credit rolled back"
    );

    // SQLite reports a SELECT with the last write's count: a guard must not pass on it.
    let select = st(
        &format!("SELECT id FROM {table} WHERE balance > 1000"),
        Some(1),
    );
    let list: Vec<SqlStatement> = serde_json::from_value(json!([credit_b, select])).unwrap();
    assert_eq!(
        store.run(&list).await.unwrap_err().code,
        CODE_SQL_EXPECT_FAILED
    );
    assert_eq!(balances(&store, table).await, (100, 0));

    let list: Vec<SqlStatement> = serde_json::from_value(json!([guarded(30)])).unwrap();
    assert_eq!(store.run(&list).await.unwrap()[0].rows_affected, 1);
    assert_eq!(balances(&store, table).await, (70, 0));

    // In a block, the failed guard fails its step and rolls the whole block back.
    let wf = workflow(vec![tx(vec![
        credit(table),
        step("guard", "t/sql@1", vec![guarded(1000)]),
    ])]);
    let engine = Nodes::new().engine(&store, &wf, 30_000);
    let run = format!("{table}_run");
    let err = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
    assert_eq!(err.await.unwrap_err().code, CODE_SQL_EXPECT_FAILED);
    assert_eq!(balances(&store, table).await, (70, 0));
}

async fn a_failed_list_leaves_the_block_usable<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let store = open().await;
    accounts(&store, table).await;
    // A handler that catches a failed list goes on in the same transaction, on Postgres too.
    let attempt = json!({
        "name": "attempt",
        "node": "t/try@1",
        "inputs": {
            "statements": [
                st(&format!("UPDATE {table} SET balance = balance + 5 WHERE id = 'b'"), None),
                st(&format!("INSERT INTO {table} (id, balance) VALUES ('a', 1)"), None),
            ],
            "then": [st(&format!("UPDATE {table} SET balance = balance + 7 WHERE id = 'b'"), Some(1))],
        },
    });
    let wf = workflow(vec![tx(vec![debit(table), attempt])]);
    let engine = Nodes::new().engine(&store, &wf, 30_000);
    let run = format!("{table}_run");
    engine
        .call_with_options("workflows/pay@1", json!({}), run_opts(&run))
        .await
        .unwrap();
    assert_eq!(
        balances(&store, table).await,
        (90, 7),
        "the failed list left nothing"
    );
}

async fn a_read_node_sees_the_block_and_cannot_write<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let store = open().await;
    accounts(&store, table).await;
    let read = step(
        "read",
        "t/read@1",
        vec![st(
            &format!("SELECT balance FROM {table} WHERE id = 'a' AND balance = 90"),
            Some(1),
        )],
    );
    let wf = workflow(vec![tx(vec![debit(table), read, credit(table)])]);
    let engine = Nodes::new().engine(&store, &wf, 30_000);
    let run = format!("{table}_run");
    engine
        .call_with_options("workflows/pay@1", json!({}), run_opts(&run))
        .await
        .unwrap();
    assert_eq!(balances(&store, table).await, (90, 10));

    let write = step(
        "write",
        "t/read@1",
        vec![st(
            &format!("UPDATE {table} SET balance = 0 WHERE id = 'a'"),
            None,
        )],
    );
    let wf = workflow(vec![tx(vec![write, credit(table)])]);
    let engine = Nodes::new().engine(&store, &wf, 30_000);
    let run = format!("{table}_write");
    let call = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
    assert!(
        call.await.is_err(),
        "a db.read node cannot write in a block"
    );
    // The refused write left no read-only connection behind.
    assert_eq!(balances(&store, table).await, (90, 10));
    let wf = workflow(vec![tx(vec![credit(table)])]);
    let engine = Nodes::new().engine(&store, &wf, 30_000);
    let run = format!("{table}_after");
    engine
        .call_with_options("workflows/pay@1", json!({}), run_opts(&run))
        .await
        .unwrap();
    assert_eq!(balances(&store, table).await, (90, 20));
}

/// CORE-40: a run that reads and touches writes, and leaves no run in the journal; inside a block
/// the touch commits with it.
async fn a_touch_writes_without_a_journaled_run<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let store = open().await;
    accounts(&store, table).await;
    let touch = || {
        let sql = format!("UPDATE {table} SET balance = balance + 1 WHERE id = 'b'");
        step("touch", "t/touch@1", vec![st(&sql, Some(1))])
    };
    let run = format!("{table}_run");
    let engine = Nodes::new().engine(&store, &workflow(vec![touch()]), 30_000);
    let call = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
    call.await.unwrap();
    assert_eq!(balances(&store, table).await, (100, 1));
    assert!(store.get_run(&run).await.unwrap().is_none());

    let block = workflow(vec![tx(vec![debit(table), touch()])]);
    let engine = Nodes::new().engine(&store, &block, 30_000);
    let run = format!("{table}_block");
    let call = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
    call.await.unwrap();
    assert_eq!(balances(&store, table).await, (90, 2));
    assert!(store.get_run(&run).await.unwrap().is_some());
}

async fn effects_a_rollback_cannot_undo_are_refused<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let store = open().await;
    accounts(&store, table).await;
    // `blokctl check` refuses every effect but the database inside a block before anything runs...
    let nodes = Nodes::new();
    for node in ["t/http@1", "t/queue@1"] {
        let wf = workflow(vec![tx(vec![debit(table), step("call", node, vec![])])]);
        let built = nodes.builder(&store, &store, &wf, 30_000).build();
        let problems = built.err().unwrap().join("; ");
        assert!(
            problems.contains("which cannot run inside a transaction block"),
            "{problems}"
        );
    }

    // ...and the engine refuses at run time one a sub-workflow brings in, which the check does
    // not see.
    let sub = workflow(vec![step("enqueue", "t/queue@1", vec![])]);
    let wf = workflow(vec![tx(vec![
        debit(table),
        json!({ "name": "sub", "node": "workflows/enqueue@1" }),
    ])]);
    let builder = nodes.builder(&store, &store, &wf, 30_000);
    let built = builder.workflow("workflows/enqueue@1", sub).build();
    let engine = built.map_err(|p| p.join("; ")).unwrap().0;
    let run = format!("{table}_run");
    let err = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
    assert_eq!(err.await.unwrap_err().code, "transaction_effect");
    assert_eq!(balances(&store, table).await, (100, 0));
}

/// Two blocks in the branches of one `parallel` are two transactions: each writes and leaves its
/// own mark in the journal (BLOK-461).
async fn blocks_side_by_side_both_commit<F, Fut>(open: &F, table: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let store = open().await;
    accounts(&store, table).await;
    let credit = step(
        "credit",
        "t/credit@1",
        vec![st(
            &format!("UPDATE {table} SET balance = balance + 10 WHERE id = 'b'"),
            Some(1),
        )],
    );
    let blocks = json!({ "parallel": [tx(vec![debit(table)]), tx(vec![credit])] });
    let nodes = Nodes::new();
    let engine = nodes.engine(
        &store,
        &workflow(vec![blocks, step("end", "t/touch@1", vec![])]),
        30_000,
    );
    let run = format!("{table}_run");
    let ran = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
    ran.await.unwrap();
    assert_eq!(balances(&store, table).await, (90, 10));
}

/// A tag no earlier test run used: run ids and tables stay apart across runs on one database.
fn fresh(db: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    format!("{db}{}", now.as_millis() % 100_000_000)
}

#[tokio::test]
async fn sqlite_transaction_blocks_are_all_or_nothing() {
    let dir = std::env::temp_dir().join(format!("blok-tx-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.join("tx.sqlite").display());
    tokio::time::timeout(
        Duration::from_mins(1),
        all_scenarios(
            || {
                let url = url.clone();
                async move { Arc::new(SqlStore::connect(&url).await.unwrap()) }
            },
            &fresh("sq"),
        ),
    )
    .await
    .expect("a scenario deadlocked on SQLite's one connection");
}

#[tokio::test]
async fn postgres_transaction_blocks_are_all_or_nothing_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    tokio::time::timeout(
        Duration::from_mins(1),
        all_scenarios(
            || {
                let dsn = dsn.clone();
                async move { Arc::new(SqlStore::connect(&dsn).await.unwrap()) }
            },
            &fresh("pg"),
        ),
    )
    .await
    .expect("a scenario hung on Postgres");
}

/// What ADR 0027 costs (its Numbers): a block and lone steps against the same steps with the
/// journal in a second store, which is how steps ran before it; then a connection held for a
/// node's duration, under 64 runs at once.
/// `cargo test -p blok-store-sql --test tx_block -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "a measurement, run by hand"]
async fn transaction_block_cost() {
    let dir = std::env::temp_dir().join(format!("blok-tx-cost-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.join("cost.sqlite").display());
    let open = || async { Arc::new(SqlStore::connect(&url).await.unwrap()) };
    measure("sqlite", open().await, open().await).await;
    if let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") {
        let open = || async { Arc::new(SqlStore::connect(&dsn).await.unwrap()) };
        measure("postgres", open().await, open().await).await;
    }
}

/// Runs every shape in turn, so a drift of the machine hits all alike; prints p50/p95/mean.
async fn measure(db: &str, store: Arc<SqlStore>, apart: Arc<SqlStore>) {
    const WARMUP: usize = 30;
    const RUNS: usize = 300;
    let table = fresh(&format!("t_{db}_cost"));
    accounts(&store, &table).await;
    let nodes = Nodes::new();
    let steps = workflow(vec![debit(&table), credit(&table)]);
    let block = workflow(vec![tx(vec![debit(&table), credit(&table)])]);
    let shapes = [
        (
            "steps, journal apart (before)",
            nodes.engine_apart(&apart, &store, &steps, 30_000),
        ),
        (
            "steps, each its own tx",
            nodes.engine(&store, &steps, 30_000),
        ),
        ("transaction block", nodes.engine(&store, &block, 30_000)),
    ];
    let mut times = vec![Vec::new(); shapes.len()];
    for i in 0..WARMUP + RUNS {
        for (at, (_, engine)) in shapes.iter().enumerate() {
            let run = format!("{table}_{at}_{i}");
            let start = std::time::Instant::now();
            let call = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
            call.await.unwrap();
            if i >= WARMUP {
                times[at].push(start.elapsed());
            }
        }
    }
    for ((label, _), mut took) in shapes.iter().zip(times) {
        took.sort();
        let mean = took.iter().sum::<Duration>() / u32::try_from(took.len()).unwrap();
        let (p50, p95) = (took[took.len() / 2], took[took.len() * 95 / 100]);
        println!("{db} {label}: p50 {p50:?} p95 {p95:?} mean {mean:?} ({RUNS} runs)");
    }
    held(db, &store, &apart, &table).await;
}

/// 256 runs, 64 at once, of one step that writes then waits 20 ms: before, the connection goes
/// back after the write; now it stays with the step until its commit. Each run writes its own row,
/// or all write one hot row, whose lock now also lasts until the commit.
async fn held(db: &str, store: &Arc<SqlStore>, apart: &Arc<SqlStore>, table: &str) {
    use futures::StreamExt;
    let log = format!("{table}_log");
    store
        .run(&[stmt(&format!("CREATE TABLE {log} (v BIGINT NOT NULL)"))])
        .await
        .unwrap();
    let writes = [
        ("own row", format!("INSERT INTO {log} (v) VALUES (1)")),
        (
            "hot row",
            format!("UPDATE {table} SET balance = balance + 1 WHERE id = 'b'"),
        ),
    ];
    let nodes = Nodes::new();
    for (rows, write) in writes {
        let hold = json!({ "name": "hold", "node": "t/hold@1",
            "inputs": { "statements": [st(&write, Some(1))], "waitMs": 20 } });
        let wf = workflow(vec![hold]);
        let shapes = [
            (
                "journal apart (before)",
                nodes.engine_apart(apart, store, &wf, 30_000),
            ),
            ("own tx", nodes.engine(store, &wf, 30_000)),
        ];
        for (label, engine) in &shapes {
            let start = std::time::Instant::now();
            let runs = futures::stream::iter(0..256).map(|i| {
                let run = format!("{table}_held_{rows}_{label}_{i}");
                engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run))
            });
            let done: Vec<_> = runs.buffer_unordered(64).collect().await;
            assert!(done.iter().all(Result::is_ok));
            let took = start.elapsed();
            let rate = 256.0 / took.as_secs_f64();
            println!("{db} held 20 ms, 64 at once, {rows}, {label}: {took:?} ({rate:.0} runs/s)");
        }
    }
}

/// Pool pressure under a step's own transaction: runs at once of one durable `db` step that writes
/// its own row then waits, on a Postgres pool of 8 and of 32 (`serve` opens 10). Prints p50/p99
/// per run, the p99 of the step's first `ctx.sql` (its wait for a connection) and failed runs.
#[tokio::test]
#[ignore = "a measurement, run by hand"]
async fn pool_pressure() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    for pool in [8, 32] {
        let open = |size| SqlStore::connect_with_max_connections(&dsn, size);
        let store = Arc::new(open(pool).await.unwrap());
        // Before: the same connections, half for the journal and half for `ctx.sql`.
        let halves = (open(pool / 2).await.unwrap(), open(pool / 2).await.unwrap());
        let halves = (Arc::new(halves.0), Arc::new(halves.1));
        let log = fresh(&format!("t_pool{pool}_"));
        let create = stmt(&format!("CREATE TABLE {log} (v BIGINT NOT NULL)"));
        store.run(&[create]).await.unwrap();
        for (wait_ms, at_once) in [(0, 64), (20, 64), (20, 256), (200, 256)] {
            let insert = st(&format!("INSERT INTO {log} (v) VALUES (1)"), Some(1));
            let hold = json!({ "name": "hold", "node": "t/hold@1",
                "inputs": { "statements": [insert], "waitMs": wait_ms } });
            let wf = workflow(vec![hold]);
            for own_tx in [false, true] {
                let nodes = Nodes::new();
                let engine = if own_tx {
                    nodes.engine(&store, &wf, 30_000)
                } else {
                    nodes.engine_apart(&halves.0, &halves.1, &wf, 30_000)
                };
                let tag = format!("{log}_{wait_ms}_{at_once}_{own_tx}");
                let (took, failed, wall) = at_once_runs(&engine, &tag, 512, at_once).await;
                let sql = std::mem::take(&mut *nodes.probes.sql_took.lock().unwrap());
                let label = if own_tx { "own tx" } else { "before" };
                println!(
                    "pool {pool}, {at_once} at once, step waits {wait_ms} ms, {label}: run p50 {:?} \
                     p99 {:?}, first ctx.sql p50 {:?} p99 {:?}, {:.0} runs/s, failed {failed:?}",
                    pct(&took, 50),
                    pct(&took, 99),
                    pct(&sql, 50),
                    pct(&sql, 99),
                    512.0 / wall.as_secs_f64(),
                );
            }
        }
    }
}

/// `runs` runs of `engine`'s workflow, `at_once` at a time: each one's time, the codes of those
/// that failed, and the time of all.
async fn at_once_runs(
    engine: &Engine,
    tag: &str,
    runs: usize,
    at_once: usize,
) -> (Vec<Duration>, BTreeMap<String, usize>, Duration) {
    use futures::StreamExt;
    let start = std::time::Instant::now();
    let calls = futures::stream::iter(0..runs).map(|i| async move {
        let run = format!("{tag}_{i}");
        let begun = std::time::Instant::now();
        let out = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
        out.await.map(|_| begun.elapsed())
    });
    let done: Vec<_> = calls.buffer_unordered(at_once).collect().await;
    let (mut took, mut failed) = (Vec::new(), BTreeMap::new());
    for one in done {
        match one {
            Ok(time) => took.push(time),
            Err(err) => *failed.entry(err.code).or_insert(0) += 1,
        }
    }
    (took, failed, start.elapsed())
}

fn pct(times: &[Duration], at: usize) -> Duration {
    let mut sorted = times.to_vec();
    sorted.sort();
    sorted
        .get((sorted.len() * at / 100).min(sorted.len().saturating_sub(1)))
        .copied()
        .unwrap_or_default()
}

/// A step whose node also declares `http`: it updates a row, then waits as on a call to a
/// provider. Another writer of that row waits for the step's commit, so for the whole call; with
/// the journal apart (before) the write committed at once. Prints how long that writer waited.
#[tokio::test]
#[ignore = "a measurement, run by hand"]
async fn lock_across_an_outside_call() {
    let dir = std::env::temp_dir().join(format!("blok-tx-lock-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.join("lock.sqlite").display());
    let mut dbs = vec![("sqlite", url)];
    if let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") {
        dbs.push(("postgres", dsn));
    }
    for (db, url) in dbs {
        let store = Arc::new(SqlStore::connect(&url).await.unwrap());
        let apart = Arc::new(SqlStore::connect(&url).await.unwrap());
        let table = fresh(&format!("t_{db}_lock"));
        accounts(&store, &table).await;
        for call_ms in [200, 1_000] {
            let pay = st(
                &format!("UPDATE {table} SET balance = balance + 1 WHERE id = 'b'"),
                Some(1),
            );
            let step = json!({ "name": "pay", "node": "t/pay-http@1",
                "inputs": { "statements": [pay], "waitMs": call_ms } });
            let wf = workflow(vec![step]);
            for own_tx in [false, true] {
                let nodes = Nodes::new();
                let engine = if own_tx {
                    nodes.engine(&store, &wf, 30_000)
                } else {
                    nodes.engine_apart(&apart, &store, &wf, 30_000)
                };
                let run = format!("{table}_{call_ms}_{own_tx}");
                let call = engine.call_with_options("workflows/pay@1", json!({}), run_opts(&run));
                let other = async {
                    nodes.probes.wrote.notified().await;
                    let start = std::time::Instant::now();
                    let same = format!("UPDATE {table} SET balance = balance WHERE id = 'b'");
                    store.run(&[stmt(&same)]).await.unwrap();
                    start.elapsed()
                };
                let (ran, waited) = tokio::join!(call, other);
                ran.unwrap();
                let label = if own_tx {
                    "own tx"
                } else {
                    "journal apart (before)"
                };
                println!(
                    "{db}, call {call_ms} ms, {label}: another writer of the row waited {waited:?}"
                );
            }
        }
    }
}
