//! What it costs a run to store its reads before each outside effect (BLOK-751): commits, bytes
//! written ahead and time of common durable runs, on SQLite and Postgres (alone on its server).
//! `cargo test --release -p blok-store-sql --test reads_before_effects_cost -- --ignored --nocapture`.
#![allow(
    clippy::unwrap_used,
    clippy::print_stdout,
    clippy::cast_precision_loss,
    clippy::cognitive_complexity,
    clippy::too_many_lines
)]

use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract};
use blok_engine::{CallOptions, Engine, EngineBuilder, NodeContext, NodeHandler, RunJournal};
use blok_store_sql::{ScratchDatabase, SqlStore};
use serde_json::{Value, json};
use sqlx::{AnyConnection, Connection, Row};

/// Answers a row of about 200 bytes, or `n` ids.
struct Part(NodeContract);

#[async_trait]
impl NodeHandler for Part {
    fn contract(&self) -> &NodeContract {
        &self.0
    }
    async fn run(&self, input: Value, _: &NodeContext) -> Result<Value, BlokError> {
        if self.0.id == "c/fail@1" {
            let refused = BlokError::business("refused", "x".repeat(200), "c/fail@1");
            return Err(refused.with_retryable(false));
        }
        let n = input["n"].as_u64().unwrap_or(0);
        Ok(json!({ "ids": (0..n).collect::<Vec<_>>(), "note": "x".repeat(200) }))
    }
}

fn read(name: &str) -> Value {
    json!({ "name": name, "node": "c/read@1" })
}

fn send(name: &str) -> Value {
    json!({ "name": name, "node": "c/send@1" })
}

fn fail(name: &str, on_error: &Value) -> Value {
    json!({ "name": name, "node": "c/fail@1", "onError": on_error })
}

fn each(name: &str, node: &str, at_once: u32) -> Value {
    json!({ "name": name, "node": node, "each": "${list.ids}", "concurrency": at_once })
}

/// Each flow, and how many times it runs.
fn flows() -> Vec<(&'static str, u32, Value)> {
    let list = json!({ "name": "list", "node": "c/read@1", "inputs": { "n": 200 } });
    let pair = "workflows/pair@1";
    let beside: Vec<Value> = (0..8)
        .map(|n| json!({ "name": format!("b{n}"), "node": pair }))
        .collect();
    vec![
        ("3 reads", 300, json!([read("a"), read("b"), read("c")])),
        ("read, effect", 300, json!([read("a"), send("b")])),
        (
            "3 x (read, effect)",
            300,
            json!([
                read("a"),
                send("b"),
                read("c"),
                send("d"),
                read("e"),
                send("f")
            ]),
        ),
        (
            "each: 200 effects, 1 at once",
            15,
            json!([list, each("e", "c/send@1", 1)]),
        ),
        (
            "each: 200 effects, 16 at once",
            15,
            json!([list, each("e", "c/send@1", 16)]),
        ),
        (
            "each: 200 reads, then 1 effect",
            60,
            json!([list, each("e", "c/read@1", 16), send("s")]),
        ),
        (
            "each: 200 x (read, effect), 1 at once",
            15,
            json!([list, each("e", pair, 1)]),
        ),
        (
            "each: 200 x (read, effect), 16 at once",
            15,
            json!([list, each("e", pair, 16)]),
        ),
        (
            "a failure (BLOK-752)",
            300,
            json!([send("a"), fail("b", &json!([]))]),
        ),
        (
            "a failure, 1 effect in its onError",
            300,
            json!([send("a"), fail("b", &json!([send("c")]))]),
        ),
        (
            "a failure, 3 effects in its onError",
            300,
            json!([
                send("a"),
                fail("b", &json!([send("c"), send("d"), send("e")]))
            ]),
        ),
        (
            "8 branches of (read, effect)",
            100,
            json!([{ "parallel": beside }]),
        ),
    ]
}

fn engine(store: &Arc<SqlStore>, steps: &Value) -> Engine {
    let part = |id: &str, effect: &str| {
        let mut contract = NodeContract::new(id, JsonSchema::any(), JsonSchema::any());
        contract.effects = vec![effect.to_owned()];
        Arc::new(Part(contract))
    };
    let workflow = |steps: Value| {
        let raw = json!({ "name": "cost", "result": {}, "steps": steps });
        serde_json::from_value(raw).unwrap()
    };
    EngineBuilder::new()
        .node(part("c/read@1", "db.read"))
        .node(part("c/send@1", "mail"))
        .node(part("c/fail@1", "db.read"))
        .workflow("workflows/pair@1", workflow(json!([read("r"), send("s")])))
        .workflow("workflows/cost@1", workflow(steps.clone()))
        .journal(Arc::<SqlStore>::clone(store) as Arc<dyn RunJournal>)
        .build()
        .unwrap()
        .0
}

async fn number(conn: &mut AnyConnection, sql: &'static str) -> i64 {
    sqlx::query(sql).fetch_one(conn).await.unwrap().get(0)
}

/// Commits and bytes of a SQLite log nothing has checkpointed: each frame says whether it ends one.
fn sqlite_log(path: &str) -> (i64, i64) {
    let log = std::fs::read(format!("{path}-wal")).unwrap_or_default();
    let (frames, _) = log
        .get(32..)
        .unwrap_or_default()
        .as_chunks::<{ 4096 + 24 }>();
    let commits = frames.iter().filter(|frame| frame[4..8] != [0; 4]).count();
    (
        i64::try_from(commits).unwrap(),
        i64::try_from(log.len()).unwrap(),
    )
}

/// Where the server's log is.
async fn postgres_at(conn: &mut AnyConnection) -> i64 {
    let at = "SELECT (pg_current_wal_insert_lsn() - '0/0'::pg_lsn)::bigint";
    number(conn, at).await
}

/// Commits and bytes of the server's log since `from`.
async fn postgres_log(conn: &mut AnyConnection, from: i64) -> (i64, i64) {
    let to = postgres_at(conn).await;
    // A commit that does not wait for the disk gets there within a moment.
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    let commits = "SELECT count::bigint FROM pg_get_wal_stats('0/0'::pg_lsn + $1::bigint, '0/0'::pg_lsn + $2::bigint, true)
         WHERE \"resource_manager/record_type\" = 'Transaction/COMMIT'";
    let commits = sqlx::query(commits).bind(from).bind(to);
    (commits.fetch_one(conn).await.unwrap().get(0), to - from)
}

/// Prints one line: per run, commits, KB written ahead and the median milliseconds.
async fn measure(name: &str, runs: u32, steps: &Value, admin: Option<&str>) {
    let tag = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let path = std::env::temp_dir().join(format!("blok-cost-{tag}.sqlite"));
    let path = path.display().to_string();
    let scratch = match admin {
        Some(admin) => Some(
            ScratchDatabase::create(admin, &format!("cost_{tag}"))
                .await
                .unwrap(),
        ),
        None => None,
    };
    let url = scratch.as_ref().map_or_else(
        || format!("sqlite://{path}?mode=rwc"),
        |scratch| scratch.url().to_owned(),
    );
    let store = Arc::new(SqlStore::connect(&url).await.unwrap());
    let engine = engine(&store, steps);
    let mut watch = AnyConnection::connect(&url).await.unwrap();
    if admin.is_none() {
        // A reader that stays keeps SQLite from starting its log over.
        sqlx::query("BEGIN").execute(&mut watch).await.unwrap();
        number(&mut watch, "SELECT COUNT(*) FROM blok_runs").await;
    } else {
        let inspect = "CREATE EXTENSION pg_walinspect";
        sqlx::query(inspect).execute(&mut watch).await.unwrap();
    }
    let mut before = (0, 0);
    let mut took = Vec::new();
    for run in 0..=runs {
        if run == 1 {
            // The first run also stores the plan.
            before = match admin {
                Some(_) => (0, postgres_at(&mut watch).await),
                None => sqlite_log(&path),
            };
        }
        let ms = timed(&engine, run).await;
        if run > 0 {
            took.push(ms);
        }
    }
    let (commits, bytes) = if admin.is_some() {
        postgres_log(&mut watch, before.1).await
    } else {
        let after = sqlite_log(&path);
        (after.0 - before.0, after.1 - before.1)
    };
    took.sort_by(f64::total_cmp);
    let each = |all: i64| all as f64 / f64::from(runs);
    println!(
        "{} | {name} | {:.1} commits | {:.1} KB | {:.2} ms",
        if admin.is_some() {
            "postgres"
        } else {
            "sqlite"
        },
        each(commits),
        each(bytes) / 1024.0,
        took[took.len() / 2],
    );
    drop(watch);
    if let Some(scratch) = scratch {
        scratch.drop_database().await.unwrap();
    }
    for end in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{path}{end}"));
    }
}

/// Runs the workflow once, as a queue would start it (durable even when it only reads), and says
/// how many milliseconds it took.
async fn timed(engine: &Engine, run: u32) -> f64 {
    let options = CallOptions {
        run_id: Some(format!("run-{run}")),
        caller_retries: Some(5),
        ..CallOptions::default()
    };
    let start = Instant::now();
    let ran = engine.call_with_options("workflows/cost@1", json!({}), options);
    let ran = ran.await;
    assert!(ran.is_ok() || ran.is_err_and(|err| err.code == "refused"));
    start.elapsed().as_secs_f64() * 1e3
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement, run by hand"]
async fn cost_of_reads_stored_before_effects() {
    let postgres = std::env::var("BLOK_TEST_POSTGRES_URL").ok();
    for (name, runs, steps) in flows() {
        measure(name, runs, &steps, None).await;
        if let Some(admin) = &postgres {
            measure(name, runs, &steps, Some(admin)).await;
        }
    }
}
