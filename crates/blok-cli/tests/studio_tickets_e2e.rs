//! `blokctl studio serve --tickets` (BLOK-547): one Studio for every project of a panel. Real
//! processes: two apps, each with its database and its journal key, one Studio and a panel that
//! gives tickets as BLOK Cloud's does. On SQLite and, with `BLOK_TEST_POSTGRES_URL`, on Postgres.
#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "support/github.rs"]
mod github;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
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
        let db = SqlStore::connect(&dsn).await.unwrap();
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
            .env("BLOK_JOURNAL_KEY", &self.key);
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

async fn redeem(
    State(tickets): State<Tickets>,
    headers: HeaderMap,
    Json(ask): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let no = |status, code: &str| (status, Json(json!({ "error": code })));
    if headers["authorization"] != format!("Bearer {SECRET}") {
        return no(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let mut kept = tickets.0.lock().unwrap();
    let ticket = ask["ticket"].as_str().unwrap_or_default();
    let found = kept.get(ticket).cloned();
    match found.filter(|found| found["project"]["id"] == ask["project_id"]) {
        Some(found) if found.get("error").is_some() => no(
            StatusCode::CONFLICT,
            found["error"].as_str().unwrap_or_default(),
        ),
        Some(found) => {
            kept.remove(ticket);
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
}

const EVERYTHING: &[&str] = &["see", "seeValues", "operate"];

impl Cloud {
    async fn on(postgres: Option<&str>) -> Self {
        let tickets = Tickets::default();
        let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let panel = format!("http://{}", door.local_addr().unwrap());
        let router = Router::new().route("/v1/studio/redeem", post(redeem));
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
        let url = format!("{}/{project}/__blok/api/v1/session", self.studio.base);
        let ask = Client::new().post(url).json(&json!({ "ticket": ticket }));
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
    let mut command = Command::new(BIN);
    command
        .current_dir(dir)
        .args(["studio", "serve", "--tickets", panel])
        .env_remove("DATABASE_URL")
        .env("BLOK_STUDIO_TICKETS_SECRET", secret);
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
