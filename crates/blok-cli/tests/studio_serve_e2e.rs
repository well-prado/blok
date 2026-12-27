//! `blokctl studio serve` (BLOK-453): Studio in a process of its own acts through the database.
//! Real processes on SQLite and, with `BLOK_TEST_POSTGRES_URL`, on Postgres: whichever of the two
//! is killed in the middle of an action, it is done once.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use blok_engine::studio_access::random_hex;
use blok_engine::{SqlGateway, SqlStatement};
use blok_store_sql::{ScratchDatabase, SqlStore};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");

struct Process {
    child: Child,
    base: String,
}

impl Drop for Process {
    fn drop(&mut self) {
        self.kill();
    }
}

impl Process {
    /// `kill -9`.
    fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    fn signal(&self, name: &str) {
        let pid = self.child.id().to_string();
        let sent = Command::new("kill").args([name, &pid]).status().unwrap();
        assert!(sent.success());
    }

    /// Stops it as a platform does, and waits.
    fn stop(mut self) {
        self.signal("-TERM");
        assert!(self.child.wait().unwrap().success());
    }

    /// Resident memory, in MB.
    fn resident(&self) -> u64 {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.child.id())).unwrap();
        let line = status.lines().find(|l| l.starts_with("VmRSS:")).unwrap();
        let kb = line.split_whitespace().nth(1).unwrap();
        kb.parse::<u64>().unwrap() / 1024
    }
}

/// Every file of the project but the database and the log, with when it was last written.
fn files(dir: &Path) -> Vec<(PathBuf, SystemTime)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            found.extend(files(&path));
        } else if !name.starts_with("app.sqlite") && name != "log" {
            found.push((path.clone(), path.metadata().unwrap().modified().unwrap()));
        }
    }
    found.sort();
    found
}

struct Shop {
    dir: PathBuf,
    dsn: String,
    db: SqlStore,
    scratch: Option<ScratchDatabase>,
}

fn write(path: &Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, value.to_string()).unwrap();
}

impl Shop {
    async fn on(dsn: String, scratch: Option<ScratchDatabase>) -> Self {
        let name = format!("blok-apart-{}", &random_hex().unwrap()[..12]);
        let dir = std::env::temp_dir().join(name);
        let config = json!({ "name": "shop", "version": "1.0.0", "runtimes": {} });
        write(&dir.join("blok.json"), &config);
        let count = |name: &str| {
            json!({ "name": name, "node": "counter/incr@1",
                "inputs": { "key": format!("{name}:${{request.body.order}}") } })
        };
        let pay = json!({
            "name": "pay", "version": "1.0.0", "description": "Takes a payment.",
            "trigger": { "http": { "method": "POST", "path": "/pay",
                "errors": { "invalid_input": 400 }, "body": { "type": "object", "required": ["order"],
                    "properties": { "order": { "type": "string" } } } } },
            "steps": [count("asked"), { "name": "go", "wait": { "event": "go", "timeout": "1h" } },
                count("paid")],
        });
        write(&dir.join("workflows/v1/pay/pay.json"), &pay);
        let dsn = dsn.replace("{dir}", &dir.display().to_string());
        std::fs::create_dir_all(dir.join(".blok")).unwrap();
        let db = SqlStore::connect(&dsn).await.unwrap();
        Self {
            dir,
            dsn,
            db,
            scratch,
        }
    }

    /// The same app on each database there is to test on.
    async fn each() -> Vec<Self> {
        let sqlite = "sqlite://{dir}/app.sqlite?mode=rwc".to_owned();
        let mut shops = vec![Self::on(sqlite, None).await];
        if let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") {
            let name = format!("apart_{}", &random_hex().unwrap()[..12]);
            let scratch = ScratchDatabase::create(&url, &name).await.unwrap();
            shops.push(Self::on(scratch.url().to_owned(), Some(scratch)).await);
        }
        shops
    }

    fn blokctl(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BIN);
        command.current_dir(&self.dir).args(args);
        for name in ["BLOK_JWT_SECRET", "BLOK_JWT_JWKS_URL", "PORT"] {
            command.env_remove(name);
        }
        command.env("DATABASE_URL", &self.dsn);
        command
    }

    async fn start(&self, args: &[&str]) -> Process {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port().to_string();
        drop(free);
        let log = std::fs::File::options()
            .create(true)
            .append(true)
            .open(self.dir.join("log"));
        let child = self
            .blokctl(args)
            .args(["--host", "127.0.0.1", "--port", &port])
            .stdout(Stdio::null())
            .stderr(log.unwrap())
            .spawn()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let process = Process { child, base };
        for _ in 0..300 {
            let ready = Client::new().get(format!("{}/ready", process.base));
            if ready.send().await.is_ok_and(|r| r.status().is_success()) {
                return process;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{args:?} did not answer:\n{}", self.log());
    }

    async fn app(&self) -> Process {
        self.start(&["serve", "--workers"]).await
    }

    async fn studio(&self) -> Process {
        self.start(&["studio", "serve"]).await
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("log")).unwrap_or_default()
    }

    fn key(&self, can: &str) -> String {
        let args = [
            "studio", "keys", "add", "--name", "Ana", "--can", can, "--json",
        ];
        let made = self.blokctl(&args).output().unwrap();
        let made: Value = serde_json::from_slice(&made.stdout).unwrap();
        made["secret"].as_str().unwrap().to_owned()
    }

    async fn one(&self, sql: &str) -> i64 {
        let statement = SqlStatement {
            sql: sql.to_owned(),
            params: Vec::new(),
            expect: None,
        };
        let done = self.db.run(&[statement]).await.unwrap();
        done[0].rows[0]["n"].as_i64().unwrap_or_default()
    }

    async fn until(&self, sql: &str, want: i64) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let got = self.one(sql).await;
            if got == want {
                return;
            }
            let log = self.log();
            assert!(Instant::now() < deadline, "{sql}: {got}, not {want}\n{log}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A run of `/pay` that waits for its event.
    async fn waiting(&self, app: &Process, order: &str) -> String {
        let pay = Client::new().post(format!("{}/pay", app.base));
        let answer = pay.json(&json!({ "order": order })).send().await.unwrap();
        let run: Value = answer.json().await.unwrap();
        run["runId"].as_str().unwrap().to_owned()
    }

    async fn done(self) {
        self.db.close().await;
        if let Some(scratch) = self.scratch {
            scratch.drop_database().await.unwrap();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const ASKS: &str = "SELECT COUNT(*) AS n FROM blok_studio_asks";
const WAITING_ASKS: &str =
    "SELECT COUNT(*) AS n FROM blok_studio_asks WHERE taken_by IS NULL AND answer IS NULL";

fn paid(order: &str) -> String {
    format!(
        "SELECT COUNT(*) AS n FROM blok_counters WHERE counter_key = 'paid:{order}' AND total = 1"
    )
}

fn acts(status: u16) -> String {
    format!(
        "SELECT COUNT(*) AS n FROM blok_studio_acts WHERE status = {status} AND key_id IS NOT NULL"
    )
}

async fn read(answer: reqwest::Response) -> (StatusCode, Value) {
    let status = answer.status();
    (status, answer.json().await.unwrap_or_default())
}

async fn get(studio: &Process, key: &str, path: &str) -> (StatusCode, Value) {
    let ask = Client::new().get(format!("{}{path}", studio.base));
    read(ask.bearer_auth(key).send().await.unwrap()).await
}

async fn act(studio: &Process, key: &str, path: &str, body: Value) -> (StatusCode, Value) {
    let ask = Client::new().post(format!("{}{path}", studio.base));
    read(ask.bearer_auth(key).json(&body).send().await.unwrap()).await
}

async fn each_serves_only_its_own(app: &Process, studio: &Process, key: &str) {
    // The app has nothing of Studio, and Studio nothing of the app.
    for path in ["/__blok/api/v1", "/__blok/api/v1/runs", "/__blok/studio/"] {
        let answer = Client::new().get(format!("{}{path}", app.base));
        let answer = answer.bearer_auth(key).send().await.unwrap();
        assert_eq!(answer.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let pay = Client::new().post(format!("{}/pay", studio.base));
    assert_eq!(pay.send().await.unwrap().status(), StatusCode::NOT_FOUND);
    let page = Client::new().get(&studio.base).send().await.unwrap();
    assert!(page.url().path().starts_with("/__blok/studio"));
    let closed = Client::new().get(format!("{}/__blok/api/v1/runs", studio.base));
    assert_eq!(
        closed.send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn studio_apart_reads_the_app_and_acts_through_it() {
    for shop in Shop::each().await {
        let key = shop.key("operate");
        let app = shop.app().await;
        let before = files(&shop.dir);
        let studio = shop.studio().await;
        each_serves_only_its_own(&app, &studio, &key).await;
        let (_, about) = get(&studio, &key, "/__blok/api/v1").await;
        assert_eq!(about["can"]["operate"], true, "{about}");
        assert_eq!(about["reasons"]["operate"], Value::Null);
        let run = shop.waiting(&app, "a").await;
        let (status, shown) = get(&studio, &key, &format!("/__blok/api/v1/runs/{run}")).await;
        assert_eq!((status, &shown["run"]["id"]), (StatusCode::OK, &json!(run)));

        let live = format!("{}/__blok/api/v1/live?run={run}", studio.base);
        let live = Client::new()
            .get(live)
            .bearer_auth(&key)
            .send()
            .await
            .unwrap();
        let live = tokio::time::timeout(Duration::from_secs(10), live.text());
        let live = tokio::spawn(live);
        let began = Instant::now();
        let path = format!("/__blok/api/runs/{run}/signals/go");
        let (status, said) = act(&studio, &key, &path, json!({ "by": "Ana" })).await;
        let took = began.elapsed();
        assert_eq!(status, StatusCode::ACCEPTED, "{said}");
        shop.until(&paid("a"), 1).await;
        // Who follows the run hears of its end, whichever process it ran in.
        let heard = live
            .await
            .unwrap()
            .expect("the live view ends with the run")
            .unwrap();
        assert!(heard.contains("event: end"), "{heard}");
        // What a run answers is hidden from who may not see its data, as in the app's own Studio.
        assert!(!said.to_string().contains("asked"), "{said}");
        let (status, why) = act(
            &studio,
            &key,
            "/__blok/api/runs/none/cancel",
            json!({ "reason": "x" }),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{why}");
        assert_eq!(shop.one(ASKS).await, 0, "answers that were read are gone");
        assert_eq!(shop.one(&acts(202)).await, 1);
        assert_eq!(shop.one(&acts(404)).await, 1);
        println!(
            "RESULT studio-serve: postgres={} signal_ms={} studio_rss_mb={} app_rss_mb={}",
            shop.db.is_postgres(),
            took.as_millis(),
            studio.resident(),
            app.resident()
        );
        assert_eq!(files(&shop.dir), before, "Studio wrote in the project");
        studio.stop();
        app.stop();
        assert_eq!(
            shop.one("SELECT COUNT(*) AS n FROM blok_studio_apps").await,
            0
        );
        shop.done().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_action_outlives_the_studio_that_asked_and_is_done_once() {
    for shop in Shop::each().await {
        let key = shop.key("operate");
        let (app, mut studio) = (shop.app().await, shop.studio().await);
        let run = shop.waiting(&app, "b").await;
        app.signal("-STOP");
        let url = format!("{}/__blok/api/runs/{run}/signals/go", studio.base);
        let asking = Client::new()
            .post(url)
            .bearer_auth(&key)
            .json(&json!({}))
            .send();
        let asking = tokio::spawn(asking);
        shop.until(WAITING_ASKS, 1).await;
        studio.kill();
        assert!(
            asking.await.unwrap().is_err(),
            "Studio answered before it died"
        );
        app.signal("-CONT");
        shop.until(&paid("b"), 1).await;
        shop.until(&acts(202), 1).await;

        // The other way round: the app dies with the ask waiting, and the next one does it.
        let studio = shop.studio().await;
        let run = shop.waiting(&app, "c").await;
        app.signal("-STOP");
        let path = format!("/__blok/api/runs/{run}/signals/go");
        let asking = act(&studio, &key, &path, json!({}));
        let restart = async {
            shop.until(WAITING_ASKS, 1).await;
            let mut app = app;
            app.kill();
            shop.app().await
        };
        let ((status, said), app) = tokio::join!(asking, restart);
        assert_eq!(status, StatusCode::ACCEPTED, "{said}\n{}", shop.log());
        shop.until(&paid("c"), 1).await;
        shop.until(&acts(202), 2).await;
        assert_eq!(shop.one(&acts(202)).await, 2);
        drop((studio, app));
        shop.done().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn without_workers_or_app_the_button_is_off_and_nothing_is_left_behind() {
    for shop in Shop::each().await {
        let key = shop.key("operate");
        let studio = shop.studio().await;
        let cancel = "/__blok/api/runs/none/cancel";
        let app = shop.start(&["serve"]).await;
        for (want, code) in [("no_workers", 503), ("app_away", 503)] {
            if want == "app_away" {
                app.signal("-TERM");
                shop.until("SELECT COUNT(*) AS n FROM blok_studio_apps", 0)
                    .await;
            } else {
                shop.until("SELECT COUNT(*) AS n FROM blok_studio_apps", 1)
                    .await;
            }
            let (_, about) = get(&studio, &key, "/__blok/api/v1").await;
            assert_eq!(about["can"]["operate"], false, "{about}");
            assert_eq!(about["reasons"]["operate"], want);
            let (status, said) = act(&studio, &key, cancel, json!({})).await;
            assert_eq!((status.as_u16(), &said["error"]), (code, &json!(want)));
        }
        assert_eq!(shop.one(ASKS).await, 0);
        assert_eq!(shop.one(&acts(503)).await, 2);
        drop(studio);
        shop.done().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn other_machines_need_a_key_to_exist() {
    let shop = Shop::each().await.remove(0);
    let args = ["studio", "serve", "--host", "0.0.0.0", "--port", "0"];
    let refused = shop.blokctl(&args).output().unwrap();
    let why = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert!(
        !refused.status.success() && why.contains("studio keys add"),
        "{why}"
    );
    // A Studio on this machine starts, and says how to make one.
    drop(shop.studio().await);
    assert!(shop.log().contains("studio keys add"), "{}", shop.log());
    shop.done().await;
}
