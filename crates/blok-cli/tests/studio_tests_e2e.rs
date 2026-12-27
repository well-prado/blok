//! Studio runs the project's tests (BLOK-445), against a running `blokctl dev`: what it is told is
//! what the terminal prints, as it happens; a run stops when asked; and a request the app had
//! becomes a case that passes, with nothing secret in the file.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const ORDER: &str = "workflows/shop/order@1";
const ORDER_TEST: &str = "workflows/v1/shop/order/order.test.json";

struct App {
    child: Child,
    root: PathBuf,
    base: String,
    http: reqwest::Client,
    key: String,
}

impl Drop for App {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// An order that leaves a row, and a node that adds, with a property and a case that is wrong.
fn project(root: &Path) {
    write(
        root,
        "blok.json",
        r#"{ "name": "shop", "version": "1.0.0", "runtimes": { "runtime.nodejs": {} } }"#,
    );
    write(
        root,
        "migrations/0001_orders.sql",
        "CREATE TABLE orders (id INTEGER PRIMARY KEY, who TEXT NOT NULL);",
    );
    write(
        root,
        "queries/order.sql",
        "INSERT INTO orders (who) VALUES (:who) RETURNING id, who",
    );
    let order = json!({
        "name": "shop/order", "description": "Takes an order.",
        "trigger": { "http": { "method": "POST", "path": "/orders/:shop", "status": 201,
            "auth": { "mode": "required" }, "body": {
            "type": "object", "required": ["who", "password"], "additionalProperties": false,
            "properties": { "who": { "type": "string" }, "password": { "type": "string" } } } } },
        "steps": [{ "name": "order", "node": "db/write@1", "inputs": {
            "query": "order", "params": { "who": "${request.body.who}" } } }],
        "result": { "id": "${order.rows.0.id}", "shop": "${request.params.shop}",
            "from": "${request.headers.x-from}", "page": "${request.query.page}" }
    });
    write(
        root,
        "workflows/v1/shop/order/order.json",
        &order.to_string(),
    );
    let hold = json!({
        "name": "shop/hold", "description": "Waits for a yes.",
        "trigger": { "http": { "method": "POST", "path": "/holds" } },
        "steps": [{ "name": "yes", "wait": { "event": "yes", "timeout": "1h" } }],
        "result": { "key": "${request.headers.x-api-token}", "sid": "${request.cookies.sid}" }
    });
    write(root, "workflows/v1/shop/hold/hold.json", &hold.to_string());
    let contract = |id: &str, more: Value| {
        let mut contract = json!({
            "id": id, "version": "1.0.0", "runtime": "runtime.nodejs", "description": "Adds.",
            "input": { "type": "object", "required": ["a"], "additionalProperties": false,
                "properties": { "a": { "type": "integer", "minimum": 0, "maximum": 100 } } },
            "output": { "type": "object", "required": ["sum"], "additionalProperties": false,
                "properties": { "sum": { "type": "integer" } } },
            "errors": [], "effects": []
        });
        let all = contract.as_object_mut().unwrap();
        all.extend(more.as_object().unwrap().clone());
        contract.to_string()
    };
    let property = json!({ "properties": [
        { "name": "adds one", "holds": "output.sum == input.a + 1" }] });
    write(
        root,
        "nodes/v1/add/add.contract.json",
        &contract("math/add@1", property),
    );
    write(
        root,
        "nodes/v1/add/add.mjs",
        "export default async ({ a }) => ({ sum: a + 1 });\n",
    );
    write(
        root,
        "nodes/v1/add/add.test.json",
        &json!({ "node": "math/add@1", "cases": [
            { "name": "adds", "input": { "a": 1 }, "expect": { "output": { "sum": 2 } } },
            { "name": "is wrong", "input": { "a": 1 }, "expect": { "output": { "sum": 3 } } }
        ] })
        .to_string(),
    );
    write(
        root,
        "nodes/v1/slow/slow.contract.json",
        &contract("math/slow@1", json!({})),
    );
    write(
        root,
        "nodes/v1/slow/slow.mjs",
        "export default async ({ a }) => { await new Promise((done) => setTimeout(done, 60000)); return { sum: a }; };\n",
    );
    write(
        root,
        "nodes/v1/slow/slow.test.json",
        &json!({ "node": "math/slow@1", "cases": [{ "name": "waits", "input": { "a": 1 } }] })
            .to_string(),
    );
}

impl App {
    async fn start(port: u16) -> Self {
        let nanos = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("blok-studio-tests-{port}-{nanos}"));
        project(&root);
        let child = Command::new(BIN)
            .current_dir(&root)
            .args(["dev", "--port", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut app = Self {
            child,
            root,
            base: format!("http://127.0.0.1:{port}"),
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            key: String::new(),
        };
        let until = Instant::now() + Duration::from_secs(60);
        let health = format!("{}/health", app.base);
        while app.http.get(&health).send().await.is_err() {
            assert!(Instant::now() < until, "the app did not start");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let kept = std::fs::read_to_string(app.root.join(".blok/studio.secret.json")).unwrap();
        let kept: Value = serde_json::from_str(&kept).unwrap();
        kept["key"].as_str().unwrap().clone_into(&mut app.key);
        app
    }

    fn api(&self, path: &str) -> String {
        format!("{}/__blok/api/v1/tests{path}", self.base)
    }

    async fn get(&self, path: &str) -> Value {
        let answer = self.http.get(self.api(path)).send().await.unwrap();
        answer.json().await.unwrap()
    }

    async fn post(&self, path: &str, body: &Value) -> (u16, Value) {
        let sent = self.http.post(self.api(path)).json(body);
        let answer = sent.header("x-blok-studio-key", &self.key).send().await;
        let answer = answer.unwrap();
        (answer.status().as_u16(), answer.json().await.unwrap())
    }

    /// Starts tests; their id.
    async fn run(&self, what: Value) -> String {
        let (status, job) = self.post("", &what).await;
        assert_eq!(status, 202, "{job:#}");
        job["id"].as_str().unwrap().to_owned()
    }

    /// The events of a run, read as they come until its end.
    async fn follow(&self, id: &str) -> Vec<Value> {
        let live = self.http.get(self.api(&format!("/runs/{id}/live")));
        let read = async { live.send().await.unwrap().text().await.unwrap() };
        let text = tokio::time::timeout(Duration::from_secs(90), read).await;
        let text = text.expect("the run did not end");
        let data = text.lines().filter_map(|line| line.strip_prefix("data: "));
        data.map(|data| serde_json::from_str(data).unwrap())
            .collect()
    }

    fn terminal(&self, args: &[&str]) -> (bool, String) {
        let ran = Command::new(BIN)
            .current_dir(&self.root)
            .args(args)
            .output();
        let ran = ran.unwrap();
        let out = [ran.stdout, ran.stderr].concat();
        (ran.status.success(), String::from_utf8(out).unwrap())
    }

    /// Orders for real.
    async fn order(&self) {
        let sent = self
            .http
            .post(format!("{}/orders/s%C3%A3o%20luiz?page=2", self.base));
        let sent = sent.bearer_auth("dev:vera").header("x-from", "phone");
        let sent = sent
            .header("x-api-token", "tok-secret")
            .header("cookie", "sid=cookie-secret");
        let body = json!({ "who": "vera", "password": "hunter2" });
        let answer = sent.json(&body).send().await.unwrap();
        assert_eq!(answer.status(), 201);
    }
}

/// The results without what differs from one run to the next.
fn plain(mut report: Value) -> Value {
    for file in report["files"].as_array_mut().unwrap() {
        for case in file["cases"].as_array_mut().unwrap() {
            case.as_object_mut().unwrap().remove("ms");
        }
    }
    report
}

#[tokio::test(flavor = "multi_thread")]
async fn it_says_what_the_terminal_says_as_it_happens() {
    let app = App::start(3221).await;
    let known = app.get("").await;
    let of = |known: &Value, id: &str| {
        let files = known["files"].as_array().unwrap().clone();
        files.into_iter().find(|file| file["id"] == id).unwrap()
    };
    let add = of(&known, "math/add@1");
    assert_eq!(add["cases"], json!(["adds", "is wrong"]));
    assert_eq!(add["properties"], json!(["adds one"]));
    assert_eq!(add["last"], Value::Null);
    // A route without a test shows, for its first case.
    assert_eq!(of(&known, ORDER)["file"], Value::Null);

    let id = app
        .run(json!({ "kind": "properties", "only": ["math/add"], "cases": 20 }))
        .await;
    let events = app.follow(&id).await;
    let names: Vec<&str> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["start", "file", "case", "case", "case", "end"]);
    assert_eq!(events[0]["total"], 3);
    let end = events.last().unwrap();
    assert_eq!(end["code"], "node_tests_failed", "{end:#}");
    let args = [
        "test",
        "math/add",
        "--properties",
        "--cases",
        "20",
        "--json",
    ];
    let (ok, said) = app.terminal(&args);
    assert!(!ok, "{said}");
    let report: Value = serde_json::from_str(&said[said.find('{').unwrap()..]).unwrap();
    assert_eq!(plain(end["report"].clone()), plain(report));

    let job = app.get(&format!("/runs/{id}?after=4")).await;
    assert_eq!(job["state"], "failed", "{job:#}");
    assert_eq!((&job["passed"], &job["failed"]), (&json!(2), &json!(1)));
    assert_eq!(job["events"].as_array().unwrap().len(), 2);
    let last = of(&app.get("").await, "math/add@1")["last"].clone();
    assert_eq!(
        (&last["failed"], &last["stale"]),
        (&json!(["is wrong"]), &json!(false))
    );

    // Without the key nothing runs, and a run that cannot start says so.
    let sent = app.http.post(app.api("")).json(&json!({ "kind": "cases" }));
    assert_eq!(sent.send().await.unwrap().status(), 403);
    let id = app.run(json!({ "kind": "proofs" })).await;
    let events = app.follow(&id).await;
    assert_eq!(
        events.last().unwrap()["code"],
        "invalid_input",
        "{events:#?}"
    );
    assert_eq!(app.get(&format!("/runs/{id}")).await["state"], "error");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_stops_when_asked() {
    let app = App::start(3222).await;
    let id = app
        .run(json!({ "kind": "cases", "only": ["math/slow"] }))
        .await;
    let until = Instant::now() + Duration::from_secs(30);
    while app.get(&format!("/runs/{id}")).await["lines"].as_u64() < Some(2) {
        assert!(Instant::now() < until, "the test did not start");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (status, busy) = app.post("", &json!({ "kind": "cases" })).await;
    assert_eq!(
        (status, &busy["error"], &busy["run"]),
        (409, &json!("tests_running"), &json!(id))
    );
    let stop = app.http.delete(app.api(&format!("/runs/{id}")));
    assert_eq!(stop.send().await.unwrap().status(), 403, "no key, no stop");
    let stop = app.http.delete(app.api(&format!("/runs/{id}")));
    let stop = stop.header("x-blok-studio-key", &app.key).send().await;
    assert_eq!(stop.unwrap().status(), 202);
    let events = app.follow(&id).await;
    assert_eq!(events.last().unwrap()["code"], "cancelled", "{events:#?}");
    assert_eq!(app.get(&format!("/runs/{id}")).await["state"], "cancelled");
    // The app goes on, and so may other tests.
    let id = app
        .run(json!({ "kind": "cases", "only": ["math/add"] }))
        .await;
    assert_eq!(app.follow(&id).await.last().unwrap()["report"]["passed"], 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_becomes_a_case_without_its_secrets() {
    let app = App::start(3223).await;
    let ask = json!({ "workflow": ORDER, "name": "vera orders" });
    let (status, none) = app.post("/cases", &ask).await;
    assert_eq!(
        (status, &none["error"]),
        (404, &json!("no_request")),
        "{none:#}"
    );
    app.order().await;
    // A route this simple keeps no journal, so nobody knows who called.
    let (status, who) = app.post("/cases", &ask).await;
    assert_eq!(
        (status, &who["error"]),
        (422, &json!("needs_auth")),
        "{who:#}"
    );
    let ask = json!({ "workflow": ORDER, "name": "vera orders", "auth": "vera" });
    let (status, made) = app.post("/cases", &ask).await;
    assert_eq!(status, 201, "{made:#}");
    assert_eq!(made["file"], ORDER_TEST);
    assert_eq!(made["hidden"], json!(["/body/password"]), "{made:#}");
    let text = std::fs::read_to_string(app.root.join(ORDER_TEST)).unwrap();
    for secret in [
        "hunter2",
        "tok-secret",
        "cookie-secret",
        "dev:vera",
        "Bearer",
    ] {
        assert!(!text.contains(secret), "{secret} is in {text}");
    }
    let file: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        file["cases"],
        json!([{
            "name": "vera orders",
            "request": { "path": "/orders/s%C3%A3o%20luiz", "query": { "page": "2" },
                "headers": { "x-from": "phone" }, "auth": "vera",
                "body": { "who": "vera", "password": "[REDACTED]" } },
            "expect": { "status": 201 }
        }])
    );
    let (ok, said) = app.terminal(&["test", "shop/order"]);
    assert!(ok, "{said}");

    // An open run still holds the real values, for its next steps; the file does not get them.
    let sent = app.http.post(format!("{}/holds", app.base));
    let sent = sent
        .header("x-api-token", "tok-secret")
        .header("cookie", "sid=cookie-secret");
    let sent = sent.json(&json!({ "password": "hunter2", "who": "vera" }));
    assert_eq!(sent.send().await.unwrap().status(), 202);
    let hold = json!({ "workflow": "workflows/shop/hold@1", "name": "asks" });
    let (status, made) = app.post("/cases", &hold).await;
    assert_eq!(status, 201, "{made:#}");
    let hidden = json!(["/body/password", "/cookies/sid", "/headers/x-api-token"]);
    assert_eq!(made["hidden"], hidden, "{made:#}");
    let text = std::fs::read_to_string(app.root.join(made["file"].as_str().unwrap())).unwrap();
    assert!(
        !text.contains("hunter2") && !text.contains("-secret"),
        "{text}"
    );

    // One written for the test needs no run, and is what the person wrote.
    let written = json!({ "workflow": ORDER, "name": "written", "auth": "vera",
        "request": { "params": { "shop": "a" }, "headers": { "x-from": "phone" },
            "body": { "who": "vera", "password": "made up" } },
        "expect": { "status": 201 } });
    let (status, made) = app.post("/cases", &written).await;
    assert_eq!(status, 201, "{made:#}");
    assert_eq!((&made["run"], &made["hidden"]), (&json!(null), &json!([])));
    assert_eq!(made["case"]["request"]["body"]["password"], "made up");
    let mut both = written.clone();
    both["run"] = json!("run_1");
    assert_eq!(app.post("/cases", &both).await.0, 422);

    let (status, twice) = app.post("/cases", &ask).await;
    assert_eq!((status, &twice["error"]), (409, &json!("case_exists")));
    let more = json!({ "workflow": ORDER, "name": "with a made-up password",
        "fill": { "/body/password": "made up" }, "auth": "ana",
        "expect": { "status": 201, "body": { "from": "phone", "shop": "são luiz" } } });
    let (status, made) = app.post("/cases", &more).await;
    assert_eq!((status, &made["hidden"]), (201, &json!([])), "{made:#}");
    let wrong = json!({ "workflow": ORDER, "name": "x", "expect": { "stauts": 201 } });
    assert_eq!(app.post("/cases", &wrong).await.0, 422);
    let text = std::fs::read_to_string(app.root.join(ORDER_TEST)).unwrap();
    let id = app
        .run(json!({ "kind": "cases", "only": ["shop/order"] }))
        .await;
    let events = app.follow(&id).await;
    assert_eq!(
        events.last().unwrap()["report"]["passed"],
        3,
        "{text}\n{events:#?}"
    );

    // Everything that can go wrong with that same request, as the terminal does it.
    let id = app
        .run(json!({ "kind": "faults", "workflow": ORDER, "case": "vera orders" }))
        .await;
    let events = app.follow(&id).await;
    let end = events.last().unwrap();
    assert_eq!(end["ok"], true, "{events:#?}");
    let input = json!({ "body": { "who": "vera", "password": "x" }, "params": { "shop": "a" },
        "headers": { "x-from": "phone" }, "query": {} });
    let args = [
        "test", "--faults", ORDER, "--auth", "vera", "--json", "--input",
    ];
    let (ok, said) = app.terminal(&[&args[..], &[&input.to_string()]].concat());
    assert!(ok, "{said}");
    let said: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(end["report"], said);
    let told = events.iter().filter(|e| e["event"] == "fault").count();
    assert_eq!(told, said["outcomes"].as_array().unwrap().len());
    assert!(told > 0, "{said:#}");
    let first = &said["outcomes"][0];
    assert_eq!(first["fault"], "crashBefore", "{said:#}");
    assert!(first["step"].is_string(), "{said:#}");
}
