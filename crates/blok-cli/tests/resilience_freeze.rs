//! BLOK-241: `blokctl serve` frozen and restored. The process is stopped with `SIGSTOP` and its
//! database is reached through a proxy that goes silent meanwhile (the connections stay open and
//! never answer, as after a snapshot restored elsewhere): the first request after the restore must
//! be served, on what the database holds by then, and no step may run a second time. Run with
//! `scripts/resilience/run.sh freeze`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use resilience_common::{Answer, Db, Pg, Replica, as_i64, client, post, send};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};

const PORTS: [u16; 2] = [3185, 3186];
const TOKEN: &str = "freeze-token-of-the-host";
/// Past the 30 s a run and a job are leased for.
const PAST_THE_LEASE: Duration = Duration::from_secs(33);

fn signal(replica: &Replica, name: &str) {
    let pid = replica.pid().to_string();
    let done = Command::new("kill").args([name, &pid]).status().unwrap();
    assert!(done.success());
}

/// The two sockets of one proxied connection: the app's and the database's.
type Pair = Arc<(TcpStream, TcpStream)>;

/// A TCP proxy to `target` whose open connections can be made to go silent.
struct Proxy {
    port: u16,
    open: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    /// The sockets of silenced connections, kept so neither side sees them close.
    kept: Arc<Mutex<Vec<Pair>>>,
}

impl Proxy {
    async fn start(target: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let open: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>> = Arc::default();
        let kept: Arc<Mutex<Vec<Pair>>> = Arc::default();
        let (tasks, sockets) = (Arc::clone(&open), Arc::clone(&kept));
        tokio::spawn(async move {
            while let Ok((inside, _)) = listener.accept().await {
                let Ok(outside) = TcpStream::connect(("127.0.0.1", target)).await else {
                    continue;
                };
                let pair = Arc::new((inside, outside));
                sockets.lock().unwrap().push(Arc::clone(&pair));
                let (one, two) = (Arc::clone(&pair), pair);
                let mut tasks = tasks.lock().unwrap();
                tasks.push(tokio::spawn(async move { pump(&one.0, &one.1).await }));
                tasks.push(tokio::spawn(async move { pump(&two.1, &two.0).await }));
            }
        });
        Self { port, open, kept }
    }

    /// Every connection open now carries nothing more, and stays open.
    fn silence(&self) -> usize {
        let tasks = std::mem::take(&mut *self.open.lock().unwrap());
        tasks.iter().for_each(tokio::task::JoinHandle::abort);
        self.kept.lock().unwrap().len()
    }
}

async fn pump(from: &TcpStream, to: &TcpStream) {
    let mut buf = vec![0_u8; 65_536];
    loop {
        from.readable().await.unwrap();
        let n = match from.try_read(&mut buf) {
            Ok(n) => n,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => 0,
        };
        if n == 0 {
            let _ = close_writes(to);
            return;
        }
        let mut sent = 0;
        while sent < n {
            to.writable().await.unwrap();
            match to.try_write(&buf[sent..n]) {
                Ok(m) => sent += m,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return,
            }
        }
    }
}

/// Ends the write side, so the peer sees the close.
fn close_writes(to: &TcpStream) -> std::io::Result<()> {
    use std::os::fd::AsFd;
    let std = std::net::TcpStream::from(to.as_fd().try_clone_to_owned()?);
    std.shutdown(std::net::Shutdown::Write)
}

async fn get(base: &str, path: &str) -> Answer {
    let url = format!("{base}{path}");
    send(&client(), reqwest::Method::GET, &url, &[], &Value::Null).await
}

async fn pay(base: &str, order: &str, ms: u64) -> Answer {
    let body = json!({ "order": order, "ms": ms, "hold": 0 });
    post(&client(), &format!("{base}/pay"), &body).await
}

async fn host_asks(base: &str, path: &str, token: &str) -> Answer {
    let bearer = format!("Bearer {token}");
    let headers = [("authorization", bearer.as_str())];
    let url = format!("{base}/__blok/{path}");
    send(
        &client(),
        reqwest::Method::POST,
        &url,
        &headers,
        &Value::Null,
    )
    .await
}

/// What another replica would write: the value of the one key the `flag` route reads.
async fn set_flag(db: &Db, value: &str) {
    db.rows(
        "INSERT INTO blok_kv (kv_key, value_json, version, updated_at_ms) VALUES ('flag', $1, 1, 1) \
         ON CONFLICT (kv_key) DO UPDATE SET value_json = excluded.value_json",
        vec![json!(json!(value).to_string())],
    )
    .await;
}

/// Puts one job on the `payments` queue, due in `delay_ms`; when it is due.
async fn queue(db: &Db, order: &str, ms: u64, delay_ms: u64) -> u64 {
    let due = resilience_common::now_ms() + delay_ms;
    let payload = json!({ "order": order, "ms": ms, "hold": 0 }).to_string();
    db.rows(
        "INSERT INTO blok_dispatch (id, queue, payload_json, status, attempts, created_at_ms, \
         run_after_ms) VALUES ($1, 'payments', $2, 'pending', 0, 1, $3)",
        vec![json!(order), json!(payload), json!(due)],
    )
    .await;
    due
}

async fn charges(db: &Db, order: &str) -> Vec<(String, i64)> {
    let sql = "SELECT step, COUNT(*) AS n FROM res_charges WHERE order_id = $1 GROUP BY step ORDER BY step";
    let rows = db.rows(sql, vec![json!(order)]).await;
    rows.iter()
        .map(|r| (r["step"].as_str().unwrap().to_owned(), as_i64(&r["n"])))
        .collect()
}

fn once() -> Vec<(String, i64)> {
    vec![("first".to_owned(), 1), ("second".to_owned(), 1)]
}

const CHARGED: &str = "SELECT COUNT(*) AS n FROM res_charges WHERE order_id = $1";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "about 30 seconds: scripts/resilience/run.sh freeze"]
async fn the_first_request_after_a_restore_is_served_on_new_connections() {
    let pg = Pg::init("freeze-dark");
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let proxy = Proxy::start(resilience_common::pg_port()).await;
    let dsn = format!("postgres://blok@127.0.0.1:{}/postgres", proxy.port);
    let dir = resilience_common::project("freeze-dark", &[]).await;
    let app = Replica::start(&dir, &dsn, PORTS[0]).await;
    set_flag(&db, "before").await;
    assert_eq!(pay(&app.base, "warm", 1).await.status, 200);
    assert_eq!(get(&app.base, "/flag").await.body["value"], "before");

    for round in 0..3 {
        signal(&app, "-STOP");
        let silenced = proxy.silence();
        assert!(silenced > 0);
        let value = format!("written while frozen {round}");
        set_flag(&db, &value).await;
        tokio::time::sleep(Duration::from_secs(4)).await;
        signal(&app, "-CONT");
        // Together: neither may be served from before the freeze, whichever is first.
        let order = format!("restored-{round}");
        let (flag, paid) = tokio::join!(get(&app.base, "/flag"), pay(&app.base, &order, 1));
        println!(
            "RESULT freeze-dark round={round} flag_ms={:.0} pay_ms={:.0}",
            flag.ms, paid.ms
        );
        assert_eq!(
            (flag.status, paid.status),
            (200, 200),
            "{flag:?} {paid:?}\n{}",
            app.log()
        );
        assert_eq!(flag.body["value"], value.as_str());
        assert!(paid.ms < 3_000.0 && flag.ms < 3_000.0, "{flag:?} {paid:?}");
        assert_eq!(charges(&db, &order).await, once());
        // The workers and their LISTEN connections are back too.
        let job = format!("job-{round}");
        queue(&db, &job, 1, 0).await;
        assert_eq!(
            db.wait_for(CHARGED, &[json!(job)], 2, 10).await,
            2,
            "{}",
            app.log()
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "about 15 seconds: scripts/resilience/run.sh freeze"]
async fn a_prepared_freeze_waits_for_the_work_and_closes_every_connection() {
    let pg = Pg::init("freeze-ask");
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dsn = format!("{}?application_name=frozen-app", pg.url);
    let dir = resilience_common::project("freeze-ask", &[]).await;
    let env = [("BLOK_FREEZE_TOKEN", TOKEN)];
    let app = Replica::start_with(&dir, &dsn, PORTS[0], &env).await;
    let open = "SELECT COUNT(*) AS n FROM pg_stat_activity WHERE application_name = 'frozen-app'";

    assert_eq!(host_asks(&app.base, "freeze", "wrong").await.status, 401);
    let base = app.base.clone();
    let run = tokio::spawn(async move { pay(&base, "busy", 4_000).await });
    assert_eq!(db.wait_for(CHARGED, &[json!("busy")], 1, 10).await, 1);
    let refused = host_asks(&app.base, "freeze", TOKEN).await;
    assert_eq!(
        (refused.status, &refused.body["frozen"]),
        (409, &json!(false))
    );
    assert!(as_i64(&refused.body["busy"]["work"]) > 0, "{refused:?}");
    assert_eq!(run.await.unwrap().status, 200);

    let due = queue(&db, "later", 1, 3_600_000).await;
    for round in 0..3 {
        let asked = host_asks(&app.base, "freeze", TOKEN).await;
        println!("RESULT freeze-ask round={round} ms={:.0}", asked.ms);
        assert_eq!(asked.status, 200, "{asked:?}\n{}", app.log());
        let at = asked.body["nextAt"].as_str().unwrap();
        let at = chrono::DateTime::parse_from_rfc3339(at).unwrap();
        assert_eq!(u64::try_from(at.timestamp_millis()).unwrap(), due);
        // No poll opens one again, and the liveness probe does not end the freeze.
        assert_eq!(get(&app.base, "/health").await.status, 200);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(db.count(open, vec![]).await, 0);
        let order = format!("asked-{round}");
        let paid = pay(&app.base, &order, 1).await;
        assert_eq!(paid.status, 200, "{paid:?}\n{}", app.log());
        assert_eq!(charges(&db, &order).await, once());
    }
    // A host that prepares a freeze and never comes gets a working app back.
    assert_eq!(host_asks(&app.base, "freeze", TOKEN).await.status, 200);
    queue(&db, "forgotten", 1, 0).await;
    assert_eq!(db.wait_for(CHARGED, &[json!("forgotten")], 2, 25).await, 2);
}

async fn both_charged(db: &Db, secs: u64, by: &Replica) {
    for order in ["run", "job"] {
        let n = db.wait_for(CHARGED, &[json!(order)], 2, secs).await;
        assert_eq!(n, 2, "{order}: {}", by.log());
    }
}

/// The steps with effects that started more than once.
async fn started_twice(db: &Db) -> Vec<serde_json::Map<String, Value>> {
    let starts = "SELECT run_id, step_key, COUNT(*) AS n FROM blok_run_events \
                  WHERE kind = 'started' GROUP BY run_id, step_key HAVING COUNT(*) > 1";
    db.rows(starts, vec![]).await
}

async fn nothing_ran_twice(db: &Db, label: &str, app: &Replica) {
    // Time for a step started twice to show.
    tokio::time::sleep(Duration::from_secs(6)).await;
    for order in ["run", "job"] {
        assert_eq!(charges(db, order).await, once(), "{order}\n{}", app.log());
    }
    let twice = started_twice(db).await;
    println!("RESULT {label} started_twice={}", twice.len());
    assert!(twice.is_empty(), "{twice:?}\n{}", app.log());
}

/// A run and a job under way when the process is frozen for longer than their leases: the answer
/// of the run's caller, how many times a run was taken at most, and what the process logged.
async fn frozen_mid_run(label: &str, other: bool) -> (Answer, i64, String) {
    let pg = Pg::init(label);
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dir = resilience_common::project(label, &[]).await;
    let app = Replica::start(&dir, &pg.url, PORTS[0]).await;
    let base = app.base.clone();
    let run = tokio::spawn(async move { pay(&base, "run", 3_000).await });
    queue(&db, "job", 3_000, 0).await;
    for order in ["run", "job"] {
        assert_eq!(db.wait_for(CHARGED, &[json!(order)], 1, 10).await, 1);
    }
    signal(&app, "-STOP");
    let _second = if other {
        let second = Replica::start(&dir, &pg.url, PORTS[1]).await;
        both_charged(&db, 90, &second).await; // It takes both over and finishes them.
        Some(second)
    } else {
        tokio::time::sleep(PAST_THE_LEASE).await;
        None
    };
    signal(&app, "-CONT");
    let answer = run.await.unwrap();
    both_charged(&db, 20, &app).await;
    nothing_ran_twice(&db, label, &app).await;
    let taken = "SELECT MAX(generation) AS n FROM blok_runs";
    (answer, db.count(taken, vec![]).await, app.log())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "about 1 minute: scripts/resilience/run.sh freeze"]
async fn a_run_frozen_past_its_lease_goes_on_where_it_was() {
    let (answer, taken, log) = frozen_mid_run("freeze-alone", false).await;
    assert_eq!(answer.status, 200, "{answer:?}\n{log}");
    assert_eq!(taken, 1, "it claimed its own run\n{log}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "about 1 minute: scripts/resilience/run.sh freeze"]
async fn a_run_another_replica_took_meanwhile_is_left_to_it() {
    let (_, taken, _) = frozen_mid_run("freeze-taken", true).await;
    assert_eq!(taken, 2);
}

/// BLOK-765: a pause longer than a short lease, and too short for the process to notice it was
/// away. Three runs, each at another moment of its lease, go on where they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "about 15 seconds: scripts/resilience/run.sh freeze short_pause"]
async fn a_short_pause_past_a_short_lease_stops_no_run() {
    let pg = Pg::init("freeze-short");
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dir = resilience_common::project("freeze-short", &[]).await;
    let env = [("BLOK_RUN_LEASE_MS", "3000")];
    let app = Replica::start_with(&dir, &pg.url, PORTS[0], &env).await;
    let mut runs = Vec::new();
    for order in ["a", "b", "c"] {
        let base = app.base.clone();
        runs.push(tokio::spawn(async move { pay(&base, order, 6_000).await }));
        assert_eq!(db.wait_for(CHARGED, &[json!(order)], 1, 10).await, 1);
        tokio::time::sleep(Duration::from_millis(330)).await;
    }
    signal(&app, "-STOP");
    tokio::time::sleep(Duration::from_millis(2_700)).await;
    signal(&app, "-CONT");
    for run in runs {
        let answer = run.await.unwrap();
        assert_eq!(answer.status, 200, "{answer:?}\n{}", app.log());
    }
    for order in ["a", "b", "c"] {
        assert_eq!(charges(&db, order).await, once(), "{order}\n{}", app.log());
    }
    let taken = "SELECT MAX(generation) AS n FROM blok_runs";
    assert_eq!(db.count(taken, vec![]).await, 1, "{}", app.log());
    let twice = started_twice(&db).await;
    assert!(twice.is_empty(), "{twice:?}");
}
