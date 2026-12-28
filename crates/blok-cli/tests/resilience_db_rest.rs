//! BLOK-480: `blokctl serve --workers` leaves a Postgres nobody uses alone, so one that suspends
//! when unused (Neon) does. The server's own log, with every connection and statement in it, says
//! whether anything asked. Suspending is played by stopping it: every session ends, the `LISTEN`s
//! too. Needs `initdb`/`pg_ctl` on PATH.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use blok_store_sql::SqlStore;
use resilience_common::{Db, Pg, Replica, as_i64, client, enqueue_job, now_ms, post};
use serde_json::{Value, json};

const PORTS: [u16; 5] = [3187, 3188, 3189, 3190, 3191];
/// `serve` looks whether it may rest after 30 s unused.
const RESTS_WITHIN: Duration = Duration::from_secs(75);

/// Every statement and connection goes to the server's log, and nothing of the server's own.
const LOG_ALL: &str = "log_statement = 'all'\nlog_connections = on\nautovacuum = off\n\
     log_checkpoints = off\ncheckpoint_timeout = 1h";

/// Waits until the server heard nothing for `still`; how long that took, `None` past `within`.
/// Asks `/ready` and `/metrics` all along, as a platform's probes do.
async fn silence(pg: &Pg, app: &Replica, still: Duration, within: Duration) -> Option<Duration> {
    let started = Instant::now();
    let (mut size, mut since) = (pg.log().len(), Instant::now());
    while since.elapsed() < still {
        if started.elapsed() > within {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let ready = reqwest::get(format!("{}/ready", app.base)).await.unwrap();
        assert_eq!(ready.status(), 200);
        reqwest::get(format!("{}/metrics", app.base)).await.unwrap();
        let now = pg.log().len();
        if now != size {
            (size, since) = (now, Instant::now());
        }
    }
    Some(started.elapsed())
}

/// The app keeps its metrics and evaluates alert rules over them, which read the database too.
fn with_alerts(dir: &Path) {
    for args in [
        "add block @blok/mail --db smtp",
        "obs add metrics --backend blok",
        "obs add alerting --backend blok --notify mail:oncall@example.com",
        "connection add smtp --name mail --field host=127.0.0.1 --field port=1025",
    ] {
        let mut run = Command::new(resilience_common::blokctl_bin());
        let out = run.args(args.split(' ')).current_dir(dir).output().unwrap();
        assert!(out.status.success(), "blokctl {args}: {out:?}");
    }
}

fn edit(path: &Path, change: impl Fn(&mut Value)) {
    let mut wf: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    change(&mut wf);
    std::fs::write(path, wf.to_string()).unwrap();
}

/// When `order`'s `step` was charged, in ms since 1970.
async fn charged_at(db: &Db, order: &str, step: &str, secs: u64) -> u64 {
    let count = "SELECT COUNT(*) AS n FROM res_charges WHERE order_id = $1 AND step = $2";
    let of = [json!(order), json!(step)];
    assert_eq!(
        db.wait_for(count, &of, 1, secs).await,
        1,
        "{order} {step} was never charged"
    );
    let at = "SELECT at_ms AS n FROM res_charges WHERE order_id = $1 AND step = $2";
    u64::try_from(as_i64(&db.rows(at, of.to_vec()).await[0]["n"])).unwrap()
}

/// An app with a queue, alert rules, a timer of 110 s and a cron four to five minutes from now, at
/// the minute (since 1970) it answers.
async fn idle_project() -> (PathBuf, u64) {
    let dir = resilience_common::project("rest", &["@blok/queue"]).await;
    with_alerts(&dir);
    let timer = dir.join("workflows/v1/timer/timer.json");
    edit(&timer, |wf| {
        wf["steps"][1]["wait"]["for"] = json!("110s");
    });
    let minute = now_ms() / 60_000 + 5;
    let schedule = format!("{} {} * * *", minute % 60, minute / 60 % 24);
    std::fs::create_dir_all(dir.join("workflows/v1/nightly")).unwrap();
    std::fs::copy(&timer, dir.join("workflows/v1/nightly/nightly.json")).unwrap();
    edit(&dir.join("workflows/v1/nightly/nightly.json"), |wf| {
        wf["name"] = json!("Nightly");
        wf["trigger"] = json!({ "cron": { "schedule": schedule, "body": { "order": "nightly" } } });
        wf["steps"].as_array_mut().unwrap().truncate(1);
    });
    (dir, minute)
}

/// The database slept and woke: no lost connection to report (BLOK-604).
fn lost_nothing(app: &Replica) {
    let log = app.log();
    assert!(!log.contains("lost its"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb/pg_ctl; run with --ignored (CI resilience step)"]
async fn an_idle_app_lets_its_database_sleep_and_misses_nothing() {
    let pg = Pg::init("rest");
    pg.configure(LOG_ALL);
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;

    let (dir, minute) = idle_project().await;
    let app = Replica::start(&dir, &pg.url, PORTS[0]).await;
    let still = Duration::from_secs(12);
    let took = silence(&pg, &app, still, RESTS_WITHIN).await;
    let took = took.unwrap_or_else(|| panic!("the app kept asking:\n{}", tail(&pg.log())));
    println!(
        "RESULT db-rest silent after {:.0} s",
        took.saturating_sub(still).as_secs_f64()
    );

    // The database suspends: its sessions end, and nothing opens one until there is work.
    pg.stop("fast");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let ready = reqwest::get(format!("{}/ready", app.base)).await.unwrap();
    assert_eq!(ready.status(), 200, "a sleeping database is no failure");
    pg.start();
    assert!(
        silence(&pg, &app, still, Duration::from_secs(16))
            .await
            .is_some(),
        "the app woke the database:\n{}",
        tail(&pg.log())
    );

    // A job queued on a database just woken runs at once.
    let asked = now_ms();
    let job = json!({ "order": "job", "ms": 0, "hold": 0 });
    let queued = enqueue_job(
        &client(),
        &format!("{}/queues/payments/jobs", app.base),
        &job,
    )
    .await;
    assert!(queued.status < 300, "{queued:?}");
    let ran = charged_at(&db, "job", "first", 20).await - asked;
    println!("RESULT db-rest first job after a rest: {ran} ms");
    assert!(ran < 1_500, "the job waited {ran} ms");

    // A run due later than a rest starts resumes on time.
    let started = post(
        &client(),
        &format!("{}/timer", app.base),
        &json!({ "order": "timer" }),
    )
    .await;
    assert_eq!(started.status, 202, "{started:?}");
    let first = charged_at(&db, "timer", "first", 5).await;
    // This test's own statements are in the log too, so it asks nothing meanwhile.
    assert!(
        silence(&pg, &app, still, RESTS_WITHIN).await.is_some(),
        "no rest before the timer:\n{}",
        tail(&pg.log())
    );
    tokio::time::sleep(Duration::from_millis(
        (first + 113_000).saturating_sub(now_ms()),
    ))
    .await;
    let late = charged_at(&db, "timer", "second", 5).await - first - 110_000;
    println!("RESULT db-rest timer late by {late} ms");
    assert!(late < 2_000, "the timer was {late} ms late");

    // So does a cron.
    tokio::time::sleep(Duration::from_millis(
        (minute * 60_000 + 3_000).saturating_sub(now_ms()),
    ))
    .await;
    let late = charged_at(&db, "nightly", "first", 5).await - minute * 60_000;
    println!("RESULT db-rest cron late by {late} ms");
    assert!(late < 2_500, "the cron was {late} ms late");
    lost_nothing(&app);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb/pg_ctl; run with --ignored (CI resilience step)"]
async fn only_a_process_alone_on_its_database_rests() {
    let pg = Pg::init("rest-two");
    pg.configure(LOG_ALL);
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dir = resilience_common::project("rest-two", &[]).await;
    let a = Replica::start(&dir, &pg.url, PORTS[1]).await;
    let b = Replica::start(&dir, &pg.url, PORTS[2]).await;
    let still = Duration::from_secs(5);
    assert!(
        silence(&pg, &a, still, Duration::from_secs(50))
            .await
            .is_none(),
        "a replica stopped listening to the other"
    );
    drop(b);
    assert!(
        silence(&pg, &a, still, RESTS_WITHIN).await.is_some(),
        "the last replica never rested:\n{}",
        tail(&pg.log())
    );

    // Routes served elsewhere without workers may start at any time and queue work here.
    let store = SqlStore::connect(&pg.url).await.unwrap();
    assert!(store.rest_look(Some(&[])).await.unwrap().alone);
    store.say_no_workers().await.unwrap();
    assert!(!store.rest_look(Some(&[])).await.unwrap().alone);
    assert!(store.rest_look(None).await.unwrap().alone);
}

/// BLOK-491: the routes start, queue a job and go, while the workers and the database sleep.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb/pg_ctl; run with --ignored (CI resilience step)"]
async fn workers_apart_from_the_routes_rest_and_hear_of_new_work() {
    let pg = Pg::init("rest-split");
    pg.configure(LOG_ALL);
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let store = SqlStore::connect(&pg.url).await.unwrap();
    let dir = resilience_common::project("rest-split", &["@blok/queue"]).await;
    let token = ("BLOK_WORKERS_TOKEN", "secret");
    let mut workers = Replica::start_with(&dir, &pg.url, PORTS[3], &[token]).await;
    let url = workers.base.clone();
    let to_workers = [token, ("BLOK_WORKERS_URL", url.as_str())];
    // The mark an older version of the routes left goes once the workers heard a notice.
    store.say_no_workers().await.unwrap();

    let still = Duration::from_secs(12);
    let queue = async |job: &str, base: &str| {
        let job = json!({ "order": job, "ms": 0, "hold": 0 });
        let queued = enqueue_job(&client(), &format!("{base}/queues/payments/jobs"), &job).await;
        assert!(queued.status < 300, "{queued:?}");
    };
    let routes = Replica::start_routes(&dir, &pg.url, PORTS[4], &to_workers).await;
    queue("warm", &routes.base).await;
    charged_at(&db, "warm", "first", 10).await;
    drop(routes);
    for round in ["one", "two"] {
        assert!(
            silence(&pg, &workers, still, RESTS_WITHIN).await.is_some(),
            "the workers kept asking:\n{}",
            tail(&pg.log())
        );
        pg.stop("fast");
        pg.start();
        let routes = Replica::start_routes(&dir, &pg.url, PORTS[4], &to_workers).await;
        let asked = now_ms();
        queue(round, &routes.base).await;
        let ran = charged_at(&db, round, "first", 20).await - asked;
        println!("RESULT db-rest job of the routes: {ran} ms");
        assert!(ran < 1_500, "the job waited {ran} ms");
        drop(routes);
    }

    // BLOK-693, BLOK-740: a server cut off from the workers shortly before it ends leaves no mark
    // and says nothing. A notice goes at most 10 s after the last one.
    let routes = Replica::start_routes(&dir, &pg.url, PORTS[4], &to_workers).await;
    queue("three", &routes.base).await;
    charged_at(&db, "three", "first", 10).await;
    workers.kill9();
    queue("cut-off", &routes.base).await;
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(!routes.log().contains("were not told"), "{}", routes.log());
    drop(routes);
    let marks = "SELECT COUNT(*) AS n FROM blok_kv WHERE kv_key = 'blok:serves-without-workers'";
    assert_eq!(db.count(marks, vec![]).await, 0);

    // Workers no notice ever reached may not rest: the mark is back.
    let routes = Replica::start_routes(&dir, &pg.url, PORTS[4], &to_workers).await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while store.rest_look(Some(&[])).await.unwrap().alone {
        assert!(Instant::now() < deadline, "no mark:\n{}", routes.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    // Away for good, the log says it.
    let deadline = Instant::now() + Duration::from_secs(90);
    while !routes.log().contains("were not told") {
        assert!(Instant::now() < deadline, "no warning:\n{}", routes.log());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// BLOK-682: a server of the routes and one of the workers stay up, and their database still sleeps.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb/pg_ctl; run with --ignored (CI resilience step)"]
async fn routes_and_workers_that_stay_up_both_rest() {
    let pg = Pg::init("rest-both");
    pg.configure(LOG_ALL);
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dir = resilience_common::project("rest-both", &["@blok/queue"]).await;
    let token = ("BLOK_WORKERS_TOKEN", "secret");
    let workers = Replica::start_with(&dir, &pg.url, PORTS[3], &[token]).await;
    let to_workers = [token, ("BLOK_WORKERS_URL", workers.base.as_str())];
    let routes = Replica::start_routes(&dir, &pg.url, PORTS[4], &to_workers).await;
    let store = SqlStore::connect(&pg.url).await.unwrap();

    let within = Duration::from_secs(120);
    for round in ["one", "two"] {
        let asked = now_ms();
        let job = json!({ "order": round, "ms": 0, "hold": 0 });
        let url = format!("{}/queues/payments/jobs", routes.base);
        let queued = enqueue_job(&client(), &url, &job).await;
        assert!(queued.status < 300, "{queued:?}");
        let ran = charged_at(&db, round, "first", 20).await - asked;
        println!("RESULT db-rest job with both up: {ran} ms");
        assert!(ran < 1_500, "the job waited {ran} ms");
        // The workers' own look counts the routes out, and not another server of workers.
        assert!(store.rest_look(Some(&[])).await.unwrap().alone);
        assert!(!store.rest_look(None).await.unwrap().alone);
        for app in [&workers, &routes] {
            assert!(
                silence(&pg, app, Duration::from_secs(12), within)
                    .await
                    .is_some(),
                "one of them kept asking:\n{}",
                tail(&pg.log())
            );
        }
        pg.stop("fast");
        pg.start();
    }

    // A page that listens to the routes must hear what the workers publish: they listen again.
    let listens =
        "SELECT COUNT(*) AS n FROM pg_stat_activity WHERE query LIKE 'LISTEN \"blok_kv\"%'";
    let page = format!("{}/__blok/realtime/sse/news", routes.base);
    let page = client().get(page).bearer_auth(resilience_common::token());
    let open = page.send().await.unwrap();
    assert_eq!(open.status(), 200);
    assert!(
        db.wait_for(listens, &[], 1, 10).await >= 1,
        "nobody listens"
    );
}

fn tail(log: &str) -> String {
    let lines: Vec<&str> = log.lines().rev().take(12).collect();
    lines.into_iter().rev().collect::<Vec<_>>().join("\n")
}
