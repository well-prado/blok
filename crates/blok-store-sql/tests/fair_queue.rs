//! Fair queues (ADR 0063): `queue/claim@1` and the nodes around it, on SQLite and on Postgres when
//! `BLOK_TEST_POSTGRES_URL` is set. Unequal clients get equal turns, limits change while jobs run
//! and hold over replicas claiming at once, and a worker that dies loses its jobs to another.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use blok_domain::{BlokError, Workflow};
use blok_engine::{Clock, Engine, EngineBuilder, SqlGateway, SqlStatement};
use blok_store_sql::{ScratchDatabase, SqlStore};
use futures::future::join_all;
use serde_json::{Value, json};
use sqlx::{Connection as _, PgConnection};

const NONE: [Value; 0] = [];

/// A clock the test moves.
#[derive(Debug, Clone)]
struct Hand(Arc<AtomicU64>);

impl Clock for Hand {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct App {
    engine: Arc<Engine>,
    store: Arc<SqlStore>,
    clock: Hand,
}

impl App {
    fn on(store: Arc<SqlStore>, clock: &Hand) -> Self {
        let wf: Workflow = serde_json::from_value(json!({ "name": "take-and-fail", "steps": [
            { "transaction": "t", "steps": [
                { "name": "take", "node": "queue/claim@1", "inputs": { "queue": "${request.body.queue}", "worker": "w" } },
                { "name": "gone", "node": "queue/complete@1", "inputs": { "id": "${take.jobs.0.id}", "worker": "w" } },
                { "fail": "no", "code": "no", "message": "rolled back" }
            ] }
        ] }))
        .unwrap();
        let (engine, _) = EngineBuilder::new()
            .sql(Arc::clone(&store) as Arc<dyn SqlGateway>)
            .clock(Arc::new(clock.clone()))
            .workflow("workflows/take-and-fail@1", wf)
            .build()
            .unwrap();
        Self {
            engine: Arc::new(engine),
            store,
            clock: clock.clone(),
        }
    }

    async fn call(&self, node: &str, input: Value) -> Value {
        self.engine.call(node, input).await.unwrap()
    }

    async fn enqueue(&self, queue: &str, id: &str, mut place: Value) {
        place["queue"] = json!(queue);
        place["id"] = json!(format!("{queue}/{id}"));
        let done = self.call("queue/enqueue@1", place).await;
        assert_eq!(done["enqueued"], true, "{id}");
    }

    async fn many(&self, queue: &str, name: &str, n: usize, place: &Value) {
        for i in 0..n {
            self.enqueue(queue, &format!("{name}-{i:04}"), place.clone())
                .await;
        }
    }

    async fn claim(&self, queue: &str, worker: &str, max: usize) -> Vec<Value> {
        let ask = json!({ "queue": queue, "worker": worker, "max": max, "leaseMs": 60_000 });
        let done = self.call("queue/claim@1", ask).await;
        done["jobs"].as_array().unwrap().clone()
    }

    async fn complete(&self, job: &Value, worker: &str) -> bool {
        let done = self
            .call(
                "queue/complete@1",
                json!({ "id": job["id"], "worker": worker }),
            )
            .await;
        done["completed"] == true
    }

    fn pass(&self, ms: u64) {
        self.clock.0.fetch_add(ms, Ordering::SeqCst);
    }
}

fn by(jobs: &[Value], field: &str) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for job in jobs {
        let name = job[field].as_str().unwrap_or("-").to_owned();
        *counts.entry(name).or_default() += 1;
    }
    counts
}

fn ids(jobs: &[Value]) -> Vec<&str> {
    jobs.iter()
        .map(|job| job["id"].as_str().unwrap().rsplit('/').next().unwrap())
        .collect()
}

fn counts<const N: usize>(want: [(&str, usize); N]) -> BTreeMap<String, usize> {
    want.map(|(name, n)| (name.to_owned(), n)).into()
}

/// Three clients queue 200, 20 and 4 jobs, the biggest first. A worker that takes them one at a
/// time, each done before the next, serves them in turns; so do claims of ten under a limit.
async fn unequal_clients_get_equal_turns(app: &App, q: &str) {
    for (name, n) in [("big", 200), ("mid", 20), ("small", 4)] {
        app.many(q, name, n, &json!({ "group": name })).await;
    }
    let mut first = Vec::new();
    for _ in 0..12 {
        let took = app.claim(q, "w", 1).await;
        assert!(app.complete(&took[0], "w").await);
        first.extend(took);
    }
    let four_each = counts([("big", 4), ("mid", 4), ("small", 4)]);
    assert_eq!(by(&first, "group"), four_each);

    let ten = app.claim(q, "w", 10).await;
    assert_eq!(by(&ten, "group"), counts([("big", 5), ("mid", 5)]));
    assert_eq!(ids(&ten).iter().filter(|id| **id == "big-0004").count(), 1);
}

/// The same between the keys of one lane, whose limit changes while its jobs run.
#[allow(clippy::cognitive_complexity)] // one story, step by step
async fn limits_change_while_jobs_run(app: &App, q: &str) {
    let lane = |key: &str| json!({ "group": "prod", "lane": "mail", "key": key });
    for (key, n) in [("a", 30), ("b", 5), ("c", 2)] {
        app.many(q, key, n, &lane(key)).await;
    }
    let limit = |mut at: Value| {
        at["queue"] = json!(q);
        app.call("queue/limit@1", at)
    };
    limit(json!({ "group": "prod", "lane": "mail", "total": 5, "each": 2 })).await;
    let five = app.claim(q, "w", 50).await;
    assert_eq!(by(&five, "key"), counts([("a", 2), ("b", 2), ("c", 1)]));
    assert_eq!(app.claim(q, "w", 50).await, NONE, "the lane is full");

    // Raised: the next claim takes more. The key's own limit wins over the lane's `each`.
    limit(json!({ "group": "prod", "lane": "mail", "total": 9 })).await;
    limit(json!({ "group": "prod", "lane": "mail", "key": "a", "total": 6 })).await;
    let four = app.claim(q, "w", 50).await;
    assert_eq!(by(&four, "key"), counts([("a", 3), ("c", 1)]));

    // Lowered under what runs, then paused: nothing starts, and nothing running is touched.
    limit(json!({ "group": "prod", "total": 0 })).await;
    assert!(app.complete(&five[0], "w").await);
    assert_eq!(app.claim(q, "w", 50).await, NONE);
    let stats = app
        .call("queue/stats@1", json!({ "queue": q, "by": "lane" }))
        .await;
    assert_eq!(
        (&stats["running"], &stats["queued"]),
        (&json!(8), &json!(28))
    );
    assert_eq!(stats["rows"][0]["lane"], "mail");

    // The pause goes away: with a time to live by itself, and with null.
    limit(json!({ "group": "prod", "total": 0, "ttlMs": 1_000 })).await;
    app.pass(1_001);
    assert_eq!(app.claim(q, "w", 1).await.len(), 1);
    let gone = limit(json!({ "group": "prod", "lane": "mail", "total": null, "each": null })).await;
    assert_eq!(gone, json!({ "total": null, "each": null }));
    let rest = app.claim(q, "w", 100).await;
    assert_eq!(by(&rest, "key").get("b"), Some(&3));
}

/// The queue's own limits: `total` over every group, `each` for a group with none.
async fn a_queue_has_limits_of_its_own(app: &App, q: &str) {
    for group in ["x", "y", "z"] {
        app.many(q, group, 9, &json!({ "group": group })).await;
    }
    let whole = json!({ "queue": q, "total": 5, "each": 2 });
    app.call("queue/limit@1", whole).await;
    let took = app.claim(q, "w", 50).await;
    assert_eq!(took.len(), 5, "{took:?}");
    assert!(by(&took, "group").values().all(|n| *n <= 2));
}

/// A worker claims and is never heard of again: the job is another's once the lease ran out, the
/// dead one cannot end or renew it, and one that renews keeps it.
async fn a_dead_worker_loses_its_jobs(app: &App, q: &str) {
    app.many(q, "job", 2, &json!({ "group": "g" })).await;
    let mine = app.claim(q, "dead", 1).await;
    let kept = app.claim(q, "alive", 1).await;
    assert_eq!(
        (&mine[0]["attempt"], &kept[0]["attempt"]),
        (&json!(1), &json!(1))
    );
    app.pass(40_000);
    let renew = |job: &Value, worker: &str| {
        let ask = json!({ "id": job["id"], "worker": worker, "leaseMs": 60_000 });
        app.call("queue/renew@1", ask)
    };
    assert_eq!(renew(&kept[0], "alive").await["renewed"], true);
    assert_eq!(app.claim(q, "next", 5).await, NONE);
    app.pass(20_000);
    let again = app.claim(q, "next", 5).await;
    assert_eq!(ids(&again), ids(&mine), "only the dead worker's job");
    assert_eq!(again[0]["attempt"], 2);
    assert_eq!(renew(&mine[0], "dead").await["renewed"], false);
    assert!(!app.complete(&mine[0], "dead").await);
    assert!(app.complete(&again[0], "next").await);
    assert!(app.complete(&kept[0], "alive").await);
}

/// Order, delay, time to live, pools, extra places, removal, and an id queued again.
#[allow(clippy::cognitive_complexity)] // one story, step by step
async fn places_and_times(app: &App, q: &str) {
    let now = app.clock.now_ms();
    app.enqueue(q, "late", json!({ "group": "g", "orderAt": now }))
        .await;
    app.enqueue(q, "early", json!({ "group": "g", "orderAt": now - 5_000 }))
        .await;
    app.enqueue(q, "far", json!({ "group": "g", "pool": "arm" }))
        .await;
    app.enqueue(q, "later", json!({ "group": "g", "delay": "10s" }))
        .await;
    app.enqueue(
        q,
        "stale",
        json!({ "group": "g", "ttl": "5s", "payload": { "n": 1 } }),
    )
    .await;
    let two = app.claim(q, "w", 2).await;
    assert_eq!(ids(&two), ["early", "late"]);
    app.pass(5_000);
    let ask = json!({ "queue": q, "worker": "w", "max": 9 });
    let expired = app.call("queue/claim@1", ask).await;
    assert_eq!(ids(expired["expired"].as_array().unwrap()), ["stale"]);
    assert_eq!(expired["expired"][0]["payload"], json!({ "n": 1 }));
    assert_eq!(expired["jobs"], json!([]));
    app.pass(5_000);
    assert_eq!(ids(&app.claim(q, "w", 9).await), ["later"]);
    let arm = json!({ "queue": q, "worker": "w", "pool": "arm" });
    let arm = app.call("queue/claim@1", arm).await;
    assert_eq!(ids(arm["jobs"].as_array().unwrap()), ["far"]);

    given_back_done_and_removed(app, q, &two).await;
    a_job_waits_for_every_place_it_needs(app, q).await;
}

/// Given back for later, then done, the id is free again; and a job leaves the queue by its id,
/// waiting or claimed.
async fn given_back_done_and_removed(app: &App, q: &str, two: &[Value]) {
    let back =
        json!({ "id": two[0]["id"], "worker": "w", "delay": "1s", "error": { "code": "x" } });
    assert_eq!(app.call("queue/release@1", back).await["released"], true);
    assert_eq!(app.claim(q, "w", 9).await, NONE);
    app.pass(1_000);
    let again = app.claim(q, "w", 9).await;
    assert_eq!(
        (ids(&again), &again[0]["attempt"]),
        (vec!["early"], &json!(2))
    );
    assert!(app.complete(&again[0], "w").await);
    app.enqueue(q, "early", json!({ "group": "g" })).await;

    // Taken off the queue while a worker has it, and while it waits.
    let remove = |id: &str| app.call("queue/remove@1", json!({ "id": format!("{q}/{id}") }));
    let running = remove("late").await;
    assert_eq!(running, json!({ "removed": true, "worker": "w" }));
    assert!(!app.complete(&two[1], "w").await);
    let waiting = remove("early").await;
    assert_eq!(waiting, json!({ "removed": true, "worker": null }));
    assert_eq!(remove("early").await["removed"], false);
}

/// A job that also needs a place in another lane waits for it, and counts there.
async fn a_job_waits_for_every_place_it_needs(app: &App, q: &str) {
    let limit = json!({ "queue": q, "group": "g", "lane": "gpu", "total": 1 });
    app.call("queue/limit@1", limit).await;
    let also = json!({ "group": "g", "lane": "mail", "also": [{ "lane": "gpu" }] });
    app.many(q, "both", 2, &also).await;
    app.enqueue(q, "gpu", json!({ "group": "g", "lane": "gpu" }))
        .await;
    let one = app.claim(q, "w", 9).await;
    assert_eq!(one.len(), 1, "{one:?}");
    assert!(app.complete(&one[0], "w").await);
    assert_eq!(app.claim(q, "w", 9).await.len(), 1);

    let both = json!({ "queue": q, "id": "p", "group": "g", "priority": 3 });
    let refused = app.engine.call("queue/enqueue@1", both).await.unwrap_err();
    assert_eq!(refused.code, "invalid_input", "{refused:?}");
}

/// In a `transaction` block the claim and the completion roll back with the block, and a job
/// queued with no place joins a queue that has limits.
async fn a_claim_rolls_back_with_its_block(app: &App, q: &str) {
    app.enqueue(q, "plain", json!({})).await;
    app.call("queue/limit@1", json!({ "queue": q, "total": 7 }))
        .await;
    app.enqueue(q, "placed", json!({})).await;
    let input = json!({ "body": { "queue": q } });
    let failed: BlokError = app
        .engine
        .call("workflows/take-and-fail@1", input)
        .await
        .unwrap_err();
    assert_eq!(failed.code, "no", "{failed:?}");
    let first = app.claim(q, "w", 9).await;
    let second = app.claim(q, "w", 9).await;
    let mut all: Vec<_> = [first, second].concat();
    all.sort_by_key(|job| job["id"].to_string());
    assert_eq!(ids(&all), ["placed", "plain"]);
    assert_eq!(all[0]["attempt"], 1, "the rolled back claim left no trace");
}

/// Four replicas, eight workers each: no limit is ever passed, no job runs twice at once, and
/// every job runs.
async fn replicas_never_pass_a_limit(apps: &[App], q: &str) {
    let app = &apps[0];
    for group in ["a", "b", "c"] {
        for key in ["k1", "k2"] {
            let place = json!({ "group": group, "lane": "l", "key": key });
            app.many(q, &format!("{group}-{key}"), 25, &place).await;
        }
        let limit = json!({ "queue": q, "group": group, "total": 4 });
        app.call("queue/limit@1", limit).await;
        let lane = json!({ "queue": q, "group": group, "lane": "l", "each": 3 });
        app.call("queue/limit@1", lane).await;
    }
    app.call("queue/limit@1", json!({ "queue": q, "total": 10 }))
        .await;
    let peak = format!(
        "SELECT grp, slot, COUNT(*) AS n FROM blok_dispatch
         WHERE queue = '{q}' AND status = 'claimed' GROUP BY grp, slot"
    );
    let workers = apps.iter().enumerate().flat_map(|(r, app)| {
        let peak = &peak;
        (0..8).map(move |w| async move {
            let (name, mut done) = (format!("{r}-{w}"), Vec::new());
            let mut idle = 0;
            while idle < 40 {
                let jobs = app.claim(q, &name, 3).await;
                let look = SqlStatement {
                    sql: peak.clone(),
                    params: vec![],
                    expect: None,
                };
                let seen = app.store.read(&[look]).await.unwrap();
                assert_limits(&seen[0].rows);
                idle = if jobs.is_empty() { idle + 1 } else { 0 };
                tokio::time::sleep(std::time::Duration::from_millis(3)).await;
                for job in jobs {
                    assert_eq!(job["attempt"], 1);
                    assert!(app.complete(&job, &name).await);
                    done.push(job["id"].as_str().unwrap().to_owned());
                }
            }
            done
        })
    });
    let done = join_all(workers).await.concat();
    let distinct: BTreeSet<_> = done.iter().collect();
    assert_eq!((done.len(), distinct.len()), (150, 150));
}

fn assert_limits(rows: &[serde_json::Map<String, Value>]) {
    let mut groups: BTreeMap<&str, i64> = BTreeMap::new();
    for row in rows {
        let n = row["n"].as_i64().unwrap();
        assert!(n <= 3, "a key passed its limit: {rows:?}");
        *groups.entry(row["grp"].as_str().unwrap()).or_default() += n;
    }
    assert!(groups.values().all(|n| *n <= 4), "a group did: {rows:?}");
    assert!(
        groups.values().sum::<i64>() <= 10,
        "the queue did: {rows:?}"
    );
}

async fn everything(on: &str, stores: Vec<Arc<SqlStore>>) {
    let clock = Hand(Arc::new(AtomicU64::new(1_798_000_000_000)));
    let apps: Vec<App> = stores
        .into_iter()
        .map(|store| App::on(store, &clock))
        .collect();
    let tag = format!("fair-{on}-{}", std::process::id());
    let q = |name: &str| format!("{tag}-{name}");
    unequal_clients_get_equal_turns(&apps[0], &q("turns")).await;
    limits_change_while_jobs_run(&apps[0], &q("limits")).await;
    a_queue_has_limits_of_its_own(&apps[0], &q("whole")).await;
    a_dead_worker_loses_its_jobs(&apps[0], &q("dead")).await;
    places_and_times(&apps[0], &q("places")).await;
    a_claim_rolls_back_with_its_block(&apps[0], &q("block")).await;
    replicas_never_pass_a_limit(&apps, &q("replicas")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fair_queues_on_sqlite() {
    everything(
        "sqlite",
        vec![Arc::new(SqlStore::in_memory_sqlite().await.unwrap())],
    )
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fair_queues_on_postgres_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let mut stores = Vec::new();
    for _ in 0..4 {
        stores.push(Arc::new(SqlStore::connect(&dsn).await.unwrap()));
    }
    everything("postgres", stores).await;
}

/// A claim costs the same however long the backlog: it steps down an index to each slot's first
/// jobs and never reads or sorts what waits behind them.
/// The rows every connection that has ended read from `blok_dispatch`: from the table, and entries
/// from its indexes. A connection reports what it read as it ends, so this waits for the others.
async fn rows_read(url: &str) -> i64 {
    let mut conn = PgConnection::connect(url).await.unwrap();
    for _ in 0..200 {
        let others: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pg_stat_activity WHERE datname = current_database()
             AND backend_type = 'client backend' AND pid <> pg_backend_pid()",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        if others == 0 {
            return sqlx::query_scalar(
                "SELECT CAST(seq_tup_read + COALESCE(idx_tup_fetch, 0)
                    + (SELECT SUM(idx_tup_read) FROM pg_stat_user_indexes
                       WHERE relname = 'blok_dispatch') AS BIGINT)
                 FROM pg_stat_user_tables WHERE relname = 'blok_dispatch'",
            )
            .fetch_one(&mut conn)
            .await
            .unwrap();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("a connection to the test's database never ended");
}

/// Counted in rows, not in time: a busy machine makes a claim slow, only reading the backlog makes
/// it read more (BLOK-325). In a database of its own, so no other test's rows are counted.
#[tokio::test]
async fn a_claim_never_reads_the_backlog_when_dsn_configured() {
    const CLAIMS: i64 = 20;
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let name = format!("fair_backlog_{}", std::process::id());
    let database = ScratchDatabase::create(&dsn, &name).await.unwrap();
    let clock = Hand(Arc::new(AtomicU64::new(1_798_000_000_000)));
    let sql = |sql: &str| SqlStatement {
        sql: sql.to_owned(),
        params: vec![],
        expect: None,
    };
    let fill =
        "INSERT INTO blok_dispatch (id, queue, payload_json, status, attempts, created_at_ms,
             grp, slot, order_ms)
         SELECT 'q/' || i, 'q', '{}', 'pending', 0, i, 'g' || (i % 3), 'l' || (i % 7), i
         FROM generate_series(1, 200000) AS i";
    let store = SqlStore::connect(database.url()).await.unwrap();
    store
        .run(&[sql(fill), sql("ANALYZE blok_dispatch")])
        .await
        .unwrap();
    drop(store);
    let before = rows_read(database.url()).await;
    let store = SqlStore::connect(database.url()).await.unwrap();
    let app = App::on(Arc::new(store), &clock);
    for _ in 0..CLAIMS {
        assert_eq!(app.claim("q", "w", 10).await.len(), 10);
    }
    drop(app);
    let each = (rows_read(database.url()).await - before) / CLAIMS;
    println!("a claim of 10 of 200,000 waiting read {each} rows");
    database.drop_database().await.unwrap();
    assert!(each > 10, "the claims were not counted");
    assert!(each < 1_000, "a claim read {each} rows");
}
