//! Studio tries a workflow out while somebody writes it (BLOK-444), against a running
//! `blokctl dev`: each step that acts leaves a row, so what ran twice shows.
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
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const ORDER: &str = "workflows/v1/shop/order/order.json";

struct App {
    child: Option<Child>,
    root: PathBuf,
    base: String,
    http: reqwest::Client,
    key: String,
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const HTTP_ERRORS: [&str; 4] = ["http_busy", "http_lost", "http_refused", "http_unreachable"];

/// The inputs of a step that leaves a row.
fn mark(step: &str) -> Value {
    json!({ "query": "mark", "params": { "step": step, "who": "x" } })
}

/// `stock` and `charge` leave a row each; `tell` calls a service outside; `paid` waits for an event.
fn order(mail: &str) -> Value {
    let row = |step: &str| json!({ "query": "mark", "params": { "step": step, "who": "${request.body.who}" } });
    json!({
        "name": "shop/order", "description": "Takes an order.",
        "trigger": { "http": { "method": "POST", "path": "/orders/:id",
            "errors": { "http_busy": 503, "http_lost": 503, "http_refused": 502, "http_unreachable": 503, "sold_out": 409 }, "body": {
            "type": "object", "required": ["who"], "additionalProperties": false,
            "properties": { "who": { "type": "string" }, "password": { "type": "string" }, "vip": { "type": "boolean" } }
        } } },
        "steps": [
            { "name": "stock", "node": "db/write@1", "inputs": row("stock") },
            { "conditions": [{ "if": "${request.body.vip} == true", "steps": [
                { "name": "gift", "node": "db/write@1", "inputs": row("gift") }
            ] }] },
            { "name": "charge", "node": "db/write@1", "inputs": row("charge"), "undo": [
                { "name": "refund", "node": "db/write@1", "inputs": row("refund") }
            ] },
            { "name": "tell", "node": "http/request@1", "inputs": {
                "method": "POST", "url": mail, "body": { "id": "${charge.rows.0.id}" } } },
            { "name": "end", "node": "data/map@1", "inputs": {
                "order": "${request.params.id}", "stock": "${stock.rows.0.id}", "charge": "${charge.rows.0.id}" } }
        ],
        "result": "${end}"
    })
}

impl App {
    async fn start(port: u16, order: &Value) -> Self {
        let nanos = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("blok-try-{port}-{nanos}"));
        write(
            &root,
            "blok.json",
            r#"{ "name": "shop", "version": "1.0.0", "runtimes": {}, "observability": { "modules": ["metrics"] },
                "verifyAllow": { "workflows/shop/order@1": ["no-undo"] } }"#,
        );
        write(
            &root,
            "migrations/0001_marks.sql",
            "CREATE TABLE marks (id INTEGER PRIMARY KEY, step TEXT NOT NULL, who TEXT NOT NULL);",
        );
        write(
            &root,
            "queries/mark.sql",
            "INSERT INTO marks (step, who) VALUES (:step, :who) RETURNING id, step",
        );
        write(
            &root,
            "queries/marks.sql",
            "SELECT step FROM marks ORDER BY id",
        );
        write(&root, ORDER, &order.to_string());
        write(
            &root,
            "workflows/v1/shop/order/order.test.json",
            &json!({ "cases": [{ "name": "a vip", "request": { "path": "/orders/v%2017?from=ad",
                "body": { "who": "vera", "vip": true } } }] })
            .to_string(),
        );
        write(
            &root,
            "workflows/v1/shop/marks/marks.json",
            &json!({
                "name": "shop/marks", "description": "Lists the marks.",
                "trigger": { "http": { "method": "GET", "path": "/marks" } },
                "steps": [{ "name": "all", "node": "db/query@1", "inputs": { "query": "marks" } }],
                "result": "${all.rows}"
            })
            .to_string(),
        );
        write(
            &root,
            "workflows/v1/shop/one/one.json",
            &json!({
                "name": "shop/one", "description": "Marks one item and tells a service.",
                "trigger": { "http": { "method": "POST", "path": "/one", "errors": HTTP_ERRORS.map(|e| (e, 503)).into_iter().collect::<std::collections::BTreeMap<_, _>>() } },
                "steps": [
                    { "name": "note", "node": "db/write@1", "inputs": mark("note") },
                    { "name": "tell", "node": "http/request@1", "inputs": { "method": "POST", "url": "${request.body.url}" } }
                ],
                "result": "${note.rows.0}"
            })
            .to_string(),
        );
        let child = Command::new(BIN)
            .current_dir(&root)
            .args(["dev", "--port", &port.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut app = Self {
            child: Some(child),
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

    async fn get(&self, path: &str) -> Value {
        let answer = self.http.get(format!("{}{path}", self.base)).send().await;
        answer.unwrap().json().await.unwrap()
    }

    /// The steps that left a row, in order.
    async fn marks(&self) -> Vec<String> {
        let rows = self.get("/marks").await;
        let step = |row: &Value| row["step"].as_str().unwrap().to_owned();
        rows.as_array().unwrap().iter().map(step).collect()
    }

    async fn ask(&self, draft: &Value, how: &Value) -> (u16, Value) {
        let mut body = json!({ "file": ORDER, "text": draft.to_string() });
        body.as_object_mut()
            .unwrap()
            .extend(how.as_object().unwrap().clone());
        let url = format!("{}/__blok/api/v1/try", self.base);
        let sent = self.http.post(url).header("x-blok-studio-key", &self.key);
        let answer = sent.json(&body).send().await.unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or_default())
    }

    async fn tried(&self, draft: &Value, how: Value) -> Value {
        let (status, answer) = self.ask(draft, &how).await;
        assert_eq!(status, 200, "{how}: {answer:#}");
        assert_eq!(answer["run"]["try"], true, "{answer:#}");
        answer
    }

    async fn refused(&self, draft: &Value, how: Value) -> (u16, String) {
        let (status, answer) = self.ask(draft, &how).await;
        (
            status,
            answer["error"].as_str().unwrap_or_default().to_owned(),
        )
    }

    /// Orders for real; the id of its run.
    async fn order(&self, body: &Value) -> String {
        let sent = self.http.post(format!("{}/orders/7", self.base));
        let answer = sent.json(body).send().await.unwrap();
        assert_eq!(answer.status(), 200);
        let runs = self
            .get("/__blok/api/runs?workflow=workflows/shop/order@1")
            .await;
        let real = |run: &&Value| run["try"] != true;
        let run = runs["runs"].as_array().unwrap().iter().find(real).unwrap();
        run["runId"].as_str().unwrap().to_owned()
    }
}

/// A service that counts its requests.
async fn service() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mail", listener.local_addr().unwrap());
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&count);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buffer = [0_u8; 4096];
            let _ = socket.read(&mut buffer).await;
            let said = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
            let _ = socket.write_all(said).await;
        }
    });
    (url, count)
}

fn state<'a>(answer: &'a Value, path: &str) -> &'a Value {
    let steps = answer["steps"].as_array().unwrap();
    let step = steps.iter().find(|step| step["path"] == path);
    step.unwrap_or_else(|| panic!("no {path}: {answer:#}"))
}

#[tokio::test]
async fn a_draft_runs_from_a_step_without_the_ones_before_it_running_again() {
    let (mail, sent) = service().await;
    let sent = || sent.load(std::sync::atomic::Ordering::SeqCst);
    let saved = order(&mail);
    let app = App::start(3211, &saved).await;

    // Nothing ran yet, so there is no real request.
    let none = app.refused(&saved, json!({ "until": "stock" })).await;
    assert_eq!(none, (404, "no_request".to_owned()));
    let run = app.order(&json!({ "who": "ana" })).await;
    assert_eq!(app.marks().await, ["stock", "charge"]);
    assert_eq!(sent(), 1);

    // The draft changes its last step, and starts there.
    let mut draft = saved.clone();
    draft["steps"][4]["inputs"]["note"] = json!("new");
    let from = json!({ "from": { "run": run, "step": "end" } });
    let answer = app.tried(&draft, from).await;
    let output = json!({ "order": "7", "stock": 1, "charge": 2, "note": "new" });
    assert_eq!(answer["run"]["output"]["value"], output, "{answer:#}");
    assert_eq!(answer["run"]["status"], "completed");
    assert_eq!(state(&answer, "charge")["given"], "earlier");
    assert_eq!(
        state(&answer, "charge")["output"]["value"]["rows"][0]["id"],
        2
    );
    assert_eq!(app.marks().await, ["stock", "charge"]);
    assert_eq!(sent(), 1);
    // The file is as it was.
    let text = std::fs::read_to_string(app.root.join(ORDER)).unwrap();
    assert_eq!(text, saved.to_string());

    // From the charge, only it and what follows act; without a yes nothing does.
    let mut from = json!({ "from": { "run": run, "step": "charge" } });
    let (status, warned) = app.ask(&draft, &from).await;
    assert_eq!(
        (status, &warned["error"]),
        (409, &json!("needs_confirmation"))
    );
    let effects = json!([{ "step": "tell", "node": "http/request@1", "effects": ["network"] }]);
    assert_eq!(warned["effects"], effects);
    assert_eq!(app.marks().await.len(), 2);
    from["confirm"] = json!(["tell"]);
    let answer = app.tried(&draft, from).await;
    assert_eq!(answer["run"]["output"]["value"]["charge"], 3);
    assert_eq!(app.marks().await, ["stock", "charge", "charge"]);
    assert_eq!(sent(), 2);

    // Tries are marked, and no metric counts them.
    let runs = app.get("/__blok/api/runs").await;
    let tries = runs["runs"].as_array().unwrap().iter();
    assert_eq!(tries.filter(|run| run["try"] == true).count(), 2);
    let metrics = app.http.get(format!("{}/metrics", app.base)).send().await;
    let metrics = metrics.unwrap().text().await.unwrap();
    let mut counted = metrics.lines().filter(|line| {
        line.starts_with("blok_workflow_runs_total") && line.contains("shop/order@1")
    });
    let line = counted.next().unwrap_or_else(|| panic!("{metrics}"));
    assert!(line.ends_with(" 1"), "{line}");
}

#[tokio::test]
async fn a_try_stops_where_asked_takes_pins_and_each_kind_of_request() {
    let (mail, sent) = service().await;
    let saved = order(&mail);
    let app = App::start(3212, &saved).await;
    let ana = json!({ "body": { "who": "ana" }, "params": { "id": "9" } });

    // Until a block: it runs, and nothing after it, which so needs no yes.
    let how = json!({ "request": ana, "until": "charge" });
    let answer = app.tried(&saved, how).await;
    assert_eq!(answer["stopped"], json!({ "at": "charge", "why": "until" }));
    assert_eq!(answer["run"]["status"], "stopped");
    assert_eq!(state(&answer, "charge")["state"], "succeeded");
    assert_eq!(state(&answer, "tell")["state"], "not_run");
    // Nothing was undone: a person looks at what it did.
    assert_eq!(app.marks().await, ["stock", "charge"]);

    // In a branch not taken, it stops at that block's end.
    let how = json!({ "request": ana, "until": "c1:gift" });
    let answer = app.tried(&saved, how).await;
    assert_eq!(answer["stopped"]["why"], "until");
    assert_eq!(app.marks().await, ["stock", "charge", "stock"]);

    // The case of the test file, its path's params and all; what is fixed is not called.
    let how = json!({ "case": "a vip", "pins": {
        "tell": { "status": 200, "headers": {}, "body": {} },
        "charge": { "rows": [{ "id": 77, "step": "charge" }], "rowsAffected": 1 }
    } });
    let answer = app.tried(&saved, how).await;
    let output = json!({ "order": "v 17", "stock": 4, "charge": 77 });
    assert_eq!(answer["run"]["output"]["value"], output, "{answer:#}");
    assert_eq!(state(&answer, "tell")["given"], "pinned");
    let marks = ["stock", "charge", "stock", "stock", "gift"];
    assert_eq!(app.marks().await, marks);

    // A wait is not waited for: a time passes, an event takes its payload or stops there.
    let mut waits = saved.clone();
    let steps = waits["steps"].as_array_mut().unwrap();
    steps.truncate(1);
    steps.push(json!({ "wait": { "for": "3d" } }));
    steps.push(json!({ "name": "paid", "wait": { "event": "paid", "timeout": "1d" } }));
    waits["result"] = json!({ "by": "${paid.payload.by}" });
    let answer = app.tried(&waits, json!({ "request": ana })).await;
    assert_eq!(answer["stopped"], json!({ "at": "paid", "why": "event" }));
    let how = json!({ "request": ana, "pins": { "paid": { "by": "pix" } } });
    let answer = app.tried(&waits, how).await;
    assert_eq!(answer["run"]["output"]["value"], json!({ "by": "pix" }));
    assert_eq!(state(&answer, "paid")["kind"], "wait");
    assert_eq!(state(&answer, "paid")["given"], "pinned");

    // A real request's secret is gone: the step that reads it is not called.
    app.order(&json!({ "who": "ana", "password": "hunter22" }))
        .await;
    let before = app.marks().await.len();
    let mut reads = saved.clone();
    reads["steps"][0]["inputs"]["params"]["who"] = json!("${request.body.password}");
    let answer = app.tried(&reads, json!({ "until": "stock" })).await;
    assert_eq!(answer["stopped"], json!({ "at": "stock", "why": "secret" }));
    assert_eq!(app.marks().await.len(), before);

    // What a try is refused for, before anything runs.
    let bad = json!({ "request": { "body": { "vip": true } }, "until": "stock" });
    let mut broken = saved.clone();
    broken["steps"][4]["inputs"]["order"] = json!("${nobody.id}");
    for (draft, how, code) in [
        (&saved, bad, (422, "invalid_request")),
        (
            &broken,
            json!({ "request": ana }),
            (422, "draft_has_problems"),
        ),
        (
            &saved,
            json!({ "request": ana, "until": "gone" }),
            (422, "unknown_step"),
        ),
        (
            &saved,
            json!({ "request": ana, "case": "a vip" }),
            (422, "invalid_request"),
        ),
        (&saved, json!({ "case": "nobody" }), (404, "case_not_found")),
        (&saved, json!({ "run": "nobody" }), (404, "run_not_found")),
    ] {
        let refused = app.refused(draft, how).await;
        assert_eq!(refused, (code.0, code.1.to_owned()));
    }
    assert_eq!(app.marks().await.len(), before);
    assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Without the key of this `dev`, nothing runs.
    let url = format!("{}/__blok/api/v1/try", app.base);
    let body = json!({ "file": ORDER, "text": saved.to_string(), "request": ana });
    let keyless = app.http.post(url).json(&body).send().await.unwrap();
    assert_eq!(keyless.status(), 403);
}

#[tokio::test]
async fn blocks_items_and_called_workflows_are_steps_of_a_try_too() {
    let (mail, sent) = service().await;
    let sent = || sent.load(std::sync::atomic::Ordering::SeqCst);
    let write = |step: &str| json!({ "name": step, "node": "db/write@1", "inputs": mark(step) });
    let undone = |step: &str| {
        let mut one = write(step);
        one["undo"] = json!([write(&format!("undo_{step}"))]);
        one
    };
    let mut saved = order(&mail);
    saved["trigger"]["http"]["body"]["properties"]["items"] =
        json!({ "type": "array", "items": { "type": "string" } });
    saved["steps"] = json!([
        { "name": "fan", "node": "workflows/shop/one@1", "each": "${request.body.items}", "inputs": { "url": mail } },
        { "parallel": [
            undone("left"),
            { "transaction": "both", "steps": [write("tx_a"), write("tx_b")] },
            { "conditions": [{ "if": "${request.body.who} == 'ana'", "steps": [write("hers")] }] }
        ] },
        undone("last")
    ]);
    saved["result"] = json!({ "fan": "${fan}", "last": "${last.rows.0.id}" });
    let app = App::start(3213, &saved).await;
    let body = json!({ "who": "ana", "items": ["a", "b"] });
    let run = app.order(&body).await;
    let first = app.marks().await;
    assert_eq!(first.len(), 7, "{first:?}");
    assert_eq!(sent(), 2);

    // Every item, branch and called workflow before the step is given; only its own undo runs.
    let mut draft = saved.clone();
    let steps = draft["steps"].as_array_mut().unwrap();
    steps.push(json!({ "fail": "sold_out" }));
    let from = json!({ "from": { "run": run, "step": "last" } });
    let answer = app.tried(&draft, from).await;
    assert_eq!(answer["run"]["error"], "sold_out", "{answer:#}");
    assert_eq!(app.marks().await[7..], ["last", "undo_last"]);
    assert_eq!(state(&answer, "fan[1]")["given"], "earlier");
    assert_eq!(sent(), 2);

    // Inside the workflow it calls: the warning names the step there, and the try stops there.
    let request = json!({ "body": body });
    let (status, warned) = app.ask(&saved, &json!({ "request": request })).await;
    assert_eq!(
        (status, &warned["effects"][0]["step"]),
        (409, &json!("fan:tell"))
    );
    let how = json!({ "request": request, "until": "fan:note" });
    let answer = app.tried(&saved, how).await;
    assert_eq!(
        answer["stopped"],
        json!({ "at": "fan:note", "why": "until" })
    );
    assert_eq!(app.marks().await[9..], ["note"]);

    // A stop inside a transaction takes its writes back, as a failure would.
    let how = json!({ "from": { "run": run, "step": "last" }, "until": "p1:t1:tx_a" });
    let inside = app.tried(&saved, how).await;
    assert_eq!(inside["stopped"]["why"], "until", "{inside:#}");
    assert_eq!(app.marks().await.len(), 10);
    let how = json!({ "request": request, "until": "p1:t1:tx_a", "pins": { "fan": [] } });
    let answer = app.tried(&saved, how).await;
    assert_eq!(answer["stopped"]["at"], "p1:t1:tx_a", "{answer:#}");
    let marks = app.marks().await;
    assert!(
        !marks[10..].iter().any(|mark| mark.starts_with("tx_")),
        "{marks:?}"
    );
    assert_eq!(sent(), 2);
}
