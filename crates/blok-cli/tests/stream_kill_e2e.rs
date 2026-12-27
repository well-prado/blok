//! CLOUD-8 gate: a stream consumer resumes from its committed offset after `kill -9`. A real
//! `blokctl serve --workers` on SQLite consumes 200 records of the stream `events` through a
//! slow Node.js node that writes one row per delivery; the server is killed with SIGKILL in the
//! middle of the stream and started again. Every record must be delivered, in order, and at
//! most one (the one in flight at the kill) twice. Skipped, with a line on stderr, without node.
//! CLOUD-9 runs it again with the file-segment tier on (`BLOK_STREAM_SEGMENTS_DIR`), keeping only
//! the newest 20 records in the database, so most records are read back from segment files.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use blok_domain::HostOs;
use blok_engine::{FakeBinaryProbe, SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;
use resilience_common::{Replica, client, fresh_dir};
use serde_json::{Value, json};

const RECORDS: u64 = 200;

fn on_path(bin: &str) -> bool {
    Command::new(bin)
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

async fn project(label: &str) -> PathBuf {
    project_of(label, "stream-kill").await
}

async fn project_of(label: &str, fixture: &str) -> PathBuf {
    use clap::Parser;
    let dir = fresh_dir(label);
    let probe = FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.0.0");
    let cli = blok_cli::Cli::parse_from(["blokctl", "init", ".", "--runtimes", "runtime.nodejs"]);
    blok_cli::execute_cli(cli, &dir, &probe)
        .await
        .unwrap_or_else(|e| panic!("blokctl init failed: {}", e.message));
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(fixture);
    copy_tree(&fixtures, &dir);
    dir
}

fn copy_tree(from: &Path, to: &Path) {
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&target).unwrap();
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

async fn rows(db: &SqlStore, sql: &str) -> Vec<Value> {
    let statement = SqlStatement {
        sql: sql.to_owned(),
        params: Vec::new(),
        expect: None,
    };
    let mut done = db.run(&[statement]).await.unwrap();
    let found = done.pop().map(|r| r.rows).unwrap_or_default();
    found.into_iter().map(Value::Object).collect()
}

async fn delivered(db: &SqlStore) -> u64 {
    let found = rows(db, "SELECT COUNT(DISTINCT off) AS n FROM seen").await;
    found[0]["n"].as_u64().unwrap_or(0)
}

/// Waits up to `secs` for `want` distinct records to be delivered.
async fn wait_delivered(db: &SqlStore, want: u64, secs: u64) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let n = delivered(db).await;
        if n >= want || Instant::now() > deadline {
            return n;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_consumer_killed_with_sigkill_resumes_from_its_committed_offset() {
    if !on_path("node") {
        eprintln!("skip: node is not on PATH");
        return;
    }
    let dir = project("stream-kill").await;
    let file = dir.join(".blok/stream.sqlite");
    let dsn = file.to_str().unwrap().to_owned();
    let db = SqlStore::connect(&format!("sqlite://{dsn}?mode=rwc"))
        .await
        .unwrap();
    scenario(&dir, &dsn, &db, (3195, &[])).await;
}

/// CLOUD-9: the same with the file-segment tier on, keeping 20 records in the database: the
/// records the consumer has not reached move into small segment files, and it reads them there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_consumer_killed_with_sigkill_resumes_over_file_segments() {
    if !on_path("node") {
        eprintln!("skip: node is not on PATH");
        return;
    }
    let dir = project("stream-kill-seg").await;
    let file = dir.join(".blok/stream.sqlite");
    let dsn = file.to_str().unwrap().to_owned();
    let db = SqlStore::connect(&format!("sqlite://{dsn}?mode=rwc"))
        .await
        .unwrap();
    let segments = dir.join(".blok/segments");
    let env = [
        ("BLOK_STREAM_SEGMENTS_DIR", segments.to_str().unwrap()),
        ("BLOK_STREAM_TIER_KEEP_RECORDS", "20"),
        ("BLOK_STREAM_SEGMENT_BYTES", "4096"),
    ];
    scenario(&dir, &dsn, &db, (3197, &env)).await;
    let logs = std::fs::read_dir(segments.join("events/0"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "log"))
        .count();
    assert!(logs > 1, "records moved into several segment files: {logs}");
}

/// The same on Postgres, when `BLOK_TEST_POSTGRES_URL` names a server (a fresh database on it).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_consumer_killed_with_sigkill_resumes_on_postgres() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    if !on_path("node") {
        eprintln!("skip: node is not on PATH");
        return;
    }
    let name = format!("stream_kill_{}", resilience_common::now_ms());
    let scratch = blok_store_sql::ScratchDatabase::create(&admin, &name)
        .await
        .unwrap();
    let dsn = scratch.url().to_owned();
    let dir = project("stream-kill-pg").await;
    let db = SqlStore::connect(&dsn).await.unwrap();
    scenario(&dir, &dsn, &db, (3196, &[])).await;
    db.close().await;
    let _ = scratch.drop_database().await;
}

/// BLOK-264 (ADR 0061): a stream fed by a node that listens to a broker (here a folder of files,
/// deleted once stored). Killed twice in the middle, no message is lost, none is skipped, their
/// order holds, and only the ones in flight at a kill run again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_broker_source_killed_with_sigkill_loses_no_message() {
    const MESSAGES: u64 = 60;
    if !on_path("node") {
        eprintln!("skip: node is not on PATH");
        return;
    }
    let dir = project_of("source-kill", "source-kill").await;
    let broker = dir.join("broker");
    std::fs::create_dir_all(&broker).unwrap();
    for n in 0..MESSAGES {
        let body = json!({ "n": n }).to_string();
        std::fs::write(broker.join(format!("{n:04}.json")), body).unwrap();
    }
    let dsn = dir.join(".blok/stream.sqlite").display().to_string();
    let db = SqlStore::connect(&format!("sqlite://{dsn}?mode=rwc"))
        .await
        .unwrap();
    for want in [5, 25] {
        let mut replica = Replica::start_with(&dir, &dsn, 3198, &[]).await;
        let got = wait_delivered(&db, want, 60).await;
        assert!(got >= want, "nothing was heard:\n{}", replica.log());
        replica.kill9();
        assert!(delivered(&db).await < MESSAGES, "it finished before a kill");
    }
    let replica = Replica::start_with(&dir, &dsn, 3198, &[]).await;
    let after = wait_delivered(&db, MESSAGES, 120).await;
    assert_eq!(after, MESSAGES, "messages lost:\n{}", replica.log());
    let order = rows(&db, "SELECT off FROM seen ORDER BY at_ms, off").await;
    let mut order: Vec<u64> = order.iter().map(|r| r["off"].as_u64().unwrap()).collect();
    let ran = order.len() as u64;
    assert!(
        ran <= MESSAGES + 2,
        "ran more than the two cut short: {order:?}"
    );
    order.dedup();
    assert_eq!(order, (0..MESSAGES).collect::<Vec<_>>(), "out of order");
    let deadline = Instant::now() + Duration::from_secs(10);
    while std::fs::read_dir(&broker).unwrap().count() > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(std::fs::read_dir(&broker).unwrap().count(), 0, "not acked");
}

async fn scenario(dir: &Path, dsn: &str, db: &SqlStore, (port, env): (u16, &[(&str, &str)])) {
    let mut replica = Replica::start_with(dir, dsn, port, env).await;
    let items: Vec<u64> = (0..RECORDS).collect();
    let res = client()
        .post(format!("{}/produce", replica.base))
        .json(&json!({ "items": items }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), 200, "{}", res.text().await.unwrap());

    let before = wait_delivered(db, 40, 60).await;
    assert!(
        before >= 40,
        "the consumer never got going:\n{}",
        replica.log()
    );
    replica.kill9();
    let at_kill = delivered(db).await;
    assert!(at_kill < RECORDS, "the stream finished before the kill");

    let replica = Replica::start_with(dir, dsn, port, env).await;
    let after = wait_delivered(db, RECORDS, 120).await;
    assert_eq!(after, RECORDS, "records lost:\n{}", replica.log());
    let twice = check_deliveries(db).await;

    // The last row is written inside its run, and the offset moves once that run ended.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ls = listed(dir, dsn);
    while group(&ls)["lag"] != 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        ls = listed(dir, dsn);
    }
    assert_eq!(group(&ls)["nextOffset"], RECORDS, "{ls}");
    assert_eq!(group(&ls)["lag"], 0, "{ls}");
    println!(
        "RESULT stream-kill: records={RECORDS} delivered_at_kill={at_kill} redelivered={twice:?}"
    );
}

fn listed(dir: &Path, dsn: &str) -> Value {
    let ls = Command::new(env!("CARGO_BIN_EXE_blokctl"))
        .arg("--cwd")
        .arg(dir)
        .args(["stream", "ls", "--json", "--db", dsn])
        .output()
        .unwrap();
    serde_json::from_slice(&ls.stdout).unwrap()
}

fn group(ls: &Value) -> &Value {
    &ls["streams"][0]["groups"][0]
}

/// Every record ran, in offset order, and at most one ran twice (in a row): the one in flight.
async fn check_deliveries(db: &SqlStore) -> Vec<Value> {
    let twice = rows(
        db,
        "SELECT off, COUNT(*) AS n FROM seen GROUP BY off HAVING COUNT(*) > 1",
    )
    .await;
    assert!(
        twice.len() <= 1,
        "more than the record in flight ran twice: {twice:?}"
    );
    assert!(twice.iter().all(|r| r["n"] == 2), "{twice:?}");
    let order = rows(db, "SELECT off, n FROM seen ORDER BY at_ms, off").await;
    let offsets: Vec<u64> = order.iter().map(|r| r["off"].as_u64().unwrap()).collect();
    let mut expected: Vec<u64> = (0..RECORDS).collect();
    if let Some(again) = twice.first().and_then(|r| r["off"].as_u64()) {
        let at = usize::try_from(again).unwrap() + 1;
        expected.insert(at, again);
    }
    assert_eq!(offsets, expected, "records ran out of order");
    assert!(
        order.iter().all(|r| r["off"] == r["n"]),
        "offset and value disagree"
    );
    twice
}
