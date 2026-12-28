//! BLOK-557: a cron whose only change is one commit keeps no journaled run per tick. Its mark
//! moves in that commit, so a crash before it leaves the tick due and a crash after it never
//! writes twice. Every scenario runs on SQLite, and on Postgres when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    BlockJournal, CODE_WRITE_OUTCOME_UNKNOWN, Clock, ConcurrencyLeaseStore, Engine, EngineBuilder,
    Fence, FixedClock, MetadataRecord, NodeContext, NodeHandler, RunJournal, SqlGateway, SqlResult,
    SqlStatement, SqlTransaction, StudioMetadataStore, SystemClock, TraceQuery, TraceStore,
    lost_answer,
};
use blok_store_sql::SqlStore;
use blok_triggers::{CronJob, CronScheduler, CronTickOutcome};
use serde_json::{Value, json};

/// 2026-03-01T00:00:00Z.
const START: u64 = 1_772_323_200_000;
const SECOND: u64 = 1_000;

/// Runs `input.sql`, then dies there, or loses its worker once, while told to.
#[derive(Clone, Default)]
struct Faults {
    hang: Arc<AtomicBool>,
    lose: Arc<AtomicBool>,
    /// The database stores a commit and its answer never comes.
    mute: Arc<AtomicBool>,
}

/// The app's database, with [`Faults::mute`].
struct Muted(Arc<SqlStore>, Arc<AtomicBool>);
struct MutedTx(Arc<dyn SqlTransaction>, Arc<AtomicBool>);

#[async_trait]
impl SqlGateway for Muted {
    fn store_addr(&self) -> *const () {
        self.0.store_addr()
    }
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        SqlGateway::run(&*self.0, statements).await
    }
    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.0.read(statements).await
    }
    async fn begin(&self) -> Result<Arc<dyn SqlTransaction>, BlokError> {
        let tx = self.0.begin().await?;
        Ok(Arc::new(MutedTx(tx, Arc::clone(&self.1))))
    }
}

#[async_trait]
impl SqlTransaction for MutedTx {
    async fn run(
        &self,
        statements: &[SqlStatement],
        read_only: bool,
    ) -> Result<Vec<SqlResult>, BlokError> {
        self.0.run(statements, read_only).await
    }
    async fn commit(&self, journal: Option<(&Fence, &BlockJournal)>) -> Result<(), BlokError> {
        self.0.commit(journal).await?;
        if self.1.swap(false, Ordering::SeqCst) {
            let gone = BlokError::new("store_sql_error", "eof", "db", ErrorCategory::Dependency);
            return Err(lost_answer(gone.with_retryable(true)));
        }
        Ok(())
    }
    async fn rollback(&self) -> Result<(), BlokError> {
        self.0.rollback().await
    }
}

/// The marks as a replica reads them that looked just before another one wrote the first.
struct Early(Arc<SqlStore>, AtomicBool);

#[async_trait]
impl StudioMetadataStore for Early {
    async fn put(&self, record: &MetadataRecord) -> Result<(), BlokError> {
        self.0.put(record).await
    }
    async fn put_new(&self, record: &MetadataRecord) -> Result<bool, BlokError> {
        self.0.put_new(record).await
    }
    async fn get(&self, namespace: &str, key: &str) -> Result<Option<MetadataRecord>, BlokError> {
        if self.1.swap(false, Ordering::SeqCst) {
            return Ok(None);
        }
        StudioMetadataStore::get(&*self.0, namespace, key).await
    }
    async fn list(&self, namespace: &str) -> Result<Vec<MetadataRecord>, BlokError> {
        self.0.list(namespace).await
    }
    async fn delete(&self, namespace: &str, key: &str) -> Result<bool, BlokError> {
        self.0.delete(namespace, key).await
    }
    async fn replace(&self, was: &Value, record: &MetadataRecord) -> Result<bool, BlokError> {
        self.0.replace(was, record).await
    }
    fn replacing(&self, was: &Value, record: &MetadataRecord) -> Option<SqlStatement> {
        self.0.replacing(was, record)
    }
}

struct Write {
    contract: NodeContract,
    faults: Faults,
}

#[async_trait]
impl NodeHandler for Write {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let sql = input["sql"].as_str().unwrap();
        let done = ctx.sql.as_ref().unwrap().run(&[stmt(sql)]).await?;
        if self.faults.hang.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if self.faults.lose.swap(false, Ordering::SeqCst) {
            let lost = BlokError::new("worker_lost", "gone", "t", ErrorCategory::Dependency);
            return Err(lost.with_retryable(true));
        }
        Ok(json!({ "touched": done[0].rows_affected }))
    }
}

fn stmt(sql: &str) -> SqlStatement {
    serde_json::from_value(json!({ "sql": sql })).unwrap()
}

/// One app: its store, its table and its workflow of one cron.
struct App {
    store: Arc<SqlStore>,
    table: String,
    workflow: String,
    faults: Faults,
}

impl App {
    async fn new(store: Arc<SqlStore>, name: &str) -> Self {
        store.keep_plain_runs(200);
        let table = format!("t_{name}");
        let made = format!("CREATE TABLE {table} (n BIGINT NOT NULL, due BIGINT NOT NULL)");
        let first = format!("INSERT INTO {table} VALUES (0, 1)");
        SqlGateway::run(&*store, &[stmt(&made), stmt(&first)])
            .await
            .unwrap();
        Self {
            store,
            workflow: format!("workflows/{table}@1"),
            table,
            faults: Faults::default(),
        }
    }

    /// Adds one to the count while its row is due.
    fn sweep(&self) -> Value {
        let sql = format!("UPDATE {} SET n = n + 1 WHERE due = 1", self.table);
        json!({ "node": "t/write@1", "inputs": { "sql": sql } })
    }

    /// A replica booted at `START`, with `steps` steps that write.
    fn replica(&self, owner: &str, steps: usize) -> CronScheduler {
        let steps: Vec<Value> = (0..steps)
            .map(|n| {
                let mut step = self.sweep();
                step["name"] = json!(format!("s{n}"));
                step
            })
            .collect();
        let workflow: Workflow = serde_json::from_value(json!({
            "name": "sweep", "steps": steps,
            "trigger": { "cron": { "schedule": "* * * * * *", "timezone": "UTC" } }
        }))
        .unwrap();
        let sql = BTreeMap::from([("sql".to_owned(), JsonSchema::kind("string"))]);
        let out = BTreeMap::from([("touched".to_owned(), JsonSchema::kind("integer"))]);
        let mut contract = NodeContract::new(
            "t/write@1",
            JsonSchema::object(sql, vec![]),
            JsonSchema::object(out, vec![]).closed(),
        );
        contract.effects = vec!["db".to_owned()];
        let (engine, _) = EngineBuilder::new()
            .journal(Arc::clone(&self.store) as Arc<dyn RunJournal>)
            .sql(Arc::new(Muted(
                Arc::clone(&self.store),
                Arc::clone(&self.faults.mute),
            )))
            .trace_store(Arc::clone(&self.store) as Arc<dyn TraceStore>)
            .node(Arc::new(Write {
                contract,
                faults: self.faults.clone(),
            }))
            .workflow(self.workflow.clone(), workflow)
            .build()
            .unwrap();
        self.scheduler(&Arc::new(engine), owner)
    }

    fn scheduler(&self, engine: &Arc<Engine>, owner: &str) -> CronScheduler {
        let day = 86_400_000;
        let job = CronJob::parse(&self.workflow, "* * * * * *", Some("UTC"), None, day).unwrap();
        CronScheduler::new(
            Arc::clone(engine),
            Arc::clone(&self.store) as Arc<dyn ConcurrencyLeaseStore>,
            Arc::new(FixedClock::new(START)) as Arc<dyn Clock>,
            owner,
            vec![job],
        )
        .with_marks(Arc::clone(&self.store) as Arc<dyn StudioMetadataStore>)
    }

    async fn number(&self, sql: &str) -> u64 {
        let rows = self.store.read(&[stmt(sql)]).await.unwrap();
        let row = serde_json::to_value(&rows[0].rows).unwrap();
        row[0]["n"].as_u64().unwrap()
    }

    async fn count(&self) -> u64 {
        self.number(&format!("SELECT n FROM {}", self.table)).await
    }

    /// Its runs in the journal.
    async fn journaled(&self) -> u64 {
        let id = &self.workflow;
        self.number(&format!(
            "SELECT COUNT(*) AS n FROM blok_runs WHERE workflow_id = '{id}'"
        ))
        .await
    }

    /// The second its mark stands at.
    async fn mark(&self) -> u64 {
        let mark = StudioMetadataStore::get(&*self.store, "blok.cron", &self.workflow).await;
        (mark.unwrap().unwrap().value["throughMs"].as_u64().unwrap() - START) / SECOND
    }

    async fn traces(&self) -> usize {
        let query = TraceQuery {
            workflow_id: Some(self.workflow.clone()),
            limit: 100,
            ..TraceQuery::default()
        };
        self.store.query_runs(&query).await.unwrap().len()
    }
}

/// How many ticks ran, which must all have ended well.
fn ran(outcomes: &[CronTickOutcome]) -> usize {
    let ran = outcomes.iter().filter(|one| match one {
        CronTickOutcome::Executed { result, .. } => {
            assert!(result.is_ok(), "{result:?}");
            true
        }
        CronTickOutcome::SkippedLeaseHeld { .. } => false,
    });
    ran.count()
}

async fn each_tick_commits_once_with_its_mark_and_no_journal(app: &App) {
    let (a, b) = (app.replica("a", 1), app.replica("b", 1));
    let mut fired = 0;
    for second in 1..=5 {
        let now = START + second * SECOND;
        // `b` knows the mark as it stood before `a` moved it.
        let (one, other) = tokio::join!(a.tick(now), b.tick(now));
        fired += ran(&one.unwrap()) + ran(&other.unwrap());
        assert_eq!(app.count().await, second);
        assert_eq!(app.mark().await, second);
    }
    assert_eq!(fired, 5);
    assert_eq!(app.journaled().await, 0);
    assert_eq!(app.traces().await, 5, "a tick that wrote is kept");
    // The lease of a tick goes soon after it, not a day later.
    let held = format!(
        "SELECT COUNT(*) AS n FROM blok_leases WHERE lease_key LIKE '{}:%' AND expires_at_ms > {}",
        app.workflow,
        START + 66 * SECOND
    );
    assert_eq!(app.number(&held).await, 0);
}

/// BLOK-707: `b` found no mark, and `a` made it and ran the tick before `b` wrote its own.
async fn a_replica_that_starts_late_takes_no_mark_back(app: &App) {
    let early = Early(Arc::clone(&app.store), AtomicBool::new(true));
    let b = app.replica("b", 1).with_marks(Arc::new(early));
    let now = START + SECOND;
    assert_eq!(ran(&app.replica("a", 1).tick(now).await.unwrap()), 1);
    assert_eq!(ran(&b.tick(now).await.unwrap()), 0);
    assert_eq!((app.count().await, app.mark().await), (1, 1));
}

async fn a_tick_with_nothing_to_do_is_kept_once_a_minute(app: &App) {
    let none = format!("UPDATE {} SET due = 0", app.table);
    SqlGateway::run(&*app.store, &[stmt(&none)]).await.unwrap();
    let up = app.replica("a", 1);
    for second in 1..=5 {
        assert_eq!(ran(&up.tick(START + second * SECOND).await.unwrap()), 1);
        assert_eq!(app.mark().await, second);
    }
    assert_eq!((app.journaled().await, app.traces().await), (0, 1));
}

async fn a_tick_cut_before_its_commit_runs_again(app: &App) {
    app.faults.hang.store(true, Ordering::SeqCst);
    let dies = app.replica("a", 1);
    let cut = tokio::time::timeout(Duration::from_millis(500), dies.tick(START + SECOND)).await;
    assert!(cut.is_err());
    drop(dies);
    app.faults.hang.store(false, Ordering::SeqCst);
    assert_eq!((app.count().await, app.mark().await), (0, 0));

    let other = app.replica("b", 1);
    let soon = other.tick(START + SECOND + 500).await.unwrap();
    assert_eq!(ran(&soon), 0, "the dead replica still has its lease");
    // The next second has a lease of its own, and one run makes up for both.
    assert_eq!(ran(&other.tick(START + 2 * SECOND).await.unwrap()), 1);
    assert_eq!((app.count().await, app.mark().await), (1, 2));
}

/// `b` took the tick while `a`, whose lease ran out, was still in it.
async fn a_tick_another_replica_took_writes_nothing(app: &App) {
    let a = app.replica("a", 1);
    assert_eq!(ran(&a.tick(START).await.unwrap()), 0);
    let b = app.replica("b", 1);
    assert_eq!(ran(&b.tick(START + SECOND).await.unwrap()), 1);
    let late = START + SECOND + 61 * SECOND;
    // `a` still believes the mark at START, and nobody has this later second's lease.
    let out = a.tick(late).await.unwrap();
    assert_eq!(ran(&out), 0, "{out:?}");
    assert_eq!((app.count().await, app.mark().await), (1, 1));
    assert_eq!(
        ran(&a.tick(late).await.unwrap()),
        1,
        "and it reads it again"
    );
    assert_eq!((app.count().await, app.mark().await), (2, 62));
}

async fn a_passing_error_goes_on_as_one_durable_run(app: &App) {
    app.faults.lose.store(true, Ordering::SeqCst);
    let up = app.replica("a", 1);
    assert_eq!(ran(&up.tick(START + SECOND).await.unwrap()), 1);
    assert_eq!((app.count().await, app.mark().await), (1, 1));
    assert_eq!(app.journaled().await, 1);
    assert!(up.tick(START + SECOND).await.unwrap().is_empty());
}

/// The commit landed and nobody heard: the mark says so, and the tick is not run again.
async fn a_commit_with_no_answer_is_told_by_the_mark(app: &App) {
    app.faults.mute.store(true, Ordering::SeqCst);
    let up = app.replica("a", 1);
    let out = up.tick(START + SECOND).await.unwrap();
    let [CronTickOutcome::Executed { result, .. }] = out.as_slice() else {
        panic!("{out:?}");
    };
    let code = &result.as_ref().unwrap_err().code;
    assert_eq!(code, CODE_WRITE_OUTCOME_UNKNOWN);
    assert!(up.tick(START + SECOND + 500).await.unwrap().is_empty());
    assert_eq!((app.count().await, app.mark().await), (1, 1));
}

/// A tick whose run fails for good is over: the next one is the next second's.
async fn a_tick_that_fails_is_not_tried_again(app: &App) {
    let (hide, back) = ("RENAME TO away_", "RENAME TO ");
    let table = &app.table;
    let gone = format!("ALTER TABLE {table} {hide}{table}");
    let here = format!("ALTER TABLE away_{table} {back}{table}");
    let up = app.replica("a", 1);
    SqlGateway::run(&*app.store, &[stmt(&gone)]).await.unwrap();
    let out = up.tick(START + SECOND).await.unwrap();
    assert!(matches!(
        &out[..],
        [CronTickOutcome::Executed { result: Err(_), .. }]
    ));
    SqlGateway::run(&*app.store, &[stmt(&here)]).await.unwrap();
    assert!(up.tick(START + SECOND + 500).await.unwrap().is_empty());
    assert_eq!((app.count().await, app.mark().await), (0, 1));
    assert_eq!(app.traces().await, 1, "a failed tick is kept");
}

async fn two_commits_are_journaled_and_fire_once(app: &App) {
    let (a, b) = (app.replica("a", 2), app.replica("b", 2));
    let now = START + SECOND;
    let (one, other) = tokio::join!(a.tick(now), b.tick(now));
    assert_eq!(ran(&one.unwrap()) + ran(&other.unwrap()), 1);
    assert_eq!((app.count().await, app.mark().await), (2, 1));
    assert_eq!(app.journaled().await, 1);
}

async fn all_scenarios<F, Fut>(open: F, tag: &str)
where
    F: Fn() -> Fut,
    Fut: Future<Output = Arc<SqlStore>>,
{
    let app = |name: &str| {
        let (store, name) = (open(), format!("{tag}_{name}"));
        async move { App::new(store.await, &name).await }
    };
    each_tick_commits_once_with_its_mark_and_no_journal(&app("once").await).await;
    a_replica_that_starts_late_takes_no_mark_back(&app("late").await).await;
    a_tick_with_nothing_to_do_is_kept_once_a_minute(&app("idle").await).await;
    a_tick_cut_before_its_commit_runs_again(&app("cut").await).await;
    a_tick_another_replica_took_writes_nothing(&app("taken").await).await;
    a_passing_error_goes_on_as_one_durable_run(&app("passing").await).await;
    a_commit_with_no_answer_is_told_by_the_mark(&app("mute").await).await;
    a_tick_that_fails_is_not_tried_again(&app("fails").await).await;
    two_commits_are_journaled_and_fire_once(&app("twice").await).await;
}

fn fresh(db: &str) -> String {
    format!("{db}{}", SystemClock.now_ms() % 100_000_000)
}

#[tokio::test]
async fn a_cron_of_one_commit_on_sqlite() {
    let dir = std::env::temp_dir().join(format!("blok-cron-commit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.join("cron.sqlite").display());
    let open = || async { Arc::new(SqlStore::connect(&url).await.unwrap()) };
    all_scenarios(open, &fresh("sq")).await;
}

#[tokio::test]
async fn a_cron_of_one_commit_on_postgres_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let open = || async { Arc::new(SqlStore::connect(&dsn).await.unwrap()) };
    all_scenarios(open, &fresh("pg")).await;
}
