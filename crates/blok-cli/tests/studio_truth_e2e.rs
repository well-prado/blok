//! The Studio shows what the engine did (BLOK-441). `examples/every-form` runs under
//! `blokctl serve --workers` with every trigger and every form of workflow, in each state a run can be
//! in; what `/__blok/api/v1` says of it is compared with the journal's own rows, read with plain
//! SQL, with what the bank's handlers wrote, and with the command line. On SQLite, and on Postgres
//! with `BLOK_TEST_POSTGRES_URL`.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use blok_http::sign_jwt_hs256;
use reqwest::{Client, Method};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const SECRET: &str = "truth-test-secret-0123456789abcdef";
/// The journal, as the database has it.
const PROOFS: [(&str, &str); 6] = [
    (
        "runs",
        "SELECT run_id, workflow_id, status, owner, output_json, error_text, parent_run_id,
             retry_of, cancel_reason, abandon_reason, started_by FROM blok_runs ORDER BY run_id",
    ),
    (
        "steps",
        "SELECT run_id, step_key, output_json FROM blok_run_steps ORDER BY run_id, step_key",
    ),
    (
        "events",
        "SELECT run_id, step_key, kind, COUNT(*) AS n FROM blok_run_events
             GROUP BY run_id, step_key, kind ORDER BY run_id, step_key, kind",
    ),
    (
        "plain",
        "SELECT run_id, workflow_id, ok FROM blok_trace_runs
             WHERE run_id NOT IN (SELECT run_id FROM blok_runs) ORDER BY run_id",
    ),
    (
        "dead",
        "SELECT id, payload_json FROM blok_dispatch_dead ORDER BY id",
    ),
    (
        "records",
        "SELECT stream, part, record_offset, value_json FROM blok_stream_records
             ORDER BY stream, part, record_offset",
    ),
];

struct App {
    child: Child,
    dir: PathBuf,
    base: String,
    db: String,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let (path, name) = (entry.path(), entry.file_name());
        if path.is_dir() && name != ".blok" {
            copy(&path, &to.join(name));
        } else if path.is_file() {
            std::fs::copy(&path, to.join(name)).unwrap();
        }
    }
}

/// The example, and a route that reads BLOK's tables with the SQL above.
fn project(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-truth-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/every-form");
    copy(&example, &dir);
    let mut steps = Vec::new();
    let mut result = json!({});
    std::fs::create_dir_all(dir.join("queries/proof")).unwrap();
    for (name, sql) in PROOFS {
        std::fs::write(dir.join(format!("queries/proof/{name}.sql")), sql).unwrap();
        steps.push(json!({ "name": name, "node": "db/query@1", "inputs": { "query": format!("proof/{name}") } }));
        result[name] = json!(format!("${{{name}.rows}}"));
    }
    let proof = json!({ "name": "proof", "description": "Reads the journal's rows.", "steps": steps,
        "trigger": { "http": { "method": "GET", "path": "/proof" } }, "result": result });
    std::fs::create_dir_all(dir.join("workflows/v1/proof/rows")).unwrap();
    std::fs::write(
        dir.join("workflows/v1/proof/rows/rows.json"),
        proof.to_string(),
    )
    .unwrap();
    dir
}

fn client() -> Client {
    Client::builder().no_proxy().build().unwrap()
}

fn text(value: &Value) -> &str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("no text in {value}"))
}

fn list(value: &Value) -> &Vec<Value> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("no list in {value}"))
}

/// A value the database keeps as text.
fn stored(value: &Value) -> Value {
    value
        .as_str()
        .map_or(Value::Null, |text| serde_json::from_str(text).unwrap())
}

impl App {
    async fn start(tag: &str, db: Option<String>) -> Self {
        let dir = project(tag);
        let db =
            db.unwrap_or_else(|| format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display()));
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .unwrap()
            .port();
        let log = std::fs::File::create(dir.join("app.log")).unwrap();
        let child = Command::new(BIN)
            .arg("--cwd")
            .arg(&dir)
            .args(["serve", "--studio", "--workers", "--host", "127.0.0.1"])
            .args(["--port", &port.to_string(), "--db", &db])
            .env("BLOK_JWT_SECRET", SECRET)
            .env("BLOK_TRACE_RUNS_PER_SECOND", "all")
            .env_remove("DATABASE_URL")
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let app = Self {
            child,
            dir,
            base,
            db,
        };
        for _ in 0..600 {
            let ready = client().get(format!("{}/ready", app.base)).send().await;
            if ready.is_ok_and(|r| r.status().is_success()) {
                return app;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("no answer:\n{}", app.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("app.log")).unwrap_or_default()
    }

    async fn send(&self, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let ana = json!({ "sub": "ana", "exp": 4_102_444_800_u64, "scope": "blok:studio" });
        let mut request = client()
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(sign_jwt_hs256(SECRET.as_bytes(), &ana));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let answer = request.send().await.unwrap();
        let status = answer.status().as_u16();
        let text = answer.text().await.unwrap();
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (status, body)
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        self.send(Method::POST, path, Some(body)).await
    }

    /// Charges `order`; `more` says what the bank does and what comes after.
    async fn pay(&self, order: &str, mut more: Value) -> (u16, Value) {
        more["id"] = json!(order);
        self.post("/orders/pay", more).await
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.send(Method::GET, path, None).await;
        assert_eq!(status, 200, "{path}: {body}\n{}", self.log());
        body
    }

    async fn studio(&self, path: &str) -> Value {
        self.get(&format!("/__blok/api/v1{path}")).await
    }

    fn cli(&self, args: &[&str]) -> Value {
        let out = Command::new(BIN)
            .arg("--cwd")
            .arg(&self.dir)
            .args(args)
            .args(["--db", &self.db, "--json"])
            .env_remove("DATABASE_URL")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        serde_json::from_str(&said)
            .unwrap_or_else(|_| panic!("{args:?}: {said}{}", String::from_utf8_lossy(&out.stderr)))
    }

    async fn open(&self, id: &str) -> Value {
        // A cron's run is named after its workflow, slashes and all.
        let id = id.replace('/', "%2F");
        self.studio(&format!("/runs/{id}")).await
    }

    /// Every run the Studio lists, page after page.
    async fn listed(&self) -> Vec<Value> {
        let (mut runs, mut next) = (Vec::new(), String::new());
        loop {
            let page = self.studio(&format!("/runs?limit=50{next}")).await;
            runs.extend(list(&page["runs"]).iter().cloned());
            match page["next"].as_str() {
                Some(at) => next = format!("&after={at}"),
                None => return runs,
            }
        }
    }

    /// The newest run of `order`, of the workflow that takes the money.
    async fn paying(&self, order: &str) -> String {
        let path = format!("/runs?tag=order:{order}&workflow=workflows/orders/pay@1");
        let found = self.studio(&path).await;
        text(&found["runs"][0]["id"]).to_owned()
    }

    async fn until_is(&self, order: &str, status: &str) -> Value {
        for _ in 0..300 {
            let path = format!("/runs?tag=order:{order}&workflow=workflows/orders/pay@1");
            let found = self.studio(&path).await;
            if found["runs"][0]["status"] == status {
                let id = text(&found["runs"][0]["id"]);
                return self.open(id).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{order} never was {status}:\n{}", self.log());
    }
}

/// What the database says of a run, in the Studio's words: a run let go after a passing error
/// (nobody has it, and it says why) is `retrying`.
fn status_of(row: &Value) -> &str {
    let status = text(&row["status"]);
    let free = row["owner"].is_null() && row["error_text"].is_string();
    if status == "running" && free {
        "retrying"
    } else {
        status
    }
}

/// The rows of the engine's own that are no step of the workflow.
fn is_a_step(key: &str) -> bool {
    !["~caught", "~failed", ":timed-out", "__committed", ".child"]
        .iter()
        .any(|mark| key.ends_with(mark))
}

fn differ(what: &str, shown: &Value, really: &Value) -> Result<(), String> {
    if shown == really {
        return Ok(());
    }
    Err(format!("{what}\n  shown: {shown}\n  truth: {really}"))
}

/// One run, as the Studio opens it, against its row.
fn same_run(row: &Value, view: &Value) -> Result<(), String> {
    let (id, run) = (text(&row["run_id"]), &view["run"]);
    let said = |field: &str| format!("{id}: {field}");
    differ(&said("status"), &run["status"], &json!(status_of(row)))?;
    differ(&said("workflow"), &run["workflow"], &row["workflow_id"])?;
    differ(&said("error"), &run["error"], &row["error_text"])?;
    differ(&said("parent"), &run["parentRunId"], &row["parent_run_id"])?;
    differ(
        &said("who started it"),
        &run["startedBy"],
        &row["started_by"],
    )?;
    differ(
        &said("cancel"),
        &run["cancel"]["reason"],
        &row["cancel_reason"],
    )?;
    differ(
        &said("abandon"),
        &run["abandoned"]["reason"],
        &row["abandon_reason"],
    )?;
    let output = stored(&row["output_json"]);
    let shown = run["output"].get("value").cloned().unwrap_or(Value::Null);
    differ(&said("output"), &shown, &output)
}

/// Its steps, against the outputs and the events of the journal.
fn same_steps(id: &str, view: &Value, proof: &Value) -> Result<(), String> {
    let of = |table: &str| -> Vec<Value> {
        let rows = list(&proof[table]).iter();
        rows.filter(|row| row["run_id"] == id).cloned().collect()
    };
    let steps: BTreeMap<&str, &Value> = list(&view["steps"])
        .iter()
        .map(|step| (text(&step["path"]), step))
        .collect();
    let rows = of("steps");
    let mut stored_steps = BTreeSet::new();
    for row in rows.iter().filter(|row| is_a_step(text(&row["step_key"]))) {
        let key = text(&row["step_key"]);
        let step = steps
            .get(key)
            .ok_or_else(|| format!("{id}: {key} ran and is not shown"))?;
        stored_steps.insert(key);
        if step["kind"] == "wait" {
            continue;
        }
        differ(
            &format!("{id}: state of {key}"),
            &step["state"],
            &json!("succeeded"),
        )?;
        differ(
            &format!("{id}: output of {key}"),
            &step["output"]["value"],
            &stored(&row["output_json"]),
        )?;
    }
    let events = of("events");
    steps.iter().try_for_each(|(path, step)| {
        let saved = stored_steps.contains(path);
        same_step(&format!("{id}: {path}"), step, saved, &|kind| {
            let row = events
                .iter()
                .find(|e| e["step_key"] == *path && e["kind"] == kind);
            row.map_or(0, |e| e["n"].as_u64().unwrap())
        })
    })
}

/// One step, against how many events of each kind the journal has of it.
fn same_step(
    which: &str,
    step: &Value,
    saved: bool,
    count: &dyn Fn(&str) -> u64,
) -> Result<(), String> {
    let (starts, fails) = (count("started"), count("failed"));
    if step["state"] == "not_run" && (starts + fails > 0 || saved) {
        return Err(format!("{which} ran and is shown as not run"));
    }
    if starts > 0 {
        let tries = json!(starts - count("not_run"));
        differ(&format!("{which}: tries"), &step["attempts"], &tries)?;
    }
    if starts > 0 && starts == fails {
        differ(&format!("{which}: state"), &step["state"], &json!("failed"))?;
    }
    let undo = [("undo_failed", "failed"), ("undo_finished", "done")];
    match undo.iter().find(|(kind, _)| count(kind) > 0) {
        Some((_, word)) => differ(&format!("{which}: undo"), &step["undo"], &json!(word)),
        None => Ok(()),
    }
}

/// The money that moved is the money the Studio shows moving: the bank's own table against the
/// steps of every run that call it.
fn same_bank(bank: &Value, views: &[Value]) -> Result<(), String> {
    let mut shown = BTreeSet::new();
    for view in views {
        let id = text(&view["run"]["id"]);
        for step in list(&view["steps"]) {
            let did = match step["node"].as_str() {
                Some("bank/charge@1") => "charged",
                Some("bank/refund@1") => "refunded",
                _ => continue,
            };
            if step["state"] == "succeeded" {
                shown.insert(format!("{did} {id}:{}", text(&step["path"])));
            }
        }
    }
    let really: BTreeSet<String> = list(bank)
        .iter()
        .map(|row| format!("{} {}", text(&row["did"]), text(&row["step"])))
        .collect();
    differ("what the bank did", &json!(shown), &json!(really))
}

impl App {
    /// Every run of the app, once: `Err` says the first thing the Studio shows otherwise.
    async fn compare(&self) -> Result<(), String> {
        let proof = self.get("/proof").await;
        let listed = self.listed().await;
        let shown: BTreeMap<&str, &Value> =
            listed.iter().map(|run| (text(&run["id"]), run)).collect();
        let durable = list(&proof["runs"]);
        let mut views = Vec::new();
        for row in durable {
            let id = text(&row["run_id"]);
            let line = shown
                .get(id)
                .ok_or_else(|| format!("{id} is not in the list"))?;
            differ(
                &format!("{id}: status in the list"),
                &line["status"],
                &json!(status_of(row)),
            )?;
            let view = self.open(id).await;
            same_run(row, &view)?;
            same_steps(id, &view, &proof)?;
            views.push(view);
        }
        for row in list(&proof["plain"]) {
            let id = text(&row["run_id"]);
            let line = shown
                .get(id)
                .ok_or_else(|| format!("{id} is not in the list"))?;
            let status = if row["ok"] == 1 {
                "completed"
            } else {
                "failed"
            };
            differ(&format!("{id}: status"), &line["status"], &json!(status))?;
        }
        let bank = self.get("/orders/look").await;
        same_bank(&bank["bank"], &views)
    }

    /// The app works while it is read (a cron, a retry): what is compared must hold in one look.
    async fn holds(&self) {
        let mut why = String::new();
        for _ in 0..40 {
            match self.compare().await {
                Ok(()) => return,
                Err(said) => why = said,
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        panic!("{why}\n{}", self.log());
    }
}

/// Leaves one order in each state a run can be in, or in the state it goes through.
async fn every_state(app: &App) {
    while_they_work(app).await;
    for (id, more, want) in [
        ("ok", json!({}), 200),
        ("refused", json!({ "bank": "refused" }), 402),
        ("back", json!({ "then": "undo" }), 409),
        (
            "stuck",
            json!({ "then": "undo", "brokenRefund": true }),
            409,
        ),
        (
            "given-up",
            json!({ "then": "undo", "brokenRefund": true }),
            409,
        ),
        ("waits", json!({ "then": "wait" }), 202),
        ("delivered", json!({ "then": "wait" }), 202),
        ("stopped", json!({ "then": "wait" }), 202),
    ] {
        let (status, said) = app.pay(id, more).await;
        assert_eq!(status, want, "{id}: {said}");
    }
    a_person_steps_in(app).await;
    for (order, status) in [
        ("ok", "completed"),
        ("slow", "completed"),
        ("refused", "failed"),
        ("back", "compensated"),
        ("stuck", "stuck"),
        ("given-up", "abandoned"),
        ("waits", "waiting"),
        ("delivered", "completed"),
        ("stopped", "cancelled"),
        ("away", "failed"),
    ] {
        app.until_is(order, status).await;
    }
}

/// A run that tries again and one whose step is working, looked at meanwhile.
async fn while_they_work(app: &App) {
    let (status, said) = app.pay("away", json!({ "bank": "away" })).await;
    let said = (status, &said["status"]);
    assert_eq!(said, (202, &json!("retrying")));
    let trying = app.until_is("away", "retrying").await;
    assert_eq!(trying["steps"][0]["error"], "away", "{trying}");
    let (slow, ()) = tokio::join!(app.pay("slow", json!({ "bank": "slow" })), async {
        let view = app.until_is("slow", "running").await;
        assert_eq!(view["steps"][0]["state"], "running", "{view}");
        app.holds().await;
    });
    assert_eq!(slow.0, 200);
}

/// Gives up a stuck run, sends what a run waits for, and stops another from the terminal.
async fn a_person_steps_in(app: &App) {
    let id = app.paying("given-up").await;
    let why = json!({ "reason": "Refunded by hand." });
    let abandon = format!("/__blok/api/runs/{id}/abandon");
    let (status, said) = app.post(&abandon, why).await;
    assert_eq!(status, 200, "{said}");
    let id = app.paying("delivered").await;
    let signal = format!("/__blok/api/runs/{id}/signals/delivered");
    let (status, said) = app.post(&signal, json!({ "by": "bob" })).await;
    assert!(status < 300, "{said}");
    let id = app.paying("stopped").await;
    app.cli(&["cancel", &id, "--reason", "The customer left."]);
}

/// Starts a workflow by each kind of trigger, and one order that goes through every form.
async fn every_trigger(app: &App) {
    let (status, said) = app.post("/orders", json!({ "id": "a1" })).await;
    assert!(status == 201 || status == 202, "{said}");
    let (_, said) = app
        .post("/orders", json!({ "id": "a2", "invoice": "wait" }))
        .await;
    assert_eq!(said["status"], "suspended", "{said}");
    for (id, bank) in [("job", "ok"), ("dead", "refused")] {
        let (status, said) = app
            .post("/orders/jobs", json!({ "id": id, "bank": bank }))
            .await;
        assert_eq!(status, 200, "{said}");
    }
    let ask = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "order_status", "arguments": { "id": "a1" } } });
    let (status, said) = app.post("/mcp", ask).await;
    assert!(status == 200 && said["result"]["isError"] != true, "{said}");
    assert!(said["result"].is_object(), "{said}");
}

/// The Studio lists a run started by each of them.
async fn each_trigger_started_a_run(app: &App) {
    for _ in 0..200 {
        let runs = app.listed().await;
        let kinds: BTreeSet<&str> = runs
            .iter()
            .filter_map(|r| r["startedBy"].as_str())
            .collect();
        let wanted = [
            "channel", "cron", "http", "mcp", "queue", "run", "runs", "stream",
        ];
        if wanted.iter().all(|kind| kinds.contains(kind)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let kinds: Vec<Value> = app
        .listed()
        .await
        .iter()
        .map(|r| r["startedBy"].clone())
        .collect();
    panic!("{kinds:?}\n{}", app.log());
}

/// A step that starts another workflow is one step, and waits while the other one waits.
async fn a_parent_waits_for_its_child(app: &App) {
    let found = app
        .studio("/runs?tag=order:a2&workflow=workflows/orders/place@1")
        .await;
    let id = text(&found["runs"][0]["id"]);
    let view = app.open(id).await;
    let invoice: Vec<&Value> = list(&view["steps"])
        .iter()
        .filter(|s| text(&s["path"]).starts_with("invoice"))
        .collect();
    assert_eq!(invoice.len(), 1, "{invoice:?}");
    assert_eq!(invoice[0]["state"], "waiting");
    let child = app
        .studio(&format!("/runs/{}", text(&invoice[0]["childRunId"])))
        .await;
    assert_eq!(
        (&child["run"]["status"], &child["run"]["parentRunId"]),
        (&json!("waiting"), &json!(id))
    );
}

/// Queues, dead letters, streams and what a new run would do again: the screens' answers against
/// the terminal's.
async fn the_terminal_says_the_same(app: &App) {
    let shown = app.studio("/queues").await["queues"].clone();
    let said = app.cli(&["queue", "ls"])["queues"].clone();
    for count in ["queue", "ready", "delayed", "running", "dead"] {
        assert_eq!(shown[0][count], said[0][count], "{count}: {shown} {said}");
    }
    let shown = app.studio("/dead-letters").await["dead"].clone();
    let said = app.cli(&["queue", "dead"])["dead"].clone();
    let rows = app.get("/proof").await["dead"].clone();
    assert_eq!(
        (list(&shown).len(), list(&said).len(), list(&rows).len()),
        (1, 1, 1)
    );
    assert_eq!(shown[0]["id"], said[0]["item"]["id"]);
    assert_eq!(shown[0]["error"], said[0]["error"]);
    assert_eq!(shown[0]["payload"], stored(&rows[0]["payload_json"]));

    let shown = app.studio("/streams").await["streams"][0].clone();
    let said = app.cli(&["stream", "ls"])["streams"][0].clone();
    assert_eq!(
        (&shown["stream"], &shown["records"]),
        (&said["name"], &said["records"])
    );
    let (group, theirs) = (&shown["groups"][0], &said["groups"][0]);
    let at = &group["partitions"][0];
    for field in ["nextOffset", "head", "lag"] {
        assert_eq!(at[field], theirs[field], "{field}: {shown} {said}");
    }
    let shown = app.studio("/streams/orders/records").await;
    let rows = app.get("/proof").await["records"].clone();
    let values: BTreeSet<String> = list(&shown["records"])
        .iter()
        .map(|r| r["value"].to_string())
        .collect();
    let really: BTreeSet<String> = list(&rows)
        .iter()
        .map(|r| stored(&r["value_json"]).to_string())
        .collect();
    assert_eq!(values, really);
}

async fn proven(app: &App) {
    every_trigger(app).await;
    every_state(app).await;
    each_trigger_started_a_run(app).await;
    a_parent_waits_for_its_child(app).await;
    app.holds().await;
    the_terminal_says_the_same(app).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_studio_shows_what_the_engine_did() {
    let app = App::start("lite", None).await;
    proven(&app).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_studio_shows_what_the_engine_did_on_postgres() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: no BLOK_TEST_POSTGRES_URL");
        return;
    };
    let name = format!("blok_truth_{}", std::process::id());
    let db = blok_store_sql::ScratchDatabase::create(&admin, &name)
        .await
        .unwrap();
    let app = App::start("pg", Some(db.url().to_owned())).await;
    proven(&app).await;
    drop(app);
    db.drop_database().await.unwrap();
}

/// Each of the 150 screens of the approved design names the tests that hold its data to what is
/// there, the issue that brings what it still lacks, or why it shows none.
#[test]
fn every_screen_names_the_test_of_its_data() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let map = std::fs::read_to_string(here.join("tests/fixtures/studio_screens.json")).unwrap();
    let map: BTreeMap<String, Value> = serde_json::from_str(&map).unwrap();
    assert_eq!(map.len(), 150);
    for (screen, of) in &map {
        let tests = of["tests"].as_array().cloned().unwrap_or_default();
        let excused = of["waits"].is_string() || of["none"].is_string();
        assert!(!tests.is_empty() || excused, "{screen} names no test");
        for test in &tests {
            let (file, name) = text(test).split_once("::").unwrap();
            let code = std::fs::read_to_string(here.join("..").join(file)).unwrap();
            assert!(code.contains(&format!("fn {name}(")), "{screen}: no {test}");
        }
    }
}
