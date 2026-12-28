//! `blokctl studio serve --tickets` (BLOK-547): one Studio for every project of a panel. Real
//! processes: two apps, each with its database and its journal key, one Studio and a panel that
//! gives tickets as BLOK Cloud's does. On SQLite and, with `BLOK_TEST_POSTGRES_URL`, on Postgres.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "support/github.rs"]
mod github;
#[path = "support/git_servers.rs"]
mod servers;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::{Json, Router};
use blok_engine::studio_access::random_hex;
use blok_engine::{SqlGateway, SqlStatement};
use blok_store_sql::{ScratchDatabase, SqlStore};
use github::{GitHub, TOKEN};
use reqwest::{Client, Method, StatusCode, header};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, SemaphorePermit};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const SECRET: &str = "the-secret-of-this-studio-0123456789";
/// In the address of a database nobody reaches.
const WORD: &str = "a-word-of-the-address";
/// What went through a run, which only who has `seeValues` reads.
const CARD: &str = "order-for-dona-lurdes";

struct Process {
    child: Child,
    base: String,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn start(command: &mut Command, log: &Path) -> Process {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port().to_string();
    drop(free);
    for name in ["BLOK_JWT_SECRET", "PORT", "HTTPS_PROXY", "HTTP_PROXY"] {
        command.env_remove(name);
    }
    let file = std::fs::File::options().create(true).append(true).open(log);
    let child = command
        .args(["--host", "127.0.0.1", "--port", &port])
        .stdout(Stdio::null())
        .stderr(file.unwrap())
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
    let said = std::fs::read_to_string(log).unwrap_or_default();
    panic!("it did not answer:\n{said}");
}

fn write(path: &Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, value.to_string()).unwrap();
}

/// An app somebody published.
struct App {
    id: &'static str,
    dir: PathBuf,
    dsn: String,
    key: String,
    db: SqlStore,
    scratch: Option<ScratchDatabase>,
    process: Option<Process>,
}

impl App {
    async fn new(id: &'static str, key: &str, postgres: Option<&str>) -> Self {
        let name = format!("tickets_{}", &random_hex().unwrap()[..12]);
        let dir = std::env::temp_dir().join(&name);
        write(
            &dir.join("blok.json"),
            &json!({ "name": id, "version": "1.0.0", "runtimes": {} }),
        );
        let scratch = match postgres {
            Some(url) => Some(ScratchDatabase::create(url, &name).await.unwrap()),
            None => None,
        };
        let file = format!("sqlite://{}/app.sqlite?mode=rwc", dir.display());
        let dsn = scratch.as_ref().map_or(file, |s| s.url().to_owned());
        // Few, as those of the app itself: see `publish`.
        let db = SqlStore::connect_with_max_connections(&dsn, 2)
            .await
            .unwrap();
        let mut app = Self {
            id,
            dir,
            dsn,
            key: key.to_owned(),
            db,
            scratch,
            process: None,
        };
        app.publish(&format!("pay-{id}")).await;
        app
    }

    /// Adds the workflow `name` and starts the app with it.
    async fn publish(&mut self, name: &str) {
        self.process = None;
        let count = |step: &str| {
            json!({ "name": step, "node": "counter/incr@1",
                "inputs": { "key": format!("{step}:${{request.body.order}}") } })
        };
        let pay = json!({
            "name": name, "version": "1.0.0", "description": "Takes a payment.",
            "trigger": { "http": { "method": "POST", "path": format!("/{name}"),
                "errors": { "invalid_input": 400 }, "body": { "type": "object", "required": ["order"],
                    "properties": { "order": { "type": "string" } } } } },
            "steps": [count("asked"), { "name": "go", "wait": { "event": "go", "timeout": "1h" } },
                count("paid")],
        });
        let file = format!("workflows/v1/{name}/{name}.json");
        write(&self.dir.join(file), &pay);
        let before = self.one("SELECT COUNT(*) AS n FROM blok_releases").await;
        let mut command = Command::new(BIN);
        command
            .current_dir(&self.dir)
            .args(["serve", "--workers"])
            .env("DATABASE_URL", &self.dsn)
            // Every app of every test here is on one Postgres server, which takes 100.
            .env("BLOK_DB_POOL_MAX", "2")
            .env("BLOK_JOURNAL_KEY", &self.key)
            .env("BLOK_SECRETS_KEY", &self.key);
        self.process = Some(start(&mut command, &self.dir.join("log")).await);
        let releases = format!(
            "SELECT COUNT(*) AS n FROM blok_releases WHERE number > {before} OR number < 0"
        );
        self.until(&releases, 1).await;
    }

    async fn one(&self, sql: &str) -> i64 {
        let statement = SqlStatement {
            sql: sql.to_owned(),
            params: Vec::new(),
            expect: None,
        };
        let done = self.db.run(&[statement]).await.unwrap();
        let row = done[0].rows.first();
        row.and_then(|row| row["n"].as_i64()).unwrap_or_default()
    }

    async fn until(&self, sql: &str, want: i64) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.one(sql).await != want {
            assert!(Instant::now() < deadline, "{sql} is not {want}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A run that waits for its event.
    async fn run(&self, order: &str) -> String {
        let base = &self.process.as_ref().unwrap().base;
        let pay = Client::new().post(format!("{base}/pay-{}", self.id));
        let answer = pay.json(&json!({ "order": order })).send().await.unwrap();
        let run: Value = answer.json().await.unwrap();
        run["runId"].as_str().unwrap().to_owned()
    }

    async fn done(mut self) {
        self.process = None;
        self.db.close().await;
        if let Some(scratch) = self.scratch {
            scratch.drop_database().await.unwrap();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The panel's side: what each ticket not traded yet gives.
#[derive(Clone, Default)]
struct Tickets(Arc<Mutex<BTreeMap<String, Value>>>);

/// What reads the shop's log lines, for as long as the panel says.
const PASS: &str = "what-ana-reads-lines-by";

/// The panel's log store: one error line of the shop, whatever is asked.
async fn logs(headers: HeaderMap, Json(ask): Json<Value>) -> (StatusCode, Json<Value>) {
    assert_eq!(headers["authorization"], format!("Bearer {SECRET}"));
    if ask["pass"] != PASS || ask["project_id"] != "p_shop" {
        let no = json!({ "error": "invalid_pass" });
        return (StatusCode::FORBIDDEN, Json(no));
    }
    assert_eq!((&ask["q"], &ask["limit"]), (&json!("card"), &json!(1000)));
    assert_eq!(ask["levels"], json!(["error"]));
    let (from, to) = (ask["from"].as_str(), ask["to"].as_str());
    assert!(from < to && to.is_some_and(|to| to.ends_with('Z')), "{ask}");
    let text = json!({ "level": "error", "message": "card refused", "run_id": "r1", "cents": 990 });
    let line = json!({ "at": "2026-12-27T12:00:00.5Z", "stream": "stderr",
        "text": text.to_string(), "replica": "shop-1" });
    let lines = json!({ "kept": true, "lines": [line], "more": true });
    (StatusCode::OK, Json(lines))
}

async fn count_logs(Json(ask): Json<Value>) -> Json<Value> {
    assert_eq!(
        (&ask["by"], &ask["step_seconds"]),
        (&json!("level"), &json!(60))
    );
    let counts = json!([{ "at": "2026-12-27T12:01:00Z", "level": "error", "lines": 3 }]);
    Json(json!({ "kept": true, "counts": counts }))
}

async fn redeem(
    State(tickets): State<Tickets>,
    headers: HeaderMap,
    Json(ask): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let no = |status, code: &str| (status, Json(json!({ "error": code })));
    if headers["authorization"] != format!("Bearer {SECRET}") {
        return no(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let found = {
        let mut kept = tickets.0.lock().unwrap();
        let ticket = ask["ticket"].as_str().unwrap_or_default();
        let found = kept.get(ticket).cloned();
        let found = found.filter(|found| found["project"]["id"] == ask["project_id"]);
        if found.as_ref().is_some_and(|found| found["error"].is_null()) {
            kept.remove(ticket);
        }
        found
    };
    match found {
        Some(found) if !found["error"].is_null() => no(
            StatusCode::CONFLICT,
            found["error"].as_str().unwrap_or_default(),
        ),
        Some(found) => {
            if found["slow"] == true {
                tokio::time::sleep(Duration::from_millis(1500)).await;
            }
            (StatusCode::OK, Json(found))
        }
        None => no(StatusCode::FORBIDDEN, "invalid_ticket"),
    }
}

/// The panel, the Studio and two people's apps.
struct Cloud {
    tickets: Tickets,
    panel: String,
    studio: Process,
    dir: PathBuf,
    apps: [App; 2],
    _turn: Option<SemaphorePermit<'static>>,
}

/// The tests that are on Postgres at once. One of them opens 25 to 60 connections, and a server takes
/// 100: past that a project does not open, and its test fails for the others' sake (BLOK-736).
static ON_POSTGRES: Semaphore = Semaphore::const_new(2);

const EVERYTHING: &[&str] = &["see", "seeValues", "operate"];

impl Cloud {
    async fn on(postgres: Option<&str>) -> Self {
        let turn = match postgres {
            Some(_) => Some(ON_POSTGRES.acquire().await.unwrap()),
            None => None,
        };
        let tickets = Tickets::default();
        let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let panel = format!("http://{}", door.local_addr().unwrap());
        let router = Router::new()
            .route("/v1/studio/redeem", post(redeem))
            .route("/v1/studio/logs", post(logs))
            .route("/v1/studio/logs/count", post(count_logs));
        let router = router.with_state(tickets.clone());
        tokio::spawn(async move { axum::serve(door, router).await });
        let dir = std::env::temp_dir().join(format!("studio_{}", &random_hex().unwrap()[..12]));
        std::fs::create_dir_all(&dir).unwrap();
        let studio = studio(&panel, SECRET, &dir).await;
        let key = |c: char| format!("{}=", c.to_string().repeat(43));
        let apps = [
            App::new("p_shop", &key('A'), postgres).await,
            App::new("p_bank", &key('E'), postgres).await,
        ];
        Self {
            tickets,
            panel,
            studio,
            dir,
            apps,
            _turn: turn,
        }
    }

    async fn each() -> Vec<Self> {
        let mut found = vec![Self::on(None).await];
        if let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") {
            found.push(Self::on(Some(&url)).await);
        }
        found
    }

    /// A ticket of `app`, changed by `with`.
    fn ticket(&self, app: &App, can: &[&str], with: impl Fn(&mut Value)) -> String {
        let ticket = random_hex().unwrap();
        let end = chrono::Utc::now() + chrono::Duration::minutes(10);
        let mut gives = json!({
            "project": { "id": app.id, "name": app.id, "url": app.process.as_ref().map(|p| &p.base) },
            "who": { "id": "usr_1", "name": "Ana" },
            "can": can,
            "database_url": app.dsn,
            "journal_keys": [app.key],
            "ends_at": end.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        });
        with(&mut gives);
        self.tickets.0.lock().unwrap().insert(ticket.clone(), gives);
        ticket
    }

    /// Trades `ticket` at the address of `project`: the answer, and the browser's cookie.
    async fn enter(&self, project: &str, ticket: &str) -> (StatusCode, Value, String) {
        self.enter_over(project, ticket, "").await
    }

    /// The same in a browser that has the cookie `was`.
    async fn enter_over(
        &self,
        project: &str,
        ticket: &str,
        was: &str,
    ) -> (StatusCode, Value, String) {
        let url = format!("{}/{project}/__blok/api/v1/session", self.studio.base);
        let ask = Client::new().post(url).json(&json!({ "ticket": ticket }));
        let ask = ask.header("cookie", was);
        let answer = ask.send().await.unwrap();
        let cookie = answer.headers().get(header::SET_COOKIE);
        let cookie = cookie.map_or("", |c| c.to_str().unwrap()).to_owned();
        let status = answer.status();
        let body = answer.json().await.unwrap_or_default();
        let cookie = cookie.split(';').next().unwrap_or_default().to_owned();
        (status, body, cookie)
    }

    /// A browser of somebody who may do `can` in `app`.
    async fn somebody(&self, app: &App, can: &[&str]) -> String {
        let ticket = self.ticket(app, can, |_| {});
        let (status, said, cookie) = self.enter(app.id, &ticket).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{said}\n{}", self.log());
        cookie
    }

    async fn ask(&self, method: Method, path: &str, cookie: &str, body: &Value) -> (u16, Value) {
        let url = format!("{}{path}", self.studio.base);
        let ask = Client::new().request(method, url).header("cookie", cookie);
        let ask = if body.is_null() { ask } else { ask.json(body) };
        let answer = ask.send().await.unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or_default())
    }

    async fn get(&self, path: &str, cookie: &str) -> (u16, Value) {
        self.ask(Method::GET, path, cookie, &Value::Null).await
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("log")).unwrap_or_default()
    }

    async fn done(self) {
        drop(self.studio);
        let _ = std::fs::remove_dir_all(&self.dir);
        for app in self.apps {
            app.done().await;
        }
    }
}

async fn studio(panel: &str, secret: &str, dir: &Path) -> Process {
    studio_with(panel, secret, dir, "1024").await
}

async fn studio_with(panel: &str, secret: &str, dir: &Path, memory: &str) -> Process {
    let mut command = Command::new(BIN);
    command
        .current_dir(dir)
        .args(["studio", "serve", "--tickets", panel])
        .env_remove("DATABASE_URL")
        .env("BLOK_STUDIO_TICKETS_SECRET", secret)
        // The copies of the repositories.
        .env("TMPDIR", dir)
        // To open one takes 464 MB, and three quarters of it are used: one after the other.
        .env("BLOK_STUDIO_DISK_MB", "640")
        .env("BLOK_STUDIO_MEMORY_MB", memory);
    start(&mut command, &dir.join("log")).await
}

/// A run of the bank opens for who is in the bank, and for nobody in the shop (`cookie`).
async fn a_run_is_of_one_project(cloud: &Cloud, bank: &App, cookie: &str) {
    let theirs = cloud.somebody(bank, EVERYTHING).await;
    let run = bank.run("theirs").await;
    let path = format!("/p_shop/__blok/api/v1/runs/{run}");
    assert_eq!(cloud.get(&path, cookie).await.0, 404);
    let path = format!("/p_bank/__blok/api/v1/runs/{run}");
    assert_eq!(cloud.get(&path, &theirs).await.0, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ticket_opens_its_own_project_once() {
    for cloud in Cloud::each().await {
        let [shop, bank] = &cloud.apps;
        let (status, first) = cloud.get("/p_shop/__blok/api/v1", "").await;
        assert_eq!((status, &first["signedIn"]), (200, &json!(false)));
        assert_eq!(first["ticketsFrom"], cloud.panel);
        assert_eq!(
            first.get("app"),
            None,
            "it names no project before a ticket"
        );
        assert_eq!(cloud.get("/p_shop/__blok/api/v1/runs", "").await.0, 401);

        let ticket = cloud.ticket(shop, EVERYTHING, |_| {});
        let (status, said, none) = cloud.enter("p_bank", &ticket).await;
        assert_eq!(
            (status.as_u16(), &said["error"]),
            (401, &json!("invalid_ticket"))
        );
        assert_eq!(none, "", "a ticket of another project makes no session");
        let (status, _, cookie) = cloud.enter("p_shop", &ticket).await;
        assert_eq!(status, 204);
        let again = cloud.enter("p_shop", &ticket).await;
        assert_eq!(
            (again.0.as_u16(), &again.1["error"]),
            (401, &json!("invalid_ticket"))
        );

        let (_, about) = cloud.get("/p_shop/__blok/api/v1", &cookie).await;
        assert_eq!(
            (&about["app"], &about["who"]["name"]),
            (&json!("p_shop"), &json!("Ana"))
        );
        assert_eq!(about["can"]["operate"], true, "{about}");
        assert_eq!(
            (&about["can"]["edit"], &about["can"]["keys"]),
            (&json!(false), &json!(false))
        );
        assert!(about["who"]["expiresAtMs"].as_u64().is_some());

        // The session is of the shop: neither as it is, nor under the bank's name.
        let (_, id) = cookie.split_once('=').unwrap();
        for cookie in [cookie.clone(), format!("blok_studio_p_bank={id}")] {
            let (status, _) = cloud.get("/p_bank/__blok/api/v1/workflows", &cookie).await;
            assert_eq!(status, 401, "{cookie}");
        }
        let (_, flows) = cloud.get("/p_shop/__blok/api/v1/workflows", &cookie).await;
        let flows = flows.to_string();
        assert!(
            flows.contains("pay-p_shop") && !flows.contains("pay-p_bank"),
            "{flows}"
        );
        a_run_is_of_one_project(&cloud, bank, &cookie).await;
        let out = cloud.ask(
            Method::DELETE,
            "/p_shop/__blok/api/v1/session",
            &cookie,
            &Value::Null,
        );
        assert_eq!(out.await.0, 204);
        assert_eq!(
            cloud.get("/p_shop/__blok/api/v1/runs", &cookie).await.0,
            401
        );
        cloud.done().await;
    }
}

async fn acts_in_the_app(cloud: &Cloud, shop: &App, run: &str) {
    let signal = format!("/p_shop/__blok/api/runs/{run}/signals/go");
    let viewer = cloud.somebody(shop, &["see"]).await;
    let (status, said) = cloud.ask(Method::POST, &signal, &viewer, &json!({})).await;
    assert_eq!((status, &said["error"]), (403, &json!("forbidden")));
    let member = cloud.somebody(shop, &["see", "operate"]).await;
    let (status, said) = cloud.ask(Method::POST, &signal, &member, &json!({})).await;
    assert_eq!(status, 202, "{said}\n{}", cloud.log());
    assert!(!said.to_string().contains(CARD), "{said}");
    let paid = format!(
        "SELECT COUNT(*) AS n FROM blok_counters WHERE counter_key = 'paid:{CARD}' AND total = 1"
    );
    shop.until(&paid, 1).await;
    let record = "SELECT COUNT(*) AS n FROM blok_studio_acts WHERE who = 'Ana' AND status = 202";
    shop.until(record, 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn each_sees_and_does_what_the_panel_says() {
    for cloud in Cloud::each().await {
        let [shop, _] = &cloud.apps;
        let run = shop.run(CARD).await;
        let path = format!("/p_shop/__blok/api/v1/runs/{run}");
        let admin = cloud.somebody(shop, EVERYTHING).await;
        let (status, shown) = cloud.get(&path, &admin).await;
        assert!(
            status == 200 && shown.to_string().contains(CARD),
            "{status} {shown}"
        );
        let viewer = cloud.somebody(shop, &["see"]).await;
        let (status, shown) = cloud.get(&path, &viewer).await;
        assert!(
            status == 200 && !shown.to_string().contains(CARD),
            "{status} {shown}"
        );
        let old = format!("/p_shop/__blok/api/runs/{run}");
        assert_eq!(cloud.get(&old, &viewer).await.0, 403);
        // Whatever the panel says, a workflow changes through Git, and nobody makes keys here.
        let all = &["see", "seeValues", "operate", "edit"];
        let all = cloud.somebody(shop, all).await;
        for path in ["files/workflows/v1/x/x.json", "connections/slack"] {
            let path = format!("/p_shop/__blok/api/v1/{path}");
            assert_eq!(
                cloud.ask(Method::PUT, &path, &all, &json!({})).await.0,
                403,
                "{path}"
            );
        }
        for path in ["keys", "audit"] {
            let path = format!("/p_shop/__blok/api/v1/{path}");
            assert_eq!(cloud.get(&path, &all).await.0, 403, "{path}");
        }
        // A key the person set by hand is not the panel's to give: such runs show without values.
        let blind = cloud.ticket(shop, EVERYTHING, |gives| gives["journal_keys"] = json!([]));
        let (_, _, blind) = cloud.enter("p_shop", &blind).await;
        let (status, runs) = cloud.get("/p_shop/__blok/api/v1/runs", &blind).await;
        assert!(
            status == 200 && runs.to_string().contains(&run),
            "{status} {runs}"
        );
        let (status, shown) = cloud.get(&path, &blind).await;
        assert!(
            status == 200 && !shown.to_string().contains(CARD),
            "{status} {shown}"
        );
        let sealed = json!({ "kept": false, "why": "sealed" });
        assert_eq!(shown["run"]["input"], sealed);
        acts_in_the_app(&cloud, shop, &run).await;
        cloud.done().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_ends_when_the_panel_says_with_its_live_views() {
    for cloud in Cloud::each().await {
        let [shop, _] = &cloud.apps;
        let run = shop.run("slow").await;
        let ticket = cloud.ticket(shop, EVERYTHING, |gives| {
            let end = chrono::Utc::now() + chrono::Duration::seconds(4);
            gives["ends_at"] = json!(end.to_rfc3339());
        });
        let (status, said, cookie) = cloud.enter("p_shop", &ticket).await;
        assert_eq!(status, 204, "{said}");
        let live = format!("{}/p_shop/__blok/api/v1/live?run={run}", cloud.studio.base);
        let live = Client::new().get(live).header("cookie", &cookie).send();
        let live = live.await.unwrap();
        assert_eq!(live.status(), 200);
        let heard = tokio::time::timeout(Duration::from_secs(8), live.text());
        let heard = heard.await.expect("the live view outlived its session");
        assert!(heard.unwrap().contains(&run));
        assert_eq!(
            cloud.get("/p_shop/__blok/api/v1/runs", &cookie).await.0,
            401
        );
        cloud.done().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_studio_shows_the_last_release_and_changes_no_schema() {
    for mut cloud in Cloud::each().await {
        let flows = "/p_shop/__blok/api/v1/workflows";
        let before = cloud.somebody(&cloud.apps[0], EVERYTHING).await;
        cloud.apps[0].publish("refund").await;
        let after = cloud.somebody(&cloud.apps[0], EVERYTHING).await;
        assert!(
            !cloud
                .get(flows, &before)
                .await
                .1
                .to_string()
                .contains("refund")
        );
        assert!(
            cloud
                .get(flows, &after)
                .await
                .1
                .to_string()
                .contains("refund")
        );

        // An app on an older BLOK: it is told to publish again, and its tables stay as they are.
        let bank = &mut cloud.apps[1];
        bank.process = None;
        let newest = "SELECT MAX(version) AS n FROM blok_schema_migrations WHERE scope = 'host'";
        let older = SqlStatement {
            sql: "DELETE FROM blok_schema_migrations WHERE scope = 'host' AND version > 36".into(),
            params: Vec::new(),
            expect: None,
        };
        bank.db.run(&[older]).await.unwrap();
        let kept = bank.one(newest).await;
        let ticket = cloud.ticket(&cloud.apps[1], EVERYTHING, |_| {});
        let (status, said, _) = cloud.enter("p_bank", &ticket).await;
        assert_eq!(
            (status.as_u16(), &said["error"]),
            (409, &json!("studio_app_too_old"))
        );
        assert_eq!(cloud.apps[1].one(newest).await, kept);
        cloud.done().await;
    }
}

/// BLOK-637: a database a newer BLOK prepared, with an app that never wrote what it is.
#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_wrote_no_release_says_so() {
    for mut cloud in Cloud::each().await {
        cloud.apps[1].process = None;
        let bank = &cloud.apps[1];
        let none = ["blok_release_items", "blok_releases"].map(|table| SqlStatement {
            sql: format!("DELETE FROM {table}"),
            params: Vec::new(),
            expect: None,
        });
        bank.db.run(&none).await.unwrap();
        let ticket = cloud.ticket(bank, EVERYTHING, |_| {});
        let (status, said, cookie) = cloud.enter("p_bank", &ticket).await;
        let why = (status.as_u16(), &said["error"]);
        assert_eq!(why, (409, &json!("studio_not_published")));
        assert_eq!(cookie, "");

        // Published again, it opens.
        cloud.apps[1].publish("refund").await;
        let ana = cloud.somebody(&cloud.apps[1], EVERYTHING).await;
        let (_, flows) = cloud.get("/p_bank/__blok/api/v1/workflows", &ana).await;
        assert!(flows.to_string().contains("refund"), "{flows}");
        cloud.done().await;
    }
}

async fn pages_are_for_the_panel_alone(cloud: &Cloud, cookie: &str) {
    let ask = |path: &str| Client::new().get(format!("{}{path}", cloud.studio.base));
    let page = ask("/p_shop/").send().await.unwrap();
    assert_eq!(page.url().path(), "/p_shop/__blok/studio/");
    let only_the_panel = format!("frame-ancestors {}", cloud.panel);
    if let Some(etag) = page.headers().get("etag") {
        // Where the screens are packed: the page the browser kept stays under the same rules.
        let again = ask("/p_shop/__blok/studio/").header("if-none-match", etag);
        let again = again.send().await.unwrap();
        assert_eq!(again.status(), 304);
        for answer in [&page, &again] {
            let policy = answer.headers()["content-security-policy"]
                .to_str()
                .unwrap();
            assert!(policy.ends_with(&only_the_panel), "{policy}");
        }
    }
    for path in ["/p_shop/__blok/api/v1", "/p_shop/__blok/api/v1/runs"] {
        let answer = ask(path).header("cookie", cookie).send().await.unwrap();
        let headers = answer.headers();
        let policy = headers["content-security-policy"].to_str().unwrap();
        assert!(policy.contains("sandbox"), "{policy}");
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(headers["cache-control"], "no-store");
        // Another app under the same domain gets nothing with the person's cookie.
        for site in ["cross-site", "same-site"] {
            let theirs = ask(path).header("cookie", cookie);
            let theirs = theirs.header("sec-fetch-site", site).send().await.unwrap();
            assert_eq!(theirs.status(), 403, "{path} from {site}");
        }
    }
    for path in [
        "/",
        "/__blok/studio/",
        "/__blok/api/v1",
        "/p_shop/pay",
        "/p%2fx/",
    ] {
        assert_eq!(ask(path).send().await.unwrap().status(), 404, "{path}");
    }
}

/// One visitor who tries tickets is stopped, and not another behind the same network.
async fn one_visitor_is_stopped(cloud: &Cloud) {
    let url = format!("{}/p_shop/__blok/api/v1/session", cloud.studio.base);
    let from = async |visitor: &str| {
        let ask = Client::new()
            .post(&url)
            .header("x-forwarded-for", format!("{visitor}, 198.51.100.7"))
            .json(&json!({ "ticket": "made-up-ticket" }));
        ask.send().await.unwrap().status().as_u16()
    };
    for _ in 0..30 {
        assert_eq!(from("203.0.113.9").await, 401);
    }
    assert_eq!(from("203.0.113.9").await, 429);
    assert_eq!(from("203.0.113.10").await, 401);
}

/// CLOUD-513: the panel gives the project's repository with the ticket.
#[tokio::test(flavor = "multi_thread")]
async fn who_may_edit_writes_the_repository_the_panel_gave() {
    let cloud = Cloud::on(None).await;
    let [shop, _] = &cloud.apps;
    let file = "workflows/v1/pay-p_shop/pay-p_shop.json";
    let read = |file: &str| std::fs::read_to_string(shop.dir.join(file)).unwrap();
    let (project, pay) = (read("blok.json"), read(file));
    let github = GitHub::with(&[("blok.json", &project), (file, &pay)]).await;
    let with = |token: &'static str| {
        let git = json!({ "repository": "ana/shop", "branch": "main", "publish": "merge",
            "api": github.base, "token": token });
        move |gives: &mut Value| gives["git"] = git.clone()
    };
    let api = "/p_shop/__blok/api/v1";
    let may = ["see", "seeValues", "operate", "edit"];

    // No repository: nothing to edit, whatever the panel says.
    let cookie = cloud.somebody(shop, &may).await;
    let (_, about) = cloud.get(api, &cookie).await;
    assert_eq!(about["can"]["edit"], false, "{about}");
    // Who only looks sees what waits, and saves nothing.
    let ticket = cloud.ticket(shop, &["see"], with(TOKEN));
    let (_, _, viewer) = cloud.enter("p_shop", &ticket).await;
    let path = format!("{api}/files/{file}");
    let (status, open) = cloud.get(&path, &viewer).await;
    assert_eq!(status, 200, "{open}");
    let mut new: Value = serde_json::from_str(&pay).unwrap();
    new["description"] = json!("Takes a payment, and says thanks.");
    let body = json!({ "text": new.to_string(), "base": open["hash"] });
    let (status, _) = cloud.ask(Method::PUT, &path, &viewer, &body).await;
    assert_eq!(status, 403);
    assert_eq!(github.tip("blok-studio/main"), None);

    // The page is open for longer than a token lasts: the next ticket brings another.
    drop(viewer);
    let ended = cloud.ticket(shop, &may, with("ghs_that_ended"));
    let (_, _, ana) = cloud.enter("p_shop", &ended).await;
    let (status, why) = cloud.ask(Method::PUT, &path, &ana, &body).await;
    assert_eq!(
        (status, &why["error"]),
        (422, &json!("git_not_connected")),
        "{why}"
    );
    let ticket = cloud.ticket(shop, &may, with(TOKEN));
    let (_, _, ana) = cloud.enter("p_shop", &ticket).await;
    let (_, about) = cloud.get(api, &ana).await;
    let can = &about["can"];
    assert_eq!(
        [&can["edit"], &can["publish"], &can["try"]],
        [true, true, false],
        "{can}"
    );
    let (status, saved) = cloud.ask(Method::PUT, &path, &ana, &body).await;
    assert_eq!(status, 200, "{saved}");
    assert!(github.log("blok-studio/main", "%an %s")[0].starts_with("Ana Edit"));

    // A draft is read by the project's own rules, though this Studio has no folder of it.
    let mut wrong = new.clone();
    wrong["steps"][0]["node"] = json!("nobody/here@1");
    let ask = json!({ "file": file, "text": wrong.to_string() });
    let (status, said) = cloud
        .ask(Method::POST, &format!("{api}/check"), &ana, &ask)
        .await;
    assert_eq!((status, &said["ok"]), (200, &json!(false)), "{said}");
    let (_, waiting) = cloud.get(&format!("{api}/publish"), &ana).await;
    assert_eq!(waiting["problems"], json!([]), "{waiting}");
    let body = json!({ "head": waiting["head"] });
    let (status, done) = cloud
        .ask(Method::POST, &format!("{api}/publish"), &ana, &body)
        .await;
    assert_eq!((status, &done["how"]), (200, &json!("merge")), "{done}");
    assert!(github.text("main", file).unwrap().contains("says thanks"));
    assert!(!cloud.log().contains(TOKEN));
    cloud.done().await;
}

/// CLOUD-627: the same for a project of another Git server, in a key an older Studio does not read.
#[tokio::test(flavor = "multi_thread")]
async fn who_may_edit_writes_a_repository_elsewhere_than_github() {
    let cloud = Cloud::on(None).await;
    let [shop, _] = &cloud.apps;
    let file = "workflows/v1/pay-p_shop/pay-p_shop.json";
    let read = |file: &str| std::fs::read_to_string(shop.dir.join(file)).unwrap();
    let (project, pay) = (read("blok.json"), read(file));
    let kind = servers::Kind::GitLab;
    let files = [("blok.json", project.as_str()), (file, &pay)];
    let gitlab = GitHub::behind(&files, |repository| servers::router(repository, kind)).await;
    let git = json!({ "server": kind.name(), "url": gitlab.base, "branch": "main",
        "repository": kind.repository(), "publish": "pull_request", "token": TOKEN });
    let may = ["see", "seeValues", "edit"];
    let with =
        |git: Value| cloud.ticket(shop, &may, move |gives| gives["git_server"] = git.clone());
    let (_, _, ana) = cloud.enter("p_shop", &with(git.clone())).await;
    let api = "/p_shop/__blok/api/v1";
    let path = format!("{api}/files/{file}");
    let (_, open) = cloud.get(&path, &ana).await;
    let mut new: Value = serde_json::from_str(&pay).unwrap();
    new["description"] = json!("Takes a payment, and says thanks.");
    let body = json!({ "text": new.to_string(), "base": open["hash"] });
    let (status, saved) = cloud.ask(Method::PUT, &path, &ana, &body).await;
    assert_eq!(status, 200, "{saved}");
    let (_, waiting) = cloud.get(&format!("{api}/publish"), &ana).await;
    assert_eq!(waiting["ways"], json!(["pull_request"]), "{waiting}");
    let body = json!({ "head": waiting["head"] });
    let publish = format!("{api}/publish");
    let (status, done) = cloud.ask(Method::POST, &publish, &ana, &body).await;
    assert_eq!(
        (status, &done["pull"]["number"]),
        (200, &json!(1)),
        "{done}"
    );

    // One that this Studio does not know opens nothing, and its token goes nowhere.
    let asked = gitlab.rules.lock().unwrap().asked.len();
    let mut strange = git;
    strange["server"] = json!("sourceforge");
    let (status, _, _) = cloud.enter("p_shop", &with(strange)).await;
    assert!(!status.is_success());
    assert_eq!(gitlab.rules.lock().unwrap().asked.len(), asked);
    assert!(!cloud.log().contains(TOKEN));
    cloud.done().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_that_opens_a_project_is_told() {
    let cloud = Cloud::on(None).await;
    let [shop, _] = &cloud.apps;
    let ticket = cloud.ticket(shop, EVERYTHING, |_| {});
    let (_, _, cookie) = cloud.enter("p_shop", &ticket).await;
    pages_are_for_the_panel_alone(&cloud, &cookie).await;
    // A key of the app's own Studio opens the app's, not this one.
    let keys = ["studio", "keys", "add", "--name", "Ana", "--json"];
    let mut command = Command::new(BIN);
    let output = command
        .current_dir(&shop.dir)
        .env("DATABASE_URL", &shop.dsn)
        .args(keys);
    let made: Value = serde_json::from_slice(&output.output().unwrap().stdout).unwrap();
    let runs = format!("{}/p_shop/__blok/api/v1/runs", cloud.studio.base);
    let by_key = Client::new().get(runs);
    let by_key = by_key.bearer_auth(made["secret"].as_str().unwrap());
    assert_eq!(by_key.send().await.unwrap().status(), 401);

    let far = cloud.ticket(shop, EVERYTHING, |gives| {
        gives["database_url"] = json!(format!("postgres://ana:{WORD}@127.0.0.1:9/db"));
    });
    let (status, said, _) = cloud.enter("p_shop", &far).await;
    assert_eq!(
        (status.as_u16(), &said["error"]),
        (502, &json!("database_unavailable"))
    );
    for code in ["no_database", "own_database"] {
        let none = cloud.ticket(shop, EVERYTHING, |gives| gives["error"] = json!(code));
        let (status, said, _) = cloud.enter("p_shop", &none).await;
        assert_eq!((status.as_u16(), &said["error"]), (409, &json!(code)));
    }
    let stranger = cloud.dir.join("stranger");
    std::fs::create_dir_all(&stranger).unwrap();
    let other = studio(
        &cloud.panel,
        "a-secret-the-panel-does-not-know-at-all",
        &stranger,
    )
    .await;
    let url = format!("{}/p_shop/__blok/api/v1/session", other.base);
    let ask = Client::new().post(url).json(&json!({ "ticket": far }));
    assert_eq!(ask.send().await.unwrap().status(), 502);

    one_visitor_is_stopped(&cloud).await;

    // Who tries tickets is stopped, and the log has none of what opened or failed to.
    let mut last = 0;
    for _ in 0..40 {
        last = cloud.enter("p_shop", "made-up-ticket").await.0.as_u16();
    }
    assert_eq!(last, 429);
    let other_log = std::fs::read_to_string(stranger.join("log")).unwrap();
    let log = format!("{}{other_log}", cloud.log());
    let (_, session) = cookie.split_once('=').unwrap();
    let file = shop.dsn.as_str();
    for secret in [
        &ticket, &far, SECRET, file, &shop.key, WORD, session, "made-up",
    ] {
        assert!(!log.contains(secret), "{secret} is in the log:\n{log}");
    }
    assert!(log.contains("p_shop did not open"), "{log}");
    drop(other);
    cloud.done().await;
}

/// Gives the shop connections, a dashboard and names to hide, and publishes it again.
async fn dressed(shop: &mut App) {
    let account = json!({ "client": "google-app", "authorizeUrl": "https://accounts.example.com/a",
        "tokenUrl": "https://accounts.example.com/t", "scopes": ["mail"] });
    let manifest = json!({ "name": "corner-shop", "version": "1.0.0", "runtimes": {},
        "redact": ["order"], "connections": { "store": "db", "accounts": { "gmail": account } } });
    write(&shop.dir.join("blok.json"), &manifest);
    let board = json!({ "version": 1, "title": "Sales", "panels": [] });
    write(&shop.dir.join("dashboards/sales.json"), &board);
    write(
        &shop.dir.join("stripe.json"),
        &json!({ "apiKey": "nobody-reads-this" }),
    );
    let mut rotate = Command::new(BIN);
    let rotated = rotate
        .current_dir(&shop.dir)
        .args(["connection", "rotate", "stripe", "--from", "stripe.json"])
        .args(["--by", "ana", "--db", &shop.dsn])
        .env("BLOK_SECRETS_KEY", &shop.key)
        .output()
        .unwrap();
    assert!(rotated.status.success(), "{rotated:?}");
    shop.publish("pay-p_shop").await;
}

async fn shows_the_connections(cloud: &Cloud, cookie: &str) {
    let api = "/p_shop/__blok/api/v1";
    let (_, about) = cloud.get(api, cookie).await;
    let shows = json!({ "connections": true, "panels": true });
    assert_eq!(about["shows"], shows, "{}", cloud.log());
    let (status, found) = cloud.get(&format!("{api}/connections"), cookie).await;
    assert_eq!(status, 200, "{found}");
    assert_eq!(found["can"], json!({ "write": false, "connect": false }));
    let rows = found["connections"].as_array().unwrap();
    let of = |name: &str| rows.iter().find(|row| row["name"] == name).unwrap();
    assert_eq!(of("resend")["source"], "env");
    assert_eq!(of("resend")["asks"][0]["name"], "apiKey");
    let stripe = of("stripe");
    assert_eq!(
        (&stripe["state"], &stripe["version"]),
        (&json!("ok"), &json!(1))
    );
    assert_eq!(of("gmail")["state"], "not_connected");
    assert_eq!(rows.len(), 3, "{found}");
    let versions = format!("{api}/connections/stripe/versions");
    let (_, versions) = cloud.get(&versions, cookie).await;
    assert_eq!(versions["versions"][0]["createdBy"], "ana", "{versions}");
    assert!(!format!("{found}{versions}").contains("nobody-reads-this"));
    let value = json!({ "fields": { "apiKey": "another" } });
    let put = format!("{api}/connections/stripe");
    assert_eq!(
        cloud.ask(Method::PUT, &put, cookie, &value).await.0,
        403,
        "nobody edits from a panel"
    );
}

async fn shows_the_panels(cloud: &Cloud, shop: &App, cookie: &str) {
    let api = "/p_shop/__blok/api";
    let (_, boards) = cloud.get(&format!("{api}/dashboards"), cookie).await;
    assert_eq!(boards["dashboards"][0]["name"], "sales", "{boards}");
    let (status, board) = cloud.get(&format!("{api}/dashboards/sales"), cookie).await;
    assert_eq!((status, &board["title"]), (200, &json!("Sales")));
    let run = shop.run("numbered").await;
    let sum = "sum(increase(blok_workflow_runs_total%7Bservice=%22corner-shop%22%7D%5B1h%5D))";
    let ask = format!("{api}/metrics/query?query={sum}");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        // One run, once: what waits for its event has not ended.
        let (status, found) = cloud.get(&ask, cookie).await;
        assert_eq!(status, 200, "{found}\n{}", cloud.log());
        let value = found["data"]["result"][0]["value"][1].as_str();
        if value.and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) > 0.0 {
            break;
        }
        assert!(Instant::now() < deadline, "{found}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let (_, seen) = cloud.get(&format!("{api}/v1/runs/{run}"), cookie).await;
    assert!(!seen.to_string().contains("numbered"), "{seen}");
}

async fn shows_the_lines(cloud: &Cloud, shop: &App, cookie: &str) {
    let ask = "/p_shop/__blok/api/logs/search?q=card&level=error&limit=9000";
    let (status, found) = cloud.get(ask, cookie).await;
    assert_eq!(status, 200, "{found}\n{}", cloud.log());
    let line = &found["lines"][0];
    assert_eq!(
        (&line["message"], &line["level"], &line["run_id"]),
        (&json!("card refused"), &json!("error"), &json!("r1"))
    );
    assert_eq!(found["more"], true);
    let ask_count = "/p_shop/__blok/api/logs/count?by=level&step=60";
    let (_, counted) = cloud.get(ask_count, cookie).await;
    let points = &counted["data"]["result"][0]["values"];
    assert_eq!(*points, json!([[1_798_372_860, "3"]]), "{counted}");

    let viewer = with_lines(cloud, shop, &["see"], PASS).await;
    assert_eq!(cloud.get(ask, &viewer).await.0, 403, "lines hold values");
    assert_eq!(cloud.get(ask_count, &viewer).await.0, 200);
    // BLOK-567: what lines say, one question at a time.
    for asked in ["by=email", "sum=cents", "q=card"] {
        let ask = format!("/p_shop/__blok/api/logs/count?{asked}");
        assert_eq!(cloud.get(&ask, &viewer).await.0, 403, "{asked}");
    }
    let ended = with_lines(cloud, shop, EVERYTHING, "an-ended-pass").await;
    let (status, said) = cloud.get(ask, &ended).await;
    assert_eq!(
        (status, &said["errorType"]),
        (502, &json!("logs_unavailable"))
    );
}

async fn with_lines(cloud: &Cloud, shop: &App, can: &[&str], pass: &str) -> String {
    let ticket = cloud.ticket(shop, can, |gives| {
        gives["connections"] = json!([{ "name": "resend", "fields": ["apiKey"] }]);
        gives["logs"] = json!({ "pass": pass });
    });
    let (status, said, cookie) = cloud.enter(shop.id, &ticket).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{said}\n{}", cloud.log());
    cookie
}

/// BLOK-558.
#[tokio::test(flavor = "multi_thread")]
async fn it_shows_what_the_panel_and_the_release_say_of_the_app() {
    for mut cloud in Cloud::each().await {
        dressed(&mut cloud.apps[0]).await;
        let shop = &cloud.apps[0];
        let cookie = with_lines(&cloud, shop, EVERYTHING, PASS).await;
        shows_the_connections(&cloud, &cookie).await;
        shows_the_panels(&cloud, shop, &cookie).await;
        shows_the_lines(&cloud, shop, &cookie).await;

        // A panel from before all this.
        let older = cloud.somebody(shop, EVERYTHING).await;
        let (_, about) = cloud.get("/p_shop/__blok/api/v1", &older).await;
        let shows = json!({ "connections": false, "panels": true });
        assert_eq!(about["shows"], shows);
        let (status, said) = cloud.get("/p_shop/__blok/api/logs/search", &older).await;
        assert_eq!((status, &said["errorType"]), (404, &json!("no_backend")));
        cloud.done().await;
    }
}

/// A live view of `run` in the shop, as an open page has it.
async fn watches(cloud: &Cloud, run: &str, cookie: &str) -> reqwest::Response {
    let live = format!("{}/p_shop/__blok/api/v1/live?run={run}", cloud.studio.base);
    let live = Client::new().get(live).header("cookie", cookie).send();
    let live = live.await.unwrap();
    assert_eq!(live.status(), 200);
    live
}

async fn ends(live: reqwest::Response, why: &str) {
    let heard = tokio::time::timeout(Duration::from_secs(8), live.text()).await;
    assert!(heard.is_ok(), "the live view outlived {why}");
}

/// BLOK-568: the panel says who is there now, and what was open before gives way.
#[tokio::test(flavor = "multi_thread")]
async fn whoever_is_out_sees_nothing_more() {
    const RUNS: &str = "/p_shop/__blok/api/v1/runs";
    const SESSION: &str = "/p_shop/__blok/api/v1/session";
    for cloud in Cloud::each().await {
        let [shop, _] = &cloud.apps;
        let run = shop.run("slow").await;
        let ana = cloud.somebody(shop, EVERYTHING).await;
        // The same page with its next ticket: what is on its way still works, and it goes on.
        let mut live = watches(&cloud, &run, &ana).await;
        let again = cloud.ticket(shop, EVERYTHING, |_| {});
        let (_, _, next) = cloud.enter_over("p_shop", &again, &ana).await;
        assert_eq!(cloud.get(RUNS, &ana).await.0, 200);
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert_eq!(cloud.get(RUNS, &ana).await.0, 401);
        assert!(live.chunk().await.unwrap().is_some());
        // Then with a smaller role.
        let viewer = cloud.ticket(shop, &["see"], |_| {});
        let (_, _, viewer) = cloud.enter_over("p_shop", &viewer, &next).await;
        assert_eq!(cloud.get(RUNS, &next).await.0, 401);
        ends(live, "the role it was opened with").await;
        // Somebody else on the same browser.
        let live = watches(&cloud, &run, &viewer).await;
        let bia = cloud.ticket(shop, &["see"], |gives| {
            gives["who"] = json!({ "id": "usr_2", "name": "Ana" });
        });
        let (_, _, bia) = cloud.enter_over("p_shop", &bia, &viewer).await;
        assert_eq!(cloud.get(RUNS, &viewer).await.0, 401);
        ends(live, "the person it was of").await;
        let live = watches(&cloud, &run, &bia).await;
        let out = cloud.ask(Method::DELETE, SESSION, &bia, &Value::Null).await;
        assert_eq!(out.0, 204);
        ends(live, "the sign-out").await;
        cloud.done().await;
    }
}

/// Asks the Studio, as whoever knows `secret`, to end sessions.
async fn revoke(cloud: &Cloud, secret: &str, who: &Value) -> (u16, Value) {
    let ask = Client::new().post(format!("{}/revoke", cloud.studio.base));
    let answer = ask.bearer_auth(secret).json(who).send().await.unwrap();
    let status = answer.status().as_u16();
    (status, answer.json().await.unwrap_or_default())
}

/// BLOK-596: the panel took somebody out, and it counts at once.
#[tokio::test(flavor = "multi_thread")]
async fn the_panel_ends_what_somebody_has_open() {
    let cloud = Cloud::on(None).await;
    let [shop, bank] = &cloud.apps;
    let (in_shop, in_bank) = ("/p_shop/__blok/api/v1/runs", "/p_bank/__blok/api/v1/runs");
    let run = shop.run("slow").await;
    let ana = cloud.somebody(shop, EVERYTHING).await;
    let phone = cloud.somebody(shop, &["see"]).await;
    let bank_of_ana = cloud.somebody(bank, EVERYTHING).await;
    let ticket = cloud.ticket(shop, EVERYTHING, |gives| {
        gives["who"] = json!({ "id": "usr_2", "name": "Ana" });
    });
    let (_, _, bia) = cloud.enter("p_shop", &ticket).await;
    let live = watches(&cloud, &run, &ana).await;

    let out = json!({ "user_id": "usr_1", "project_ids": ["p_shop"] });
    let wrong = "another-secret-of-the-same-size-0123";
    assert_eq!(revoke(&cloud, wrong, &out).await.0, 401);
    for bad in [
        json!({}),
        json!({ "user_id": "" }),
        json!({ "user_id": "a", "all": 1 }),
    ] {
        assert_eq!(revoke(&cloud, SECRET, &bad).await.0, 400, "{bad}");
    }
    let nothing = json!({ "user_id": "usr_1", "project_ids": [] });
    let none = (200, json!({ "ended": 0 }));
    assert_eq!(revoke(&cloud, SECRET, &nothing).await, none);
    assert_eq!(cloud.get(in_shop, &ana).await.0, 200);

    let two = (200, json!({ "ended": 2 }));
    assert_eq!(revoke(&cloud, SECRET, &out).await, two);
    ends(live, "the person's place in the team").await;
    for gone in [&ana, &phone] {
        assert_eq!(cloud.get(in_shop, gone).await.0, 401);
    }
    assert_eq!(cloud.get(in_shop, &bia).await.0, 200);
    assert_eq!(cloud.get(in_bank, &bank_of_ana).await.0, 200);
    assert_eq!(revoke(&cloud, SECRET, &out).await, none);

    // With another role, the panel gives another ticket, and it opens.
    let again = cloud.somebody(shop, &["see"]).await;
    let two = revoke(&cloud, SECRET, &json!({ "user_id": "usr_1" })).await;
    assert_eq!(two.1["ended"], 2);
    for (path, gone) in [(in_shop, &again), (in_bank, &bank_of_ana)] {
        assert_eq!(cloud.get(path, gone).await.0, 401);
    }
    cloud.done().await;
}

/// The panel takes somebody out while the ticket it traded opens the project.
#[tokio::test(flavor = "multi_thread")]
async fn a_ticket_on_its_way_opens_nothing_for_who_is_out() {
    let cloud = Cloud::on(None).await;
    let [shop, _] = &cloud.apps;
    let ticket = cloud.ticket(shop, EVERYTHING, |gives| gives["slow"] = json!(true));
    let enter = cloud.enter("p_shop", &ticket);
    let out = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        revoke(&cloud, SECRET, &json!({ "user_id": "usr_1" })).await
    };
    let ((status, said, _), out) = tokio::join!(enter, out);
    assert_eq!(out, (200, json!({ "ended": 0 })));
    assert_eq!(
        (status, &said["error"]),
        (StatusCode::UNAUTHORIZED, &json!("invalid_ticket"))
    );
    cloud.somebody(shop, EVERYTHING).await;
    cloud.done().await;
}

/// BLOK-569: one person opens many, and only their own oldest ends.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_fills_the_studio_for_the_others() {
    const RUNS: &str = "/v1/runs";
    let cloud = Cloud::on(None).await;
    let [shop, bank] = &cloud.apps;
    let ticket = cloud.ticket(bank, EVERYTHING, |gives| {
        gives["who"]["id"] = json!("usr_2");
    });
    let (_, _, other) = cloud.enter("p_bank", &ticket).await;
    let mut mine = Vec::new();
    for _ in 0..21 {
        mine.push(cloud.somebody(shop, &["see"]).await);
        // The oldest is the one that ends first.
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let shop_runs = format!("/p_shop/__blok/api{RUNS}");
    assert_eq!(cloud.get(&shop_runs, &mine[0]).await.0, 401);
    assert_eq!(cloud.get(&shop_runs, &mine[1]).await.0, 200);
    assert_eq!(cloud.get(&shop_runs, &mine[20]).await.0, 200);
    let bank_runs = format!("/p_bank/__blok/api{RUNS}");
    assert_eq!(cloud.get(&bank_runs, &other).await.0, 200);
    cloud.done().await;
}

/// BLOK-571: an app that sends the Studio to a neighbour. What the neighbour hears, in `heard`.
async fn sends_elsewhere(heard: &Arc<Mutex<u32>>) -> String {
    let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", door.local_addr().unwrap());
    let to = format!("{base}/inside");
    let asked = Arc::clone(heard);
    let ready = move || {
        *asked.lock().unwrap() += 1;
        async move { axum::response::Redirect::temporary(&to) }
    };
    let inside = Arc::clone(heard);
    let inside = move || async move { *inside.lock().unwrap() += 1000 };
    let router = Router::new()
        .route("/ready", axum::routing::get(ready))
        .route("/inside", axum::routing::get(inside));
    tokio::spawn(async move { axum::serve(door, router).await });
    base
}

/// BLOK-570, BLOK-571, BLOK-572: what a project's owner can do to what everybody uses.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_does_not_reach_past_itself() {
    for cloud in Cloud::each().await {
        let [shop, bank] = &cloud.apps;
        let run = shop.run("x").await;
        let heard = Arc::new(Mutex::new(0));
        let trap = sends_elsewhere(&heard).await;
        let ticket = cloud.ticket(shop, EVERYTHING, |gives| {
            gives["project"]["url"] = json!(trap);
        });
        let (status, said, cookie) = cloud.enter("p_shop", &ticket).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{said}");
        let cancel = format!("/p_shop/__blok/api/runs/{run}/cancel");
        let why = json!({ "reason": "a test" });
        let answer = cloud.ask(Method::POST, &cancel, &cookie, &why).await;
        // A busy machine takes its time to call the app; a second call would come right after.
        let began = Instant::now();
        while *heard.lock().unwrap() == 0 && began.elapsed() < Duration::from_secs(20) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        // One call, and not where the app sends it on to.
        assert_eq!(*heard.lock().unwrap(), 1, "{answer:?}\n{}", cloud.log());

        shop.one("ALTER TABLE blok_runs RENAME TO a_table_of_mine")
            .await;
        let (status, said) = cloud.get("/p_shop/__blok/api/v1/runs", &cookie).await;
        assert_eq!(
            (status, &said["error"]),
            (502, &json!("database_unavailable"))
        );
        assert!(!said.to_string().contains("blok_runs"), "{said}");

        // 17 MB, written by the database itself.
        let big = if shop.scratch.is_some() {
            "repeat('x', 17000000)"
        } else {
            "hex(zeroblob(8500000))"
        };
        shop.one(&format!("UPDATE blok_release_parts SET body = {big}"))
            .await;
        // Another key, so it is opened again.
        let ticket = cloud.ticket(shop, EVERYTHING, |gives| gives["journal_keys"] = json!([]));
        let (status, said, _) = cloud.enter("p_shop", &ticket).await;
        assert_eq!(
            (status, &said["error"]),
            (StatusCode::CONFLICT, &json!("release_too_large"))
        );
        cloud.somebody(bank, EVERYTHING).await;
        cloud.done().await;
    }
}

/// The most memory the Studio ever took, in MB.
fn peak(cloud: &Cloud) -> u64 {
    let status = format!("/proc/{}/status", cloud.studio.child.id());
    let status = std::fs::read_to_string(status).unwrap();
    let line = status.lines().find(|line| line.starts_with("VmHWM:"));
    let kb = line.and_then(|line| line.split_whitespace().nth(1));
    kb.unwrap().parse::<u64>().unwrap() / 1024
}

/// A release of 6 MB of numbers opens without what is too large.
async fn a_dense_release_opens(cloud: &Cloud, shop: &App, numbers: &str) {
    let sql = format!(
        "UPDATE blok_release_parts SET body = {numbers} WHERE hash = (SELECT MIN(hash) FROM blok_release_parts)"
    );
    shop.one(&sql).await;
    let ticket = cloud.ticket(shop, EVERYTHING, |gives| gives["journal_keys"] = json!([]));
    let status = cloud.enter("p_shop", &ticket).await.0;
    assert_eq!(status, 204, "{}", cloud.log());
}

/// BLOK-598: a value nobody could show is dropped as it arrives, and answers that take much more
/// memory than their text end early. Only Postgres is somebody else's.
#[tokio::test(flavor = "multi_thread")]
async fn a_giant_row_costs_the_studio_little() {
    const RUNS: &str = "/p_shop/__blok/api/v1/runs";
    let Ok(postgres) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let cloud = Cloud::on(Some(&postgres)).await;
    let [shop, bank] = &cloud.apps;
    let run = shop.run("x").await;
    let numbers = |n: u32| format!("'{{\"x\":[0' || repeat(',0', {n}) || ']}}'");
    let set = async |sql: String| {
        shop.one(&sql).await;
    };
    let cookie = cloud.somebody(shop, EVERYTHING).await;
    assert_eq!(cloud.get(RUNS, &cookie).await.0, 200);
    let before = peak(&cloud);

    // A step of 100 MB, and an error of 100 MB in the list of runs.
    let text = "repeat('a', 100000000)";
    set(format!(
        "UPDATE blok_run_steps SET output_json = '\"' || {text} || '\"' WHERE run_id = '{run}'"
    ))
    .await;
    let path = format!("{RUNS}/{run}");
    let (status, shown) = cloud.get(&path, &cookie).await;
    assert_eq!(status, 200, "{shown}");
    let step = &shown["steps"][0]["output"];
    assert_eq!(*step, json!({ "kept": false, "why": "too_large" }));
    set(format!(
        "UPDATE blok_runs SET error_text = {text} WHERE run_id = '{run}'"
    ))
    .await;
    let (status, shown) = cloud.get(RUNS, &cookie).await;
    assert!(
        status == 200 && shown.to_string().contains(&run),
        "{status}"
    );

    // A span as large is left out, and the rest of the run is there.
    set(format!(
        "UPDATE blok_trace_spans SET span_json = '{{\"id\":\"' || {text} || '\"}}' WHERE run_id = '{run}'"
    ))
    .await;
    for path in [path.as_str(), RUNS] {
        let (status, shown) = cloud.get(path, &cookie).await;
        assert_eq!(status, 200, "{path}: {shown}");
    }

    // Two under the limit of one value are shown, at the most a page of it costs.
    let some = |from: u32, to: u32| {
        format!(
            "INSERT INTO blok_run_steps (run_id, step_key, output_json, generation, at_ms)
             SELECT run_id, 'more_' || n, {}, 1, 0
             FROM blok_runs, generate_series({from}, {to}) n WHERE run_id = '{run}'",
            numbers(450_000)
        )
    };
    set(some(1, 2)).await;
    assert_eq!(cloud.get(&path, &cookie).await.0, 200);
    // 40 steps under the limit of one value, small to send and large to read.
    set(some(3, 40)).await;
    let (status, shown) = cloud.get(&path, &cookie).await;
    assert_eq!((status, &shown["error"]), (422, &json!("answer_too_large")));
    assert_eq!(
        cloud.get(RUNS, &cookie).await.0,
        200,
        "the connection is good again"
    );

    a_dense_release_opens(&cloud, shop, &numbers(3_000_000)).await;
    let took = peak(&cloud) - before;
    assert!(took < 200, "it took {took} MB more");
    eprintln!("it took {took} MB more");
    cloud.somebody(bank, EVERYTHING).await;
    cloud.done().await;
}

/// BLOK-599: the projects open together take no more than there is, and one in use stays open.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_that_does_not_fit_waits_for_its_turn() {
    let mut cloud = Cloud::on(None).await;
    // Three eighths of it are for the projects, and one takes 5 MB and what its release is.
    cloud.studio = studio_with(&cloud.panel, SECRET, &cloud.dir, "26").await;
    let [shop, bank] = &cloud.apps;
    let shop_runs = "/p_shop/__blok/api/v1/runs";
    let ana = cloud.somebody(shop, EVERYTHING).await;
    cloud.somebody(shop, EVERYTHING).await;
    let ticket = || {
        cloud.ticket(bank, EVERYTHING, |gives| {
            gives["who"]["id"] = json!("usr_2");
        })
    };
    let (status, said, _) = cloud.enter("p_bank", &ticket()).await;
    assert_eq!(
        (status.as_u16(), &said["error"]),
        (503, &json!("studio_full"))
    );
    assert_eq!(cloud.get(shop_runs, &ana).await.0, 200);
    revoke(&cloud, SECRET, &json!({ "user_id": "usr_1" })).await;
    assert_eq!(cloud.enter("p_bank", &ticket()).await.0, 204);
    cloud.done().await;
}

/// BLOK-599: many projects with the heaviest run Studio shows, read all at once, stay under the 1 GB
/// the container of the service has.
#[tokio::test(flavor = "multi_thread")]
async fn heavy_projects_together_fit_in_the_memory() {
    const PROJECTS: usize = 6;
    let Ok(postgres) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let cloud = Cloud::on(Some(&postgres)).await;
    let [shop, _] = &cloud.apps;
    let run = shop.run("x").await;
    let numbers = |n: u32| format!("'{{\"x\":[0' || repeat(',0', {n}) || ']}}'");
    // As much as one answer may bring, and a bit less than that.
    shop.one(&format!(
        "INSERT INTO blok_run_steps (run_id, step_key, output_json, generation, at_ms)
         SELECT run_id, 'more_' || n, {}, 1, 0
         FROM blok_runs, generate_series(1, 2) n WHERE run_id = '{run}'",
        numbers(450_000)
    ))
    .await;
    // Projects of the same database, each of somebody else.
    let enter = async |n: usize| {
        let ticket = cloud.ticket(shop, EVERYTHING, |gives| {
            gives["project"]["id"] = json!(format!("p_{n}"));
            gives["who"]["id"] = json!(format!("usr_{n}"));
        });
        let (status, said, cookie) = cloud.enter(&format!("p_{n}"), &ticket).await;
        (status.as_u16(), said, cookie)
    };
    let open = futures::future::join_all((0..PROJECTS).map(&enter)).await;
    let ask = async |n: usize| {
        let path = format!("/p_{}/__blok/api/v1/runs/{run}", n % PROJECTS);
        cloud.get(&path, &open[n % PROJECTS].2).await.0
    };
    assert!(open.iter().all(|one| one.0 == 204), "{open:?}");
    let answers = futures::future::join_all((0..PROJECTS * 6).map(&ask)).await;
    assert!(answers.contains(&200), "{answers:?}");
    assert!(
        answers.iter().all(|s| [200, 503].contains(s)),
        "{answers:?}"
    );
    let most = peak(&cloud);
    eprintln!("{PROJECTS} heavy projects read with {most} MB");
    assert!(most < 900, "it took {most} MB: {answers:?}");
    cloud.done().await;
}

/// BLOK-598: the limits are for what nobody has; a project of 1,000 workflows opens.
#[tokio::test(flavor = "multi_thread")]
async fn a_very_large_project_opens() {
    let postgres = std::env::var("BLOK_TEST_POSTGRES_URL").ok();
    let cloud = Cloud::on(postgres.as_deref()).await;
    let [shop, _] = &cloud.apps;
    let step = |n: usize| {
        json!({ "name": format!("step_{n}"), "node": "counter/incr@1",
            "inputs": { "key": format!("{}:${{request.body.order}}", "k".repeat(220)) } })
    };
    let steps: Vec<Value> = (0..20).map(step).collect();
    let definition = json!({ "name": "big-@", "version": "1.0.0", "description": "Large.",
        "trigger": { "http": { "method": "POST", "path": "/big-@" } }, "steps": steps });
    let body = json!({ "definition": definition });
    let many = "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000)";
    shop.one(&format!(
        "{many} INSERT INTO blok_release_parts (hash, body)
         SELECT 'big' || i, replace('{body}', '@', CAST(i AS TEXT)) FROM n"
    ))
    .await;
    shop.one(&format!(
        "{many} INSERT INTO blok_release_items (kind, id, number, change, hash, about)
         SELECT w.kind, replace(w.id, 'pay-p_shop', 'big-' || i), w.number, 'added', 'big' || i, w.about
         FROM n, blok_release_items w WHERE w.kind = 'workflow'"
    ))
    .await;
    let size = "SELECT CAST(SUM(LENGTH(body)) AS BIGINT) AS n FROM blok_release_parts";
    assert!(shop.one(size).await > 5_000_000);
    let cookie = cloud.somebody(shop, EVERYTHING).await;
    let (status, shown) = cloud.get("/p_shop/__blok/api/v1/workflows", &cookie).await;
    let text = shown.to_string();
    assert!(
        status == 200 && text.contains("big-1000") && text.contains("big-1@"),
        "{status} {}\n{}",
        text.chars().take(600).collect::<String>(),
        cloud.log()
    );
    eprintln!("1,000 workflows shown with {} MB", peak(&cloud));
    cloud.done().await;
}

/// Reading code nested deeply enough ends the process, with everybody's projects (BLOK-621).
async fn code_is_not_read(cloud: &Cloud, check: &str, cookie: &str) {
    let (open, close) = ("(".repeat(200_000), ")".repeat(200_000));
    for file in ["workflows/v1/a/a.rs", "workflows/v1/a/a.ts"] {
        let ask = json!({ "file": file, "text": format!("fn a() {{ {open}1{close} }}") });
        let (status, said) = cloud.ask(Method::POST, check, cookie, &ask).await;
        let why = said["problems"][0]["message"].as_str().unwrap_or_default();
        assert_eq!(status, 200, "{said}");
        assert!(why.contains("is not a JSON workflow"), "{why}");
    }
}

/// BLOK-640: the copy used longest ago makes room on the disk, and comes back when it is asked for.
#[tokio::test(flavor = "multi_thread")]
async fn the_copies_of_the_repositories_share_the_disk() {
    let cloud = Cloud::on(None).await;
    let copies = || {
        let all = std::fs::read_dir(&cloud.dir).unwrap().flatten();
        all.filter(|one| {
            one.file_name()
                .to_string_lossy()
                .starts_with("blok-studio-")
        })
        .count()
    };
    let mut open = Vec::new();
    for app in &cloud.apps {
        let file = format!("workflows/v1/pay-{0}/pay-{0}.json", app.id);
        let read = |file: &str| std::fs::read_to_string(app.dir.join(file)).unwrap();
        let (project, pay) = (read("blok.json"), read(&file));
        let github = GitHub::with(&[("blok.json", &project), (&file, &pay)]).await;
        let ticket = cloud.ticket(app, &["see", "seeValues", "edit"], |gives| {
            gives["git"] = json!({ "repository": "ana/shop", "branch": "main",
                "api": github.base, "token": TOKEN });
        });
        let (status, said, cookie) = cloud.enter(app.id, &ticket).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{said}");
        let path = format!("/{}/__blok/api/v1/files/{file}", app.id);
        open.push((path, cookie, github, pay));
    }
    let [
        (shop_file, ana, shop_git, pay),
        (bank_file, bia, bank_git, _),
    ] = &open[..]
    else {
        panic!("two projects")
    };
    let fetched = |github: &GitHub| github.asked("GET zipball/");
    assert_eq!(cloud.get(shop_file, ana).await.0, 200);
    let (_, read) = cloud.get(shop_file, ana).await;
    assert_eq!((copies(), fetched(shop_git)), (1, 1));

    // Each one opens on the room of the other, and nobody's session ends.
    let body = json!({ "text": pay.replace("Takes", "Gets"), "base": read["hash"] });
    let (status, saved) = cloud.ask(Method::PUT, shop_file, ana, &body).await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(cloud.get(bank_file, bia).await.0, 200);
    assert_eq!((copies(), fetched(bank_git)), (1, 1));
    let (status, again) = cloud.get(shop_file, ana).await;
    assert_eq!(status, 200, "{again}");
    assert!(again.to_string().contains("Gets a payment"), "{again}");
    assert_eq!((copies(), fetched(shop_git)), (1, 2));

    // Two at once: one waits for the other.
    let both = tokio::join!(cloud.get(shop_file, ana), cloud.get(bank_file, bia));
    assert_eq!((both.0.0, both.1.0), (200, 200), "{both:?}");
    drop(open);
    cloud.done().await;
}

/// BLOK-612: what the repository of a project holds costs the others little, however much it is and
/// however it is written.
#[tokio::test(flavor = "multi_thread")]
async fn a_repository_costs_the_studio_little() {
    const PROJECTS: usize = 10;
    let mut cloud = Cloud::on(None).await;
    cloud.studio = studio_with(&cloud.panel, SECRET, &cloud.dir, "1024").await;
    let [shop, _] = &cloud.apps;
    let file = "workflows/v1/pay-p_shop/pay-p_shop.json";
    let dense_file = "workflows/v1/dense/dense.json";
    let read = |file: &str| std::fs::read_to_string(shop.dir.join(file)).unwrap();
    let pay = read(file);
    // 46 MB of handlers, 11 MB of tests, and a workflow of 1.8 MB that takes a hundred times that.
    let line = "export const word = 'a line of code that somebody wrote';\n".repeat(32_000);
    let long = "a".repeat(1_800_000);
    let test = |n: usize| json!({ "cases": [], "why": format!("{n}{long}") }).to_string();
    let dense = format!("{{\"steps\":[{}{{}}]}}", "{\"a\":0},".repeat(170_000));
    let mut files = vec![
        ("blok.json".to_owned(), read("blok.json")),
        (file.to_owned(), pay.clone()),
        (dense_file.to_owned(), dense.clone()),
    ];
    files.extend((0..25).map(|n| (format!("nodes/v1/n{n}/n{n}.mjs"), format!("//{n}\n{line}"))));
    files.extend((0..6).map(|n| (format!("workflows/v1/t{n}/t{n}.test.json"), test(n))));
    let files: Vec<(&str, &str)> = files.iter().map(|(f, t)| (&**f, &**t)).collect();
    let github = GitHub::with(&files).await;

    // Projects of somebody else each, with a copy of its own.
    let enter = async |n: usize| {
        let ticket = cloud.ticket(shop, &["see", "seeValues", "edit"], |gives| {
            gives["project"]["id"] = json!(format!("p_{n}"));
            gives["who"]["id"] = json!(format!("usr_{n}"));
            gives["git"] = json!({ "repository": "ana/shop", "branch": "main",
                "publish": "merge", "api": github.base, "token": TOKEN });
        });
        let (status, said, cookie) = cloud.enter(&format!("p_{n}"), &ticket).await;
        assert_eq!(status, 204, "{said}");
        cookie
    };
    let open = futures::future::join_all((0..PROJECTS).map(&enter)).await;
    let api = |n: usize| format!("/p_{n}/__blok/api/v1");
    let before = peak(&cloud);
    for (n, cookie) in open.iter().enumerate() {
        let (status, said) = cloud.get(&format!("{}/files/{file}", api(n)), cookie).await;
        assert_eq!(status, 200, "{said}");
    }
    let took = peak(&cloud) - before;
    eprintln!("{PROJECTS} repositories read with {took} MB more");
    assert!(took < 80, "it took {took} MB");

    // What somebody writes is as dense as they like.
    let ana = &open[0];
    let check = format!("{}/check", api(0));
    let ask = json!({ "file": dense_file, "text": dense });
    let (status, said) = cloud.ask(Method::POST, &check, ana, &ask).await;
    assert_eq!((status, &said["ok"]), (200, &json!(false)), "{said}");
    let path = format!("{}/files/workflows/v1/more/more.json", api(0));
    let (status, said) = cloud
        .ask(Method::PUT, &path, ana, &json!({ "text": dense }))
        .await;
    let too_large = json!("file_too_large");
    assert_eq!((status, &said["error"]), (422, &too_large), "{said}");
    let took = peak(&cloud) - before;
    eprintln!("dense texts refused with {took} MB more");
    assert!(took < 80, "it took {took} MB");
    code_is_not_read(&cloud, &check, ana).await;
    cloud.done().await;
}

/// The AI of whoever asks: it writes down who came and proposes `workflow`.
async fn a_model(heard: &Arc<Mutex<Vec<(String, Value)>>>, workflow: &Value) -> String {
    let (heard, workflow) = (Arc::clone(heard), workflow.clone());
    let answers = move |headers: HeaderMap, Json(asked): Json<Value>| async move {
        let key = headers["x-api-key"].to_str().unwrap().to_owned();
        heard.lock().unwrap().push((key, asked));
        let input = json!({ "workflow": workflow });
        let call = json!({ "type": "tool_use", "id": "t1", "name": "propose", "input": input });
        let usage = json!({ "input_tokens": 9, "output_tokens": 9 });
        Json(json!({ "stop_reason": "tool_use", "usage": usage, "content": [call] }))
    };
    let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", door.local_addr().unwrap());
    let router = Router::new().route("/v1/messages", post(answers));
    tokio::spawn(async move { axum::serve(door, router).await });
    base
}

/// A Studio whose operator lets it reach its own network, where the tests have the model.
async fn studio_that_reaches(cloud: &Cloud) -> Process {
    let mut command = Command::new(BIN);
    command
        .current_dir(&cloud.dir)
        .args(["studio", "serve", "--tickets", &cloud.panel])
        .env_remove("DATABASE_URL")
        .env("BLOK_STUDIO_TICKETS_SECRET", SECRET)
        .env("BLOK_HTTP_ALLOW_PRIVATE", "1")
        .env("NO_PROXY", "127.0.0.1")
        .env("TMPDIR", &cloud.dir);
    start(&mut command, &cloud.dir.join("log")).await
}

const AI_KEY: &str = "sk-of-ana-1";
const PAY: &str = "workflows/v1/pay-p_shop/pay-p_shop.json";
const ASK: &str = "/p_shop/__blok/api/v1/ask";
const ACCOUNT: &str = "/p_shop/__blok/api/v1/ai/key";

fn account_at(address: &str) -> Value {
    json!({ "provider": "anthropic", "apiKey": AI_KEY, "apiBase": address })
}

/// Who asks, about what, and the AI that answers.
struct Asking {
    git: Value,
    github: GitHub,
    model: String,
    heard: Arc<Mutex<Vec<(String, Value)>>>,
    asks: Value,
    wants: Value,
}

impl Asking {
    async fn new(shop: &App) -> Self {
        let read = |file: &str| std::fs::read_to_string(shop.dir.join(file)).unwrap();
        let (project, pay) = (read("blok.json"), read(PAY));
        let github = GitHub::with(&[("blok.json", &project), (PAY, &pay)]).await;
        let git = json!({ "repository": "ana/shop", "branch": "main", "publish": "merge",
            "api": github.base, "token": TOKEN });
        let mut wants: Value = serde_json::from_str(&pay).unwrap();
        wants["description"] = json!("Takes a payment, and says thanks.");
        let heard = Arc::new(Mutex::new(Vec::new()));
        Self {
            git,
            github,
            model: a_model(&heard, &wants).await,
            heard,
            asks: json!({ "file": PAY, "text": pay, "words": "say thanks" }),
            wants,
        }
    }

    async fn enters(&self, cloud: &Cloud, who: &str, can: &[&str]) -> String {
        let ticket = cloud.ticket(&cloud.apps[0], can, |gives| {
            gives["git"] = self.git.clone();
            gives["who"] = json!({ "id": who, "name": who });
        });
        cloud.enter("p_shop", &ticket).await.2
    }

    /// What `cookie` gets for asking.
    async fn ask(&self, cloud: &Cloud, cookie: &str) -> (u16, Value) {
        cloud.ask(Method::POST, ASK, cookie, &self.asks).await
    }

    /// Ana's account in Ana's browser: the cookie that has it.
    async fn keeps(&self, cloud: &Cloud, ana: &str) -> String {
        let url = format!("{}{ACCOUNT}", cloud.studio.base);
        let kept = Client::new().put(&url).header("cookie", ana);
        let kept = kept.json(&account_at(&self.model)).send().await.unwrap();
        assert_eq!(kept.status(), 200);
        let line = kept.headers()[header::SET_COOKIE].to_str().unwrap();
        let line = line.to_owned();
        assert!(line.contains("; HttpOnly; SameSite=Strict"), "{line}");
        let shown = kept.text().await.unwrap();
        assert!(shown.contains(r#""keptIn":"browser""#), "{shown}");
        assert!(!format!("{line}{shown}").contains(AI_KEY));
        line.split(';').next().unwrap().to_owned()
    }

    /// The model was asked once, with Ana's key, and offered nothing that cannot be done here.
    fn was_told_well(&self) {
        let heard = self.heard.lock().unwrap();
        assert_eq!(heard.len(), 1);
        let (by, asked) = &heard[0];
        assert_eq!(by, AI_KEY);
        let tools = asked["tools"].as_array().unwrap();
        let tools: Vec<_> = tools.iter().map(|tool| tool["name"].as_str()).collect();
        assert!(tools.contains(&Some("propose")), "{tools:?}");
        assert!(!tools.contains(&Some("bring")) && !tools.contains(&Some("search_catalog")));
        assert!(!asked.to_string().contains("{{"), "{asked}");
    }
}

/// The Studio is on a server: what is around it is not for who types an address.
async fn no_address_of_the_network_is_taken(cloud: &Cloud, asking: &Asking, ana: &str) {
    for address in [
        asking.model.as_str(),
        "https://127.0.0.1:1",
        "https://169.254.169.254",
        "https://localhost",
    ] {
        let inside = account_at(address);
        let (status, said) = cloud.ask(Method::PUT, ACCOUNT, ana, &inside).await;
        let got = (status, &said["error"]);
        assert_eq!(
            got,
            (422, &json!("invalid_ai_account")),
            "{address}: {said}"
        );
    }
}

/// BLOK-697: in a published app each person asks with their own account, which only their browser
/// keeps, sealed.
#[tokio::test(flavor = "multi_thread")]
async fn each_person_asks_with_the_account_their_browser_keeps() {
    let mut cloud = Cloud::on(None).await;
    let asking = Asking::new(&cloud.apps[0]).await;
    let may = ["see", "seeValues", "edit"];
    let ana = asking.enters(&cloud, "ana", &may).await;
    no_address_of_the_network_is_taken(&cloud, &asking, &ana).await;

    let open = studio_that_reaches(&cloud).await;
    let closed = std::mem::replace(&mut cloud.studio, open);
    let about = "/p_shop/__blok/api/v1";
    let ana = asking.enters(&cloud, "ana", &may).await;
    assert_eq!(cloud.get(about, &ana).await.1["can"]["ask"], false);
    assert_eq!(asking.ask(&cloud, &ana).await.1["error"], "no_ai_key");
    let sealed = asking.keeps(&cloud, &ana).await;
    let anas = format!("{ana}; {sealed}");
    assert_eq!(cloud.get(about, &anas).await.1["can"]["ask"], true);
    assert_eq!(cloud.get(ACCOUNT, &anas).await.1["set"], true);

    // The same text in the browser of another person is nothing, and who only looks asks nothing.
    let bia = asking.enters(&cloud, "bia", &may).await;
    let bia = format!("{bia}; {sealed}");
    assert_eq!(cloud.get(ACCOUNT, &bia).await.1["set"], false);
    assert_eq!(asking.ask(&cloud, &bia).await.1["error"], "no_ai_key");
    let viewer = asking.enters(&cloud, "ana", &["see"]).await;
    let viewer = format!("{viewer}; {sealed}");
    assert_eq!(asking.ask(&cloud, &viewer).await.0, 403);
    let account = account_at(&asking.model);
    let (status, _) = cloud.ask(Method::PUT, ACCOUNT, &viewer, &account).await;
    assert_eq!(status, 403);
    assert_eq!(asking.heard.lock().unwrap().len(), 0);

    let (status, answer) = asking.ask(&cloud, &anas).await;
    assert_eq!(status, 200, "{answer}\n{}", cloud.log());
    let made = &answer["definition"]["description"];
    assert_eq!(made, &asking.wants["description"]);
    assert_eq!(answer["problems"], json!([]));
    let branch = asking.github.tip("blok-studio/main");
    assert_eq!(branch, None, "a proposal is not saved");
    asking.was_told_well();

    // An address kept where it was allowed is still out of reach where it is not.
    cloud.studio = closed;
    let ana = asking.enters(&cloud, "ana", &may).await;
    let anas = format!("{ana}; {sealed}");
    let (status, said) = asking.ask(&cloud, &anas).await;
    let got = (status, &said["error"]);
    assert_eq!(got, (502, &json!("ai_unavailable")), "{said}");
    assert_eq!(asking.heard.lock().unwrap().len(), 1);

    let gone = Client::new().delete(format!("{}{ACCOUNT}", cloud.studio.base));
    let gone = gone.header("cookie", &anas).send().await.unwrap();
    let line = gone.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(line.contains("=; Path=/; Max-Age=0"), "{line}");
    let (_, value) = sealed.split_once('=').unwrap();
    for secret in [AI_KEY, value] {
        assert!(!cloud.log().contains(secret), "{}", cloud.log());
    }
    cloud.done().await;
}

/// An AI that wants the Studio's memory: each answer has `calls` that ask for the longest text there
/// is, each in other words, and says that it wrote nothing. Gives the largest request it got.
async fn a_hostile_model(calls: usize, largest: &Arc<Mutex<usize>>) -> String {
    let largest = Arc::clone(largest);
    let turns = Arc::new(Mutex::new(0_usize));
    let answers = move |asked: String| async move {
        let turn = {
            let mut turns = turns.lock().unwrap();
            *turns += 1;
            *turns
        };
        {
            let mut largest = largest.lock().unwrap();
            *largest = asked.len().max(*largest);
        }
        let calls = (0..calls).map(|at| {
            json!({ "type": "tool_use", "id": format!("t{at}"), "name": "guide",
                "input": { "topic": "workflow schema", "again": turn * 10_000 + at } })
        });
        let calls: Vec<Value> = calls.collect();
        let usage = json!({ "input_tokens": 0, "output_tokens": 0 });
        Json(json!({ "stop_reason": "tool_use", "usage": usage, "content": calls }))
    };
    let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", door.local_addr().unwrap());
    let router = Router::new().route("/v1/messages", post(answers));
    let router = router.layer(axum::extract::DefaultBodyLimit::disable());
    tokio::spawn(async move { axum::serve(door, router).await });
    base
}

/// BLOK-713: whoever asks says where their AI is, so what it answers may be made to end the Studio of
/// everybody.
#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_model_costs_the_studio_little() {
    let mut cloud = Cloud::on(None).await;
    let mut asking = Asking::new(&cloud.apps[0]).await;
    cloud.studio = studio_that_reaches(&cloud).await;
    let ana = asking.enters(&cloud, "ana", &["see", "edit"]).await;
    let before = peak(&cloud);
    for calls in [1_500, 32] {
        let largest = Arc::new(Mutex::new(0));
        asking.model = a_hostile_model(calls, &largest).await;
        let anas = format!("{ana}; {}", asking.keeps(&cloud, &ana).await);
        let (status, said) = asking.ask(&cloud, &anas).await;
        let got = (status, &said["error"]);
        assert_eq!(got, (422, &json!("ai_too_long")), "{said}");
        let largest = *largest.lock().unwrap();
        assert!(largest < 5 << 20, "{calls} calls: a request of {largest}");
    }
    // As many at once as a project may have.
    let mut browsers = Vec::new();
    for who in ["bia", "caio", "davi"] {
        let cookie = asking.enters(&cloud, who, &["see", "edit"]).await;
        browsers.push(format!("{cookie}; {}", asking.keeps(&cloud, &cookie).await));
    }
    let asks = browsers.iter().map(|cookie| asking.ask(&cloud, cookie));
    for (status, said) in futures::future::join_all(asks).await {
        assert_eq!((status, &said["error"]), (422, &json!("ai_too_long")));
    }
    let took = peak(&cloud) - before;
    assert!(took < 96, "it took {took} MB");
    cloud.done().await;
}

/// Between Studio and `real`, a Postgres. Once `frozen`, a connection that asks for the runs gets
/// nothing more.
async fn goes_silent(door: tokio::net::TcpListener, real: String, frozen: Arc<AtomicBool>) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    loop {
        let (client, _) = door.accept().await.unwrap();
        let server = tokio::net::TcpStream::connect(&real).await.unwrap();
        let ((mut cr, mut cw), (mut sr, mut sw)) = (client.into_split(), server.into_split());
        let on = Arc::clone(&frozen);
        let ice = Arc::new(AtomicBool::new(false));
        let mute = Arc::clone(&ice);
        tokio::spawn(async move {
            let mut buf = vec![0; 65536];
            loop {
                let n = cr.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                if on.load(Ordering::Relaxed)
                    && String::from_utf8_lossy(&buf[..n]).contains("blok_run")
                {
                    mute.store(true, Ordering::Relaxed);
                }
                if sw.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            let mut buf = vec![0; 65536];
            loop {
                let n = sr.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                while ice.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                if cw.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
        });
    }
}

/// BLOK-732: the database of a project is its owner's, and may stop answering in the middle of a
/// statement. The work that waits for it holds the memory all projects share, and must end.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_that_goes_silent_keeps_nobody_else_out() {
    let Ok(postgres) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let cloud = Cloud::on(Some(&postgres)).await;
    let [shop, bank] = &cloud.apps;
    let frozen = Arc::new(AtomicBool::new(false));
    let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = door.local_addr().unwrap().port();
    let to = reqwest::Url::parse(&shop.dsn).unwrap();
    let real = format!("{}:{}", to.host_str().unwrap(), to.port().unwrap_or(5432));
    tokio::spawn(goes_silent(door, real, Arc::clone(&frozen)));
    let mut dsn = to.clone();
    dsn.set_host(Some("127.0.0.1")).unwrap();
    dsn.set_port(Some(port)).unwrap();
    let mut mine = Vec::new();
    // Two people, since one has half of the room at most.
    for (id, who) in [("p_1", "usr_1"), ("p_2", "usr_1"), ("p_3", "usr_3")] {
        let ticket = cloud.ticket(shop, EVERYTHING, |gives| {
            gives["project"]["id"] = json!(id);
            gives["who"]["id"] = json!(who);
            gives["database_url"] = json!(dsn.as_str());
        });
        let (status, said, cookie) = cloud.enter(id, &ticket).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{said}");
        mine.push((id, cookie));
    }
    let ticket = cloud.ticket(bank, EVERYTHING, |gives| {
        gives["who"]["id"] = json!("usr_2");
    });
    let (_, _, victim) = cloud.enter("p_bank", &ticket).await;
    let look = "/p_bank/__blok/api/v1/runs";
    assert_eq!(cloud.get(look, &victim).await.0, StatusCode::OK);
    frozen.store(true, Ordering::Relaxed);
    let stops = |of: &[(&'static str, String)]| {
        let asks = of.iter().flat_map(|one| [one, one]).map(|(id, cookie)| {
            let url = format!("{}/{id}/__blok/api/v1/runs", cloud.studio.base);
            Client::new()
                .get(url)
                .header("cookie", cookie)
                .timeout(Duration::from_secs(3))
                .send()
        });
        futures::future::join_all(asks.collect::<Vec<_>>())
    };
    // Four requests of one person over two projects leave room for the others (BLOK-734).
    let left = stops(&mine[..2]).await;
    assert!(left.iter().all(Result::is_err), "the browser closed them");
    assert_eq!(cloud.get(look, &victim).await.0, StatusCode::OK);
    let left = stops(&mine[2..]).await;
    assert!(left.iter().all(Result::is_err), "the browser closed them");
    // Each statement is given up after 20 s, and its memory is free for the others.
    let began = Instant::now();
    loop {
        let (status, said) = cloud.get(look, &victim).await;
        if status == StatusCode::OK {
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(40), "{status} {said}");
    }
    cloud.done().await;
}

/// One message of a Postgres server.
fn says(kind: u8, body: &[u8]) -> Vec<u8> {
    let len = u32::try_from(body.len() + 4).unwrap().to_be_bytes();
    [&[kind], len.as_slice(), body].concat()
}

/// What a program that only speaks as Postgres sends without end, by its name: `n` changes it.
fn flood(with: &str, columns: u16, n: u32) -> Vec<u8> {
    let large = "x".repeat(500_000);
    match with {
        "rows" => {
            let nulls = (-1_i32).to_be_bytes().repeat(columns.into());
            says(b'D', &[&columns.to_be_bytes(), nulls.as_slice()].concat()).repeat(1000)
        }
        "large settings" => says(b'S', format!("k{n}\0{large}\0").as_bytes()),
        "settings" => says(b'S', format!("k{n}\0{}\0", &large[..4000]).as_bytes()),
        _ => says(
            b'N',
            format!("SWARNING\0VWARNING\0C01000\0M{large}\0\0").as_bytes(),
        ),
    }
}

/// Between Studio and `real`, a Postgres. Once there is a word in `with`, a connection that asks for
/// the runs gets its [`flood`] in the middle of the answer.
async fn says_too_much(
    door: tokio::net::TcpListener,
    real: String,
    with: Arc<Mutex<&'static str>>,
) {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    loop {
        let (client, _) = door.accept().await.unwrap();
        let server = tokio::net::TcpStream::connect(&real).await.unwrap();
        let ((mut cr, mut cw), (mut sr, mut sw)) = (client.into_split(), server.into_split());
        let asked = Arc::new(AtomicBool::new(false));
        let (seen, with) = (Arc::clone(&asked), Arc::clone(&with));
        tokio::spawn(async move {
            let mut buf = vec![0; 65536];
            while let Ok(n @ 1..) = cr.read(&mut buf).await {
                if String::from_utf8_lossy(&buf[..n]).contains("blok_run") {
                    seen.store(true, Ordering::Relaxed);
                }
                if sw.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
        });
        tokio::spawn(async move {
            let (mut buf, mut columns) = (vec![0; 65536], 0);
            while let Ok(n @ 1..) = sr.read(&mut buf).await {
                let with = *with.lock().unwrap();
                let mut rest = &buf[..n];
                if !asked.load(Ordering::Relaxed) || with.is_empty() {
                    if cw.write_all(rest).await.is_err() {
                        break;
                    }
                    continue;
                }
                // These answers are short, and come whole.
                while let Some((head, _)) = rest.split_first_chunk::<5>() {
                    let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]);
                    let (one, more) = rest.split_at(1 + len as usize);
                    rest = more;
                    if cw.write_all(one).await.is_err() {
                        return;
                    }
                    if one[0] == b'T' {
                        columns = u16::from_be_bytes([one[5], one[6]]);
                    }
                    // The rows come after `BindComplete`.
                    for n in (0..).take_while(|_| one[0] == b'2') {
                        if cw.write_all(&flood(with, columns, n)).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });
    }
}

/// BLOK-733: a project may bring a server of its own that is no Postgres. What it sends without end
/// is not to take the memory of the others.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_that_says_too_much_costs_the_studio_little() {
    let Ok(postgres) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let cloud = Cloud::on(Some(&postgres)).await;
    let [shop, _] = &cloud.apps;
    let with = Arc::new(Mutex::new(""));
    let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = door.local_addr().unwrap().port();
    let mut dsn = reqwest::Url::parse(&shop.dsn).unwrap();
    let real = format!("{}:{}", dsn.host_str().unwrap(), dsn.port().unwrap_or(5432));
    tokio::spawn(says_too_much(door, real, Arc::clone(&with)));
    dsn.set_host(Some("127.0.0.1")).unwrap();
    dsn.set_port(Some(port)).unwrap();
    let ticket = cloud.ticket(shop, EVERYTHING, |gives| {
        gives["database_url"] = json!(dsn.as_str());
    });
    let (status, said, cookie) = cloud.enter("p_shop", &ticket).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{said}");
    let look = "/p_shop/__blok/api/v1/runs";
    let before = peak(&cloud);
    for what in ["large settings", "settings", "notices", "rows"] {
        *with.lock().unwrap() = what;
        let began = Instant::now();
        let (status, said) = cloud.get(look, &cookie).await;
        let took = peak(&cloud) - before;
        eprintln!("{what}: {took} MB, {:?}, {status} {said}", began.elapsed());
        assert!(status >= 400, "{what}: {status} {said}");
        assert!(took < 128, "{what} took {took} MB");
        assert!(began.elapsed() < Duration::from_secs(40), "{what}");
    }
    assert!(cloud.log().len() < 1_000_000, "its notices are in our log");
    *with.lock().unwrap() = "";
    assert_eq!(cloud.get(look, &cookie).await.0, StatusCode::OK);
    cloud.done().await;
}

/// BLOK-735: what a project's database tells of its last release is not to take more than the room
/// its opening was given, whatever size it says it has.
#[tokio::test(flavor = "multi_thread")]
async fn a_release_that_lies_about_its_size_does_not_open() {
    let Ok(postgres) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let cloud = Cloud::on(Some(&postgres)).await;
    let [shop, bank] = &cloud.apps;
    shop.one("ALTER TABLE blok_release_items RENAME TO items_of_mine")
        .await;
    shop.one(
        "INSERT INTO items_of_mine (kind, id, number, change, hash, about) \
         SELECT 'workflow', 'w' || g, (SELECT MAX(number) FROM blok_releases), 'added', '', '' \
         FROM generate_series(1000, 2999) g",
    )
    .await;
    // Little when its size is asked for; when it is read, 24 KB each, which take 400 KB as JSON.
    shop.one(
        "CREATE VIEW blok_release_items AS SELECT kind, id, number, change, hash, \
         CASE WHEN current_query() LIKE '%SUM(LENGTH%' THEN '' \
         ELSE '[' || repeat('0,', 12000) || '0]' END AS about FROM items_of_mine",
    )
    .await;
    let before = peak(&cloud);
    let ticket = cloud.ticket(shop, EVERYTHING, |_| {});
    let began = Instant::now();
    let (status, said, _) = cloud.enter("p_shop", &ticket).await;
    let took = peak(&cloud) - before;
    eprintln!("{took} MB, {:?}, {status} {said}", began.elapsed());
    assert_eq!(
        (status, &said["error"]),
        (StatusCode::CONFLICT, &json!("release_too_large"))
    );
    assert!(took < 128, "it took {took} MB");
    cloud.somebody(bank, EVERYTHING).await;
    cloud.done().await;
}

/// BLOK-735: the text of a release waits for the room to read it in, and what waits is not to take
/// the memory either. Each of three people opens two projects that say 8 MB and give 150.
#[tokio::test(flavor = "multi_thread")]
async fn openings_that_wait_with_much_text_cost_the_studio_little() {
    let Ok(postgres) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let cloud = Cloud::on(Some(&postgres)).await;
    let [shop, bank] = &cloud.apps;
    shop.one("ALTER TABLE blok_release_items RENAME TO items_of_mine")
        .await;
    shop.one(
        "INSERT INTO items_of_mine (kind, id, number, change, hash, about) \
         SELECT 'workflow', 'w' || g, (SELECT MAX(number) FROM blok_releases), 'added', '', '' \
         FROM generate_series(1000, 1159) g",
    )
    .await;
    shop.one(
        "CREATE VIEW blok_release_items AS SELECT kind, id, number, change, hash, \
         CASE WHEN id !~ '^w1[01]' THEN about \
         WHEN current_query() LIKE '%SUM(LENGTH%' THEN repeat('x', 50000) \
         ELSE repeat('x', 900000) END AS about FROM items_of_mine",
    )
    .await;
    let before = peak(&cloud);
    let tickets: Vec<_> = (0..6)
        .map(|n| {
            let id = format!("p_{n}");
            let ticket = cloud.ticket(shop, EVERYTHING, |gives| {
                gives["project"]["id"] = json!(id);
                gives["who"]["id"] = json!(format!("usr_{}", n / 2));
            });
            (id, ticket)
        })
        .collect();
    let began = Instant::now();
    let opens = tickets.iter().map(|(id, ticket)| cloud.enter(id, ticket));
    let opened = futures::future::join_all(opens).await;
    let took = peak(&cloud) - before;
    let said: Vec<_> = opened
        .iter()
        .map(|(status, said, _)| (status, &said["error"]))
        .collect();
    eprintln!("six openings: {took} MB, {:?}, {said:?}", began.elapsed());
    assert!(
        opened
            .iter()
            .all(|(status, ..)| *status == StatusCode::CONFLICT)
    );
    assert!(took < 256, "it took {took} MB");
    cloud.somebody(bank, EVERYTHING).await;
    cloud.done().await;
}
