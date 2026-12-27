//! Shared harness of the `resilience_*` tests: a private Postgres the test stops and restarts,
//! real `blokctl serve` replicas it kills with SIGKILL, and a project built from
//! `tests/fixtures/resilience`. Run them through `scripts/resilience/run.sh`.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use blok_domain::HostOs;
use blok_engine::{FakeBinaryProbe, SqlGateway, SqlStatement};
use serde_json::{Map, Value, json};

/// Every scenario uses the one private port, so they take turns.
static PG_PORT_LOCK: Mutex<()> = Mutex::new(());

pub const SECRET: &str = "resilience-test-secret-0123456789abcdef";

/// The private Postgres port (25470 unless `BLOK_RESILIENCE_PG_PORT` says otherwise).
/// Below 32768: Linux lends the ports from there on to outgoing connections.
pub fn pg_port() -> u16 {
    std::env::var("BLOK_RESILIENCE_PG_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(25470)
}

/// A fresh directory for one scenario, under the system temp dir.
pub fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-res-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A private Postgres cluster made by `initdb` in a fresh directory; stopped and deleted on drop.
pub struct Pg {
    dir: PathBuf,
    port: u16,
    pub url: String,
    _turn: MutexGuard<'static, ()>,
}

impl Pg {
    pub fn init(label: &str) -> Self {
        let turn = PG_PORT_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = fresh_dir(&format!("pg-{label}"));
        let data = dir.join("data");
        let out = Command::new("initdb")
            .arg("-D")
            .arg(&data)
            .args([
                "-U",
                "blok",
                "--auth=trust",
                "-E",
                "UTF8",
                "--locale=C",
                "--no-instructions",
            ])
            .env("LC_ALL", "C")
            .output()
            .expect("initdb is on PATH");
        assert!(out.status.success(), "initdb failed: {out:?}");
        let port = pg_port();
        let pg = Self {
            url: format!("postgres://blok@127.0.0.1:{port}/postgres"),
            dir,
            port,
            _turn: turn,
        };
        pg.start();
        pg
    }

    fn pg_ctl(&self, args: &[&str]) -> bool {
        let opts = format!(
            "-p {} -c listen_addresses=127.0.0.1 -c unix_socket_directories='' \
             -c max_connections=400 -c max_wal_size=256MB -c min_wal_size=64MB",
            self.port
        );
        Command::new("pg_ctl")
            .arg("-D")
            .arg(self.dir.join("data"))
            .arg("-l")
            .arg(self.dir.join("server.log"))
            .args(["-o", &opts, "-w", "-t", "60"])
            .args(args)
            .env("LC_ALL", "C")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    pub fn start(&self) {
        assert!(
            self.pg_ctl(&["start"]),
            "pg_ctl start failed:\n{}",
            self.log()
        );
    }

    /// `fast` closes every session cleanly; `immediate` is a crash (no shutdown checkpoint).
    pub fn stop(&self, mode: &str) {
        assert!(self.pg_ctl(&["stop", "-m", mode]), "pg_ctl stop failed");
    }

    /// Adds `lines` to the server's configuration and restarts it.
    pub fn configure(&self, lines: &str) {
        use std::io::Write as _;
        let conf = self.dir.join("data/postgresql.conf");
        let mut conf = std::fs::OpenOptions::new().append(true).open(conf).unwrap();
        writeln!(conf, "{lines}").unwrap();
        self.stop("fast");
        self.start();
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("server.log")).unwrap_or_default()
    }

    /// Bytes the cluster uses on disk.
    pub fn disk_bytes(&self) -> u64 {
        dir_bytes(&self.dir.join("data"))
    }
}

impl Drop for Pg {
    fn drop(&mut self) {
        let _ = self.pg_ctl(&["stop", "-m", "immediate"]);
        if std::env::var_os("BLOK_RESILIENCE_KEEP").is_none() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_bytes(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// The test's own connection to the database the replicas share.
pub struct Db(blok_store_sql::SqlStore);

impl Db {
    pub async fn connect(url: &str) -> Self {
        Self(
            blok_store_sql::SqlStore::connect_with_max_connections(url, 4)
                .await
                .unwrap(),
        )
    }

    pub async fn try_rows(&self, sql: &str, params: Vec<Value>) -> Option<Vec<Map<String, Value>>> {
        let statement = SqlStatement {
            sql: sql.to_owned(),
            params,
            expect: None,
        };
        let mut out = self.0.run(&[statement]).await.ok()?;
        Some(out.remove(0).rows)
    }

    /// Retries a few times: after a Postgres restart each pooled connection fails once.
    pub async fn rows(&self, sql: &str, params: Vec<Value>) -> Vec<Map<String, Value>> {
        for _ in 0..10 {
            if let Some(rows) = self.try_rows(sql, params.clone()).await {
                return rows;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        panic!("query failed: {sql} {params:?}")
    }

    /// The `n` column of the one row `sql` returns.
    pub async fn count(&self, sql: &str, params: Vec<Value>) -> i64 {
        let rows = self.rows(sql, params).await;
        as_i64(&rows[0]["n"])
    }

    /// Polls `sql` until its `n` reaches `want`, for up to `secs`; the last `n` seen.
    pub async fn wait_for(&self, sql: &str, params: &[Value], want: i64, secs: u64) -> i64 {
        let deadline = Instant::now() + Duration::from_secs(secs);
        let mut seen = -1;
        while Instant::now() < deadline {
            if let Some(rows) = self.try_rows(sql, params.to_vec()).await {
                seen = as_i64(&rows[0]["n"]);
                if seen >= want {
                    return seen;
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        seen
    }

    /// The table every charge writes one row to: one row is one effect.
    pub async fn create_charges(&self) {
        self.rows(
            "CREATE TABLE IF NOT EXISTS res_charges (order_id TEXT NOT NULL, step TEXT NOT NULL, \
             run_id TEXT NOT NULL, at_ms BIGINT NOT NULL)",
            vec![],
        )
        .await;
    }
}

/// Postgres returns COUNT as a number or, through some drivers, a string.
pub fn as_i64(v: &Value) -> i64 {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(-1)
}

/// A project made by `blokctl init` with the resilience nodes and workflows copied in.
pub async fn project(label: &str, blocks: &[&str]) -> PathBuf {
    let dir = fresh_dir(label);
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("bun", "1.4.5");
    blokctl(&dir, &["init", ".", "--runtimes", "runtime.bun"], &probe).await;
    for block in blocks {
        blokctl(&dir, &["add", "block", block, "--db", "sql"], &probe).await;
    }
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/resilience");
    copy_tree(&fixtures, &dir);
    dir
}

async fn blokctl(dir: &Path, args: &[&str], probe: &FakeBinaryProbe) {
    use clap::Parser;
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    let cli = blok_cli::Cli::parse_from(full);
    blok_cli::execute_cli(cli, dir, probe)
        .await
        .unwrap_or_else(|e| panic!("blokctl {args:?} failed: {}", e.message));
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

/// The `blokctl` binary the replicas run: `BLOK_RESILIENCE_BIN` (a private copy the scripts
/// make, so another build in the shared `target/` cannot swap it mid-test) or Cargo's.
pub fn blokctl_bin() -> PathBuf {
    std::env::var_os("BLOK_RESILIENCE_BIN").map_or_else(
        || PathBuf::from(env!("CARGO_BIN_EXE_blokctl")),
        PathBuf::from,
    )
}

/// A bearer token the Studio API (signals) and the `@blok/queue` enqueue route accept.
pub fn token() -> String {
    let exp = now_ms() / 1000 + 86_400;
    blok_http::sign_jwt_hs256(
        SECRET.as_bytes(),
        &json!({ "sub": "resilience", "roles": ["admin"], "scope": "blok:studio", "exp": exp }),
    )
}

pub fn now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// One `blokctl serve --workers --studio` replica as a real process, killed with `SIGKILL` on drop.
pub struct Replica {
    child: std::process::Child,
    log: PathBuf,
    pub port: u16,
    pub base: String,
}

impl Drop for Replica {
    fn drop(&mut self) {
        self.kill9();
    }
}

impl Replica {
    pub async fn start(dir: &Path, dsn: &str, port: u16) -> Self {
        Self::start_with(dir, dsn, port, &[]).await
    }

    /// [`Replica::start`] with more environment variables.
    pub async fn start_with(dir: &Path, dsn: &str, port: u16, env: &[(&str, &str)]) -> Self {
        Self::start_args(dir, dsn, port, env, &[]).await
    }

    /// [`Replica::start_with`] with more arguments of `blokctl serve`.
    pub async fn start_args(
        dir: &Path,
        dsn: &str,
        port: u16,
        env: &[(&str, &str)],
        args: &[&str],
    ) -> Self {
        let args = [&["--workers", "--studio"], args].concat();
        Self::serve(dir, dsn, port, env, &args).await
    }

    /// `blokctl serve` of the routes alone, whose workers are another process.
    pub async fn start_routes(dir: &Path, dsn: &str, port: u16, env: &[(&str, &str)]) -> Self {
        Self::serve(dir, dsn, port, env, &[]).await
    }

    async fn serve(dir: &Path, dsn: &str, port: u16, env: &[(&str, &str)], args: &[&str]) -> Self {
        let log = dir.join(format!("serve-{port}-{}.log", now_ms()));
        let child = Command::new(blokctl_bin())
            .envs(env.iter().copied())
            .arg("--cwd")
            .arg(dir)
            .args(["serve", "--host", "127.0.0.1", "--port", &port.to_string()])
            .args(["--db", dsn])
            .args(args)
            .env("BLOK_JWT_SECRET", SECRET)
            // The payment provider some scenarios call runs on this machine.
            .env("BLOK_HTTP_ALLOW_PRIVATE", "1")
            .env_remove("DATABASE_URL")
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        let mut replica = Self {
            child,
            log,
            port,
            base: format!("http://127.0.0.1:{port}"),
        };
        replica.wait_healthy().await;
        replica
    }

    async fn wait_healthy(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline {
            assert!(
                self.child.try_wait().unwrap().is_none(),
                "blokctl serve exited:\n{}",
                self.log()
            );
            let health = reqwest::get(format!("{}/health", self.base)).await;
            if health.is_ok_and(|res| res.status().is_success()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!("blokctl serve never became healthy:\n{}", self.log());
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Whether the process is still running.
    pub fn alive(&mut self) -> bool {
        self.child.try_wait().is_ok_and(|s| s.is_none())
    }

    /// SIGKILL, as a container runtime that gives up on a process does.
    pub fn kill9(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    /// Resident memory of the replica and its workers (the processes it started), in KiB.
    pub fn rss_kb(&self) -> u64 {
        tree_rss_kb(self.pid())
    }
}

/// `ps` of every process: the RSS of `root` plus all of its descendants.
fn tree_rss_kb(root: u32) -> u64 {
    let Ok(out) = Command::new("ps")
        .args(["-A", "-o", "pid=,ppid=,rss="])
        .output()
    else {
        return 0;
    };
    let table: Vec<(u32, u32, u64)> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut cols = line.split_whitespace().map(str::parse::<u64>);
            let (Some(Ok(child)), Some(Ok(parent)), Some(Ok(rss))) =
                (cols.next(), cols.next(), cols.next())
            else {
                return None;
            };
            Some((u32::try_from(child).ok()?, u32::try_from(parent).ok()?, rss))
        })
        .collect();
    let mut tree = vec![root];
    let mut i = 0;
    while i < tree.len() {
        let parent = tree[i];
        tree.extend(table.iter().filter(|r| r.1 == parent).map(|r| r.0));
        i += 1;
    }
    table
        .iter()
        .filter(|r| tree.contains(&r.0))
        .map(|r| r.2)
        .sum()
}

/// One HTTP answer: `status` 0 when the request never got one (connection refused, reset, timeout).
#[derive(Debug, Clone)]
pub struct Answer {
    pub status: u16,
    pub ms: f64,
    pub body: Value,
}

pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_mins(2))
        .build()
        .unwrap()
}

/// Sends one request; a transport error is an `Answer` with status 0, never a panic.
pub async fn send(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    headers: &[(&str, &str)],
    body: &Value,
) -> Answer {
    let started = Instant::now();
    let mut req = client.request(method, url);
    for (name, val) in headers {
        req = req.header(*name, *val);
    }
    if !body.is_null() {
        req = req.json(body);
    }
    let (status, body) = match req.send().await {
        Ok(res) => {
            let status = res.status().as_u16();
            (status, res.json().await.unwrap_or(Value::Null))
        }
        Err(err) => (0, json!({ "transport": err.to_string() })),
    };
    Answer {
        status,
        ms: started.elapsed().as_secs_f64() * 1000.0,
        body,
    }
}

pub async fn post(client: &reqwest::Client, url: &str, body: &Value) -> Answer {
    send(client, reqwest::Method::POST, url, &[], body).await
}

/// `POST /queues/<queue>/jobs` as an admin, keyed by the job's order (one job per order).
pub async fn enqueue_job(client: &reqwest::Client, url: &str, body: &Value) -> Answer {
    let bearer = format!("Bearer {}", token());
    let key = format!("job-{}", body["order"].as_str().unwrap_or("?"));
    let headers = [
        ("authorization", bearer.as_str()),
        ("idempotency-key", key.as_str()),
    ];
    send(client, reqwest::Method::POST, url, &headers, body).await
}

/// The `p`-th percentile (0..=100) of `values`, nearest rank; 0 when empty.
pub fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    let rank = ((p / 100.0) * sorted.len() as f64).ceil().max(1.0) as usize;
    sorted[rank.min(sorted.len()) - 1]
}

/// What the database says about every order whose id starts with a prefix: its runs and the
/// charges they made. "Lost" and "doubled" are read from here, never from the HTTP answers.
#[derive(Debug, Default)]
pub struct Audit {
    /// order -> statuses of its runs (more than one run for an order is a doubling).
    pub runs: std::collections::BTreeMap<String, Vec<String>>,
    /// order -> generations of its runs: how many times each run was taken.
    pub holders: std::collections::BTreeMap<String, Vec<i64>>,
    /// (order, step) -> charges recorded.
    pub charges: std::collections::BTreeMap<(String, String), i64>,
    /// Errors of the runs that did not complete: `(order, status, error_text)`.
    pub errors: Vec<(String, String, String)>,
}

impl Audit {
    /// The runs of `workflow` (its file name: `pay`, `deliver`) whose input mentions `prefix`.
    pub async fn read(db: &Db, workflow: &str, prefix: &str) -> Self {
        let mut audit = Self::default();
        let runs = db
            .rows(
                "SELECT status, input_json, error_text, generation FROM blok_runs \
                 WHERE input_json LIKE $1 AND workflow_id LIKE $2",
                vec![
                    json!(format!("%{prefix}%")),
                    json!(format!("%/{workflow}@%")),
                ],
            )
            .await;
        for row in runs {
            let input: Value = row["input_json"]
                .as_str()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or(Value::Null);
            let order = input["body"]["order"].as_str().unwrap_or("?").to_owned();
            let status = row["status"].as_str().unwrap_or("?").to_owned();
            if status != "completed" {
                let error = row["error_text"].as_str().unwrap_or("").to_owned();
                audit.errors.push((order.clone(), status.clone(), error));
            }
            let generation = as_i64(&row["generation"]);
            audit
                .holders
                .entry(order.clone())
                .or_default()
                .push(generation);
            audit.runs.entry(order).or_default().push(status);
        }
        let charges = db
            .rows(
                "SELECT order_id, step, COUNT(*) AS n FROM res_charges WHERE order_id LIKE $1 \
                 GROUP BY order_id, step",
                vec![json!(format!("{prefix}%"))],
            )
            .await;
        for row in charges {
            let key = (
                row["order_id"].as_str().unwrap_or("?").to_owned(),
                row["step"].as_str().unwrap_or("?").to_owned(),
            );
            audit.charges.insert(key, as_i64(&row["n"]));
        }
        audit
    }

    pub fn charge(&self, order: &str, step: &str) -> i64 {
        self.charges
            .get(&(order.to_owned(), step.to_owned()))
            .copied()
            .unwrap_or(0)
    }

    /// Runs not yet `completed` (running, waiting, failed, ...).
    pub fn unfinished(&self) -> usize {
        self.runs
            .values()
            .flatten()
            .filter(|s| s.as_str() != "completed")
            .count()
    }

    /// Effects that happened more than once: (order, step, times).
    pub fn doubled(&self) -> Vec<(String, String, i64)> {
        self.charges
            .iter()
            .filter(|(_, n)| **n > 1)
            .map(|((o, s), n)| (o.clone(), s.clone(), *n))
            .collect()
    }

    /// Orders with more than one run.
    pub fn doubled_runs(&self) -> Vec<String> {
        self.runs
            .iter()
            .filter(|(_, r)| r.len() > 1)
            .map(|(o, _)| o.clone())
            .collect()
    }

    /// Completed runs that lack one of their two charges.
    pub fn lost_effects(&self) -> Vec<String> {
        self.runs
            .iter()
            .filter(|(o, r)| {
                r.iter().any(|s| s == "completed")
                    && (self.charge(o, "first") == 0 || self.charge(o, "second") == 0)
            })
            .map(|(o, _)| o.clone())
            .collect()
    }

    /// Charges of orders that have no run at all.
    pub fn orphans(&self) -> Vec<String> {
        self.charges
            .keys()
            .filter(|(o, _)| !self.runs.contains_key(o))
            .map(|(o, _)| o.clone())
            .collect()
    }

    /// `generation -> runs`: a run taken once more than it needed shows a higher generation.
    pub fn generations(&self) -> std::collections::BTreeMap<i64, usize> {
        let mut counts = std::collections::BTreeMap::new();
        for generation in self.holders.values().flatten() {
            *counts.entry(*generation).or_insert(0) += 1;
        }
        counts
    }

    pub fn status_counts(&self) -> std::collections::BTreeMap<String, usize> {
        let mut counts = std::collections::BTreeMap::new();
        for status in self.runs.values().flatten() {
            *counts.entry(status.clone()).or_insert(0) += 1;
        }
        counts
    }
}

/// Waits until no run of `workflow` and `prefix` is in a state a worker still moves (running,
/// waiting, unwinding, queued), for up to `secs`; the audit at that moment.
pub async fn settle(db: &Db, workflow: &str, prefix: &str, secs: u64) -> Audit {
    let deadline = Instant::now() + Duration::from_secs(secs);
    let moving = "SELECT COUNT(*) AS n FROM blok_runs WHERE input_json LIKE $1 \
                  AND workflow_id LIKE $2 AND status IN ('running', 'waiting', 'unwinding', 'queued')";
    let params = vec![
        json!(format!("%{prefix}%")),
        json!(format!("%/{workflow}@%")),
    ];
    while Instant::now() < deadline {
        let left = db.try_rows(moving, params.clone()).await;
        if left.is_some_and(|rows| as_i64(&rows[0]["n"]) == 0) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Audit::read(db, workflow, prefix).await
}

/// One request of a load: the order it carried, when it was sent, and its answer.
#[derive(Debug, Clone)]
pub struct Shot {
    pub order: String,
    pub sent_ms: u64,
    pub answer: Answer,
}

/// Closed-loop load: `workers` tasks each send one request after the other until stopped.
pub struct Load {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    tasks: Vec<tokio::task::JoinHandle<Vec<Shot>>>,
}

impl Load {
    /// POSTs `path` on the replicas in turn, with `body` plus a fresh `order` each time.
    pub fn start(bases: &[String], path: &str, prefix: &str, workers: usize, body: &Value) -> Self {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let tasks = (0..workers)
            .map(|w| {
                let (stop, bases) = (stop.clone(), bases.to_vec());
                let (path, prefix, body) = (path.to_owned(), prefix.to_owned(), body.clone());
                tokio::spawn(async move {
                    let client = client();
                    let mut shots = Vec::new();
                    let mut i = 0usize;
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        let order = format!("{prefix}-w{w}-{i}");
                        let mut payload = body.clone();
                        payload["order"] = json!(order);
                        let url = format!("{}{path}", bases[(w + i) % bases.len()]);
                        let sent_ms = now_ms();
                        let answer = post(&client, &url, &payload).await;
                        if answer.status == 0 {
                            // A refused connection answers at once: do not spin on it.
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                        shots.push(Shot {
                            order,
                            sent_ms,
                            answer,
                        });
                        i += 1;
                    }
                    shots
                })
            })
            .collect();
        Self { stop, tasks }
    }

    /// Stops sending and waits for the requests in flight; every shot, oldest first.
    pub async fn finish(self) -> Vec<Shot> {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut shots = Vec::new();
        for task in self.tasks {
            shots.extend(task.await.unwrap());
        }
        shots.sort_by_key(|s| s.sent_ms);
        shots
    }
}

/// `status -> count` of the answers, with the error code of the failed ones (`500 store_sql_error`).
pub fn answer_counts(shots: &[Shot]) -> std::collections::BTreeMap<String, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for shot in shots {
        let code = shot.answer.body["error"]["code"]
            .as_str()
            .or_else(|| shot.answer.body["code"].as_str())
            .or_else(|| shot.answer.body["error"].as_str())
            .unwrap_or("");
        let key = format!("{} {code}", shot.answer.status).trim().to_owned();
        *counts.entry(key).or_insert(0) += 1;
    }
    counts
}
