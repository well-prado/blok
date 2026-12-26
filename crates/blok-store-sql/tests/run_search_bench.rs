//! Finding runs among 1,000,000 (BLOK-423, BLOK-435): the median and the 95th of 100 pages of each search,
//! on SQLite and on Postgres. Runs only with `BLOK_RUN_SEARCH_BENCH_URL` set (an empty database it
//! fills):
//!
//! `BLOK_RUN_SEARCH_BENCH_URL=postgres://blok@127.0.0.1/bench cargo test --release \
//!   -p blok-store-sql --test run_search_bench -- --nocapture`
#![allow(clippy::unwrap_used, clippy::cast_precision_loss, clippy::print_stdout)]

use std::time::{Duration, Instant};

use blok_engine::{RunSearch, RunState, SqlGateway, SqlStatement, TraceStore};
use blok_store_sql::SqlStore;

const RUNS: u64 = 1_000_000;
const START: u64 = 1_700_000_000_000;
const NOW: u64 = START + RUNS * 100;
/// What 95 of a hundred pages stay under.
const LIMIT: Duration = Duration::from_millis(100);

async fn exec(store: &SqlStore, sql: String) {
    let st = SqlStatement {
        sql,
        params: Vec::new(),
        expect: None,
    };
    store.run(&[st]).await.unwrap();
}

/// Half the runs have a journal; one in a hundred failed, one in ten thousand waits. Each has a
/// number and the tag of an order of its own; one in a hundred thousand is about a rare shop.
async fn fill(store: &SqlStore, postgres: bool) {
    let n = if postgres {
        format!("SELECT i FROM generate_series(1, {RUNS}) AS i")
    } else {
        format!(
            "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {RUNS})
             SELECT i FROM s"
        )
    };
    let workflow = "'workflows/w' || (i % 20) || '@1'";
    let at = format!("{START} + i * 100");
    exec(
        store,
        format!(
            "INSERT INTO blok_runs (run_id, workflow_id, status, input_json, error_text,
                created_at_ms, updated_at_ms, started_by)
             SELECT 'run_' || i, {workflow}, CASE WHEN i % 10000 = 0 THEN 'waiting'
                    WHEN i % 100 = 0 THEN 'failed' ELSE 'completed' END, '{{}}',
                CASE WHEN i % 100 = 0 AND i % 10000 <> 0 THEN '[declined] (pay@1): No.' END,
                {at}, {at} + i % 5000, 'http'
             FROM ({n}) q WHERE i % 2 = 0"
        ),
    )
    .await;
    exec(
        store,
        format!(
            "INSERT INTO blok_trace_runs (run_id, workflow_id, ok, error_code, duration_ms,
                started_at_ms, started_by, durable)
             SELECT 'run_' || i, {workflow}, CASE WHEN i % 100 < 2 THEN 0 ELSE 1 END,
                CASE WHEN i % 100 < 2 THEN 'declined' END, i % 5000, {at}, 'http',
                CASE WHEN i % 2 = 0 THEN 1 END
             FROM ({n}) q"
        ),
    )
    .await;
    for (name, value, some) in [
        ("#", "'' || i", "true"),
        ("order", "'ord-' || i", "true"),
        ("shop", "'common'", "i % 2 = 1"),
        ("shop", "'rare'", "i % 100000 = 0"),
    ] {
        exec(
            store,
            format!(
                "INSERT INTO blok_run_tags (run_id, name, value, started_at_ms, durable)
                 SELECT 'run_' || i, '{name}', {value}, {at}, 1 - i % 2 FROM ({n}) q WHERE {some}"
            ),
        )
        .await;
    }
    exec(store, "ANALYZE".to_owned()).await;
}

fn searches() -> Vec<(&'static str, RunSearch)> {
    let base = RunSearch {
        limit: 50,
        now_ms: NOW,
        ..RunSearch::default()
    };
    let with = |change: &dyn Fn(&mut RunSearch)| {
        let mut search = base.clone();
        change(&mut search);
        search
    };
    let tag = |name: &str, value: &str| [(name.to_owned(), value.to_owned())].into();
    let failed = vec![RunState::Failed];
    vec![
        ("first page", base.clone()),
        (
            "tag of one run",
            with(&|s| s.tags = tag("order", "ord-7777")),
        ),
        ("tag of ten runs", with(&|s| s.tags = tag("shop", "rare"))),
        (
            "tag of half the runs",
            with(&|s| s.tags = tag("shop", "common")),
        ),
        ("tag of none", with(&|s| s.tags = tag("order", "nobody"))),
        ("number", with(&|s| s.text = Some("#512345".to_owned()))),
        ("failed", with(&|s| s.states.clone_from(&failed))),
        ("waiting", with(&|s| s.states = vec![RunState::Waiting])),
        (
            "one workflow",
            with(&|s| s.workflow_id = Some("workflows/w3@1".to_owned())),
        ),
        (
            "failed of one workflow",
            with(&|s| {
                s.workflow_id = Some("workflows/w0@1".to_owned());
                s.states.clone_from(&failed);
            }),
        ),
        (
            "a period in the middle",
            with(&|s| {
                s.since_ms = Some(START + RUNS * 40);
                s.until_ms = Some(START + RUNS * 50);
            }),
        ),
        ("took over 4.9 s", with(&|s| s.min_ms = Some(4_900))),
        (
            "error code",
            with(&|s| s.error_code = Some("declined".to_owned())),
        ),
    ]
}

/// The median and the 95th of 100 pages, going on from page to page.
async fn times(store: &SqlStore, search: &RunSearch) -> (Duration, Duration, usize) {
    let mut took = Vec::new();
    let mut asked = search.clone();
    let mut found = 0;
    for _ in 0..100 {
        let from = Instant::now();
        let page = store.search_runs(&asked).await.unwrap();
        store.run_paths(&page.runs).await.unwrap();
        took.push(from.elapsed());
        found = found.max(page.runs.len());
        asked.after = page.next;
    }
    took.sort();
    (took[50], took[94], found)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_of_a_million_runs_is_fast_when_asked() {
    let Ok(url) = std::env::var("BLOK_RUN_SEARCH_BENCH_URL") else {
        return;
    };
    let store = SqlStore::connect(&url).await.unwrap();
    let from = Instant::now();
    fill(&store, url.starts_with("postgres")).await;
    println!("filled in {:.0?}", from.elapsed());
    let mut slow = Vec::new();
    for (name, search) in searches() {
        let (median, most, found) = times(&store, &search).await;
        println!("{name:<26} {found:>3} runs  median {median:>9.2?}  95 of 100 {most:>9.2?}");
        if most > LIMIT {
            slow.push(name);
        }
        assert!(found > 0 || name == "tag of none", "{name} finds nothing");
    }
    for (name, search) in searches() {
        let from = Instant::now();
        let counts = store.count_runs(&search).await.unwrap();
        println!("count, {name:<26} {:>9.2?}  {counts:?}", from.elapsed());
    }
    assert!(slow.is_empty(), "over {LIMIT:?}: {slow:?}");
}
