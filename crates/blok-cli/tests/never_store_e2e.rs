//! BLOK-750 (ADR 0083): content of a workflow or a step with `neverStore` is in no table, trace, log
//! nor file of a real `blokctl serve --workers`, on `SQLite` and, when `BLOK_TEST_POSTGRES_URL` names a
//! server, on Postgres. The same workflow without it proves that the search finds what is stored.
//! Then the server is killed with SIGKILL in the middle of a run, with and without the request.
//! Skipped, with a line on stderr, without node.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use blok_store_sql::ScratchDatabase;
use reqwest::Method;
use resilience_common::{Answer, Db, Replica, client, fresh_dir, now_ms, send};
use serde_json::{Value, json};

fn has_node() -> bool {
    let node = Command::new("node").arg("--version").output();
    let found = node.is_ok_and(|o| o.status.success());
    if !found {
        eprintln!("skip: node is not on PATH");
    }
    found
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

async fn blokctl(dir: &Path, args: &[&str]) {
    use clap::Parser;
    let probe = FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.0.0");
    let args = std::iter::once("blokctl").chain(args.iter().copied());
    let cli = blok_cli::Cli::parse_from(args);
    let done = blok_cli::execute_cli(cli, dir, &probe).await;
    done.unwrap_or_else(|e| panic!("blokctl failed: {}", e.message));
}

/// The project of the fixture, which keeps its lines and every step's values: as much as it can.
async fn project(label: &str) -> PathBuf {
    let dir = fresh_dir(label);
    blokctl(&dir, &["init", ".", "--runtimes", "runtime.nodejs"]).await;
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/never-store");
    copy_tree(&fixture, &dir);
    blokctl(&dir, &["obs", "add", "logging", "--backend", "blok"]).await;
    blokctl(&dir, &["obs", "add", "tracing"]).await;
    dir
}

/// A database, and every text its tables hold.
struct Kept {
    db: Db,
    dsn: String,
    file: Option<PathBuf>,
    _scratch: Option<ScratchDatabase>,
}

impl Kept {
    async fn sqlite(dir: &Path) -> Self {
        let file = dir.join(".blok/kept.sqlite");
        let dsn = file.to_str().unwrap().to_owned();
        let db = Db::connect(&format!("sqlite://{dsn}?mode=rwc")).await;
        Self {
            db,
            dsn,
            file: Some(file),
            _scratch: None,
        }
    }

    async fn postgres(label: &str) -> Option<Self> {
        let admin = std::env::var("BLOK_TEST_POSTGRES_URL").ok()?;
        let name = format!("{}_{}", label.replace('-', "_"), now_ms());
        let scratch = ScratchDatabase::create(&admin, &name).await.unwrap();
        let dsn = scratch.url().to_owned();
        Some(Self {
            db: Db::connect(&dsn).await,
            dsn,
            file: None,
            _scratch: Some(scratch),
        })
    }

    async fn tables(&self) -> Vec<String> {
        let sql = if self.file.is_some() {
            "SELECT name AS t FROM sqlite_master WHERE type = 'table'"
        } else {
            "SELECT tablename AS t FROM pg_tables WHERE schemaname = 'public'"
        };
        let rows = self.db.rows(sql, vec![]).await;
        let names = rows.iter().map(|row| row["t"].as_str().unwrap().to_owned());
        names.collect()
    }

    /// Every row of every table as text, each line with its table; and the `SQLite` files whole, the
    /// WAL and freed pages included.
    async fn everything(&self) -> Vec<(String, String)> {
        let mut found = Vec::new();
        for table in self.tables().await {
            let rows = if self.file.is_some() {
                let columns = format!("SELECT name AS c FROM pragma_table_info('{table}')");
                let columns = self.db.rows(&columns, vec![]).await;
                let text = |column: &Value| {
                    let column = column.as_str().unwrap();
                    format!("COALESCE(CAST(\"{column}\" AS TEXT), '')")
                };
                let texts: Vec<String> = columns.iter().map(|row| text(&row["c"])).collect();
                let texts = texts.join(" || ' ' || ");
                format!("SELECT {texts} AS line FROM \"{table}\"")
            } else {
                format!("SELECT t::text AS line FROM \"{table}\" t")
            };
            for row in self.db.rows(&rows, vec![]).await {
                let line = row["line"].as_str().unwrap_or("");
                found.push((table.clone(), line.to_owned()));
            }
        }
        for file in self.file.iter().flat_map(|file| {
            let name = file.to_str().unwrap();
            ["", "-wal"].map(|end| PathBuf::from(format!("{name}{end}")))
        }) {
            let bytes = std::fs::read(&file).unwrap_or_default();
            found.push((file.display().to_string(), lossy(&bytes)));
        }
        found
    }

    /// The last run of `workflow`.
    async fn run(&self, workflow: &str) -> Value {
        let sql = "SELECT status, input_json, output_json, error_text FROM blok_runs \
                   WHERE workflow_id = $1 ORDER BY created_at_ms DESC LIMIT 1";
        let rows = self.db.rows(sql, vec![json!(workflow)]).await;
        rows.into_iter().next().map_or(Value::Null, Value::Object)
    }
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A collector of the app's OpenTelemetry: every byte it is sent.
struct Otlp {
    url: String,
    heard: Arc<Mutex<Vec<u8>>>,
}

impl Otlp {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let heard = Arc::<Mutex<Vec<u8>>>::default();
        let kept = Arc::clone(&heard);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
                let mut buffer = vec![0_u8; 65536];
                while let Ok(n @ 1..) = stream.read(&mut buffer) {
                    kept.lock().unwrap().extend_from_slice(&buffer[..n]);
                }
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                );
            }
        });
        Self { url, heard }
    }

    fn text(&self) -> String {
        lossy(&self.heard.lock().unwrap())
    }
}

/// Every file under `dir`: the app's logs, its series and what it wrote for itself.
fn files(dir: &Path, found: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            files(&path, found);
        } else if !path.to_string_lossy().contains("kept.sqlite") {
            let text = lossy(&std::fs::read(&path).unwrap_or_default());
            found.push((path.display().to_string(), text));
        }
    }
}

/// A mark as it may be stored: as it is, in base64 and in hex.
fn shapes(mark: &str) -> [String; 3] {
    let coded = base64::engine::general_purpose::STANDARD_NO_PAD.encode(mark);
    let hex = mark.bytes().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    });
    [mark.to_owned(), coded, hex]
}

/// Where any of `marks` is.
fn holding(places: &[(String, String)], marks: &[&str]) -> Vec<String> {
    let shapes: Vec<String> = marks.iter().flat_map(|mark| shapes(mark)).collect();
    let mut found = Vec::new();
    for (place, text) in places {
        for shape in &shapes {
            if let Some(at) = text.find(shape.as_str()) {
                let from = text.floor_char_boundary(at.saturating_sub(120));
                found.push(format!("{place}: ..{}", &text[from..at + shape.len()]));
            }
        }
    }
    found
}

struct Bed {
    dir: PathBuf,
    kept: Kept,
    otlp: Otlp,
    port: u16,
}

impl Bed {
    async fn start(&self) -> Replica {
        let env = [
            ("BLOK_KEEP_VALUES", "all"),
            ("BLOK_TRACE_RUNS_PER_SECOND", "all"),
            ("BLOK_RUN_LEASE_MS", "3000"),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", self.otlp.url.as_str()),
        ];
        Replica::start_with(&self.dir, &self.kept.dsn, self.port, &env).await
    }

    async fn places(&self, replica: &Replica) -> Vec<(String, String)> {
        // The history, the counters and the lines reach their stores behind the answer.
        tokio::time::sleep(Duration::from_millis(6500)).await;
        let mut places = self.kept.everything().await;
        files(&self.dir, &mut places);
        places.push(("stderr".to_owned(), replica.log()));
        places.push(("otlp".to_owned(), self.otlp.text()));
        places
    }

    /// The `id` of every call of the node `content/send@1`.
    fn sent(&self) -> Vec<String> {
        let text = std::fs::read_to_string(self.dir.join("sent.log")).unwrap_or_default();
        let ids = text.lines().filter_map(|line| line.split(' ').next());
        ids.map(str::to_owned).collect()
    }

    fn times(&self, id: &str) -> usize {
        self.sent().iter().filter(|sent| *sent == id).count()
    }

    /// The last run of `workflow` once it ended.
    async fn ended(&self, workflow: &str) -> Value {
        for _ in 0..600 {
            let run = self.kept.run(workflow).await;
            let status = run["status"].as_str().unwrap_or("");
            if ["completed", "failed", "compensated"].contains(&status) {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{workflow} did not end: {}", self.kept.run(workflow).await);
    }
}

async fn post(base: &str, path: &str, headers: &[(&str, &str)], body: Value) -> Answer {
    let url = format!("{base}{path}");
    send(&client(), Method::POST, &url, headers, &body).await
}

/// One request of `/whole` or `/plain`, with a mark in each part; the answer holds them all.
async fn ask(base: &str, route: &str, key: &str) -> Answer {
    let path = format!("/{route}/MARKPATH{route}?q=MARKQUERY{route}");
    let (note, key) = (format!("MARKHEAD{route}"), format!("{route}-{key}"));
    let headers = [("x-note", note.as_str()), ("idempotency-key", key.as_str())];
    let body = json!({ "text": format!("MARKBODY{route}") });
    post(base, &path, &headers, body).await
}

async fn scenario(label: &str, port: u16, postgres: bool) {
    if !has_node() {
        return;
    }
    let dir = project(label).await;
    let kept = if postgres {
        let Some(kept) = Kept::postgres(label).await else {
            return;
        };
        kept
    } else {
        Kept::sqlite(&dir).await
    };
    let bed = Bed {
        dir,
        kept,
        otlp: Otlp::start(),
        port,
    };
    let replica = bed.start().await;
    callers_get_everything(&bed, &replica.base).await;
    nothing_is_stored(&bed, &replica).await;
    passes_are_kept_once_a_minute(&bed, &replica).await;
    jobs_and_stopped_runs(&bed, &replica).await;
    killed_in_the_middle(&bed, replica).await;
}

/// The answers and the errors are whole, and a key sent again runs nothing.
#[allow(clippy::cognitive_complexity)]
async fn callers_get_everything(bed: &Bed, base: &str) {
    let first = ask(base, "whole", "k1").await;
    let text = first.body["text"].as_str().unwrap_or("").to_owned();
    for mark in [
        "MARKBODYwhole",
        "MARKQUERYwhole",
        "MARKHEADwhole",
        "MARKPATHwhole",
        "-OUT-OUT-SAVED-SENT",
    ] {
        assert!(
            first.status == 200 && text.contains(mark),
            "{mark}: {first:?}"
        );
    }
    assert_eq!(bed.times("a"), 1, "{:?}", bed.sent());
    let again = ask(base, "whole", "k1").await;
    assert_eq!(again.status, 409, "{again:?}");
    assert_eq!(again.body["error"], "answer_not_stored");
    assert_eq!(again.body["status"], 200);
    assert_eq!(bed.times("a"), 1, "the same key ran again");

    for (how, status) in [("refused", 422), ("bug", 500), ("away", 503)] {
        let body = json!({ "text": "MARKERROR", "how": how });
        let key = [("idempotency-key", how)];
        let answer = post(base, "/breaks", &key, body.clone()).await;
        assert_eq!(answer.status, status, "{how}: {answer:?}");
        if how == "refused" {
            assert_eq!(answer.body["message"], "cannot take MARKERROR");
        }
        let again = post(base, "/breaks", &key, body).await;
        assert_eq!(again.body["error"], "answer_not_stored", "{again:?}");
        assert_eq!(again.body["status"], status);
    }
    // On some steps: what they return, and what the workflow one of them runs is given.
    let steps = post(base, "/steps", &[], json!({ "ref": "doc7", "ms": 0 })).await;
    assert_eq!(steps.body["text"], "FETCHED-DOC7-CONTENT-SENT", "{steps:?}");

    // The same route without it stores all of it: the search finds what there is.
    let plain = ask(base, "plain", "k1").await;
    assert_eq!(plain.status, 200, "{plain:?}");
    assert_eq!(ask(base, "plain", "k1").await.body, plain.body);
}

async fn nothing_is_stored(bed: &Bed, replica: &Replica) {
    let places = bed.places(replica).await;
    let marks = [
        "MARKBODYwhole",
        "MARKQUERYwhole",
        "MARKHEADwhole",
        "MARKPATHwhole",
        "MARKERROR",
        "FETCHED-DOC7",
    ];
    let found = holding(&places, &marks);
    assert!(found.is_empty(), "{}", found.join("\n"));
    let found = holding(&places, &["MARKBODYplain"]).join("\n");
    for place in [
        "blok_runs",
        "blok_run_steps",
        "blok_trace_spans",
        "blok_idempotency",
        "stderr",
    ] {
        assert!(
            found.contains(&format!("{place}: ")),
            "{place} is not in\n{found}"
        );
    }
    assert!(!bed.otlp.text().is_empty(), "no trace was exported");

    let run = bed.kept.run("workflows/whole@1").await;
    assert_eq!(run["status"], "completed");
    for column in ["input_json", "output_json"] {
        let marker: Value = serde_json::from_str(run[column].as_str().unwrap()).unwrap();
        let bytes = marker["$blokNeverStored"]["bytes"].as_u64();
        assert!(bytes.unwrap_or(0) > 20, "{marker}");
    }
    let run = bed.kept.run("workflows/breaks@1").await;
    let error = run["error_text"].as_str().unwrap();
    assert!(
        error.starts_with("[away] (content/refuse@1): The text"),
        "{error}"
    );
    // The history says how long each step took, how it ended and how big its values were.
    let sql = "SELECT * FROM blok_trace_spans WHERE run_id IN \
               (SELECT run_id FROM blok_runs WHERE workflow_id = 'workflows/whole@1')";
    let spans = json!(bed.kept.db.rows(sql, vec![]).await).to_string();
    assert!(
        spans.contains("notStored") && spans.contains("content/send@1"),
        "{spans}"
    );
}

/// Read 60 times in a row, and fired by a cron each second: a row a minute, not one a pass.
async fn passes_are_kept_once_a_minute(bed: &Bed, replica: &Replica) {
    let http = client();
    for route in ["poll", "poll-plain"] {
        let url = format!("{}/{route}", replica.base);
        for _ in 0..60 {
            let answer = send(&http, Method::GET, &url, &[], &Value::Null).await;
            assert_eq!(answer.status, 200, "{answer:?}");
        }
    }
    tokio::time::sleep(Duration::from_millis(6500)).await;
    let count = async |table: &str, workflow: &str| {
        let sql = format!("SELECT COUNT(*) AS n FROM {table} WHERE workflow_id = $1");
        bed.kept.db.count(&sql, vec![json!(workflow)]).await
    };
    // `BLOK_TRACE_RUNS_PER_SECOND=all` keeps every other pass.
    let plain = count("blok_trace_runs", "workflows/poll-plain@1").await;
    assert_eq!(plain, 60);
    let polled = count("blok_trace_runs", "workflows/poll@1").await;
    assert!((1..=2).contains(&polled), "{polled} rows of 60 passes");
    let swept = count("blok_trace_runs", "workflows/sweep@1").await;
    assert!((1..=3).contains(&swept), "{swept} rows of the cron");
    for workflow in ["workflows/poll@1", "workflows/sweep@1"] {
        let journaled = count("blok_runs", workflow).await;
        assert_eq!(journaled, 0, "{workflow} is journaled");
    }
    // Every pass is counted all the same.
    let sql = "SELECT * FROM blok_run_durations";
    let counted = json!(bed.kept.db.rows(sql, vec![]).await).to_string();
    assert!(counted.contains("workflows/poll@1"), "{counted}");
}

/// Jobs of a queue, taken by the server's own worker, and `blokctl cancel` from a terminal.
#[allow(clippy::cognitive_complexity)] // one story, step by step
async fn jobs_and_stopped_runs(bed: &Bed, replica: &Replica) {
    let run_of = async |id: &str| {
        let sql = "SELECT run_id, status, input_json, error_text FROM blok_runs \
                   WHERE workflow_id = 'workflows/ship@1' AND input_json LIKE $1";
        let rows = bed.kept.db.rows(sql, vec![json!(format!("%{id}%"))]).await;
        rows.into_iter().next().map_or(Value::Null, Value::Object)
    };
    for id in ["stays", "moves"] {
        let asked = post(&replica.base, &format!("/ships/{id}"), &[], json!({})).await;
        assert_eq!(asked.status, 200, "{asked:?}");
    }
    let mut ended = Vec::new();
    for id in ["stays", "moves"] {
        let mut run = Value::Null;
        for _ in 0..800 {
            run = run_of(id).await;
            if ["completed", "failed"].contains(&run["status"].as_str().unwrap_or("")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        ended.push(run);
    }
    // What the second try read was the same: the job ends as any does.
    assert_eq!(ended[0]["status"], "completed", "{}", ended[0]);
    assert_eq!((bed.times("first-stays"), bed.times("last-stays")), (1, 1));
    // The job had changed it: it fails and says so, instead of ending well with nothing sent.
    assert_eq!(ended[1]["status"], "failed", "{}", ended[1]);
    let error = ended[1]["error_text"].as_str().unwrap();
    assert!(error.contains("[output_not_kept]"), "{error}");
    assert_eq!((bed.times("first-moves"), bed.times("last-moves")), (1, 0));
    // Its run ends first, and then the worker puts the job among the dead letters.
    let dead = async || {
        let sql = "SELECT COUNT(*) AS n FROM blok_dispatch_dead";
        bed.kept.db.count(sql, vec![]).await
    };
    for _ in 0..200 {
        if dead().await > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(dead().await, 1);

    let held = post(&replica.base, "/holds", &[], json!({ "ref": "doc6" })).await;
    assert_eq!(held.status, 202, "{held:?}");
    let run_id = held.body["runId"].as_str().unwrap().to_owned();
    let out = Command::new(resilience_common::blokctl_bin())
        .current_dir(&bed.dir)
        .args(["cancel", &run_id, "--reason", "enough"])
        .args(["--db", &bed.kept.dsn])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    for _ in 0..200 {
        if bed.kept.run("workflows/holds@1").await["status"] == "cancelled" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let run = bed.kept.run("workflows/holds@1").await;
    assert_eq!(run["status"], "cancelled", "{run}");
    assert_eq!((bed.times("hold"), bed.times("free")), (1, 1));
}

/// SIGKILL while a step works, then the server again on the same database.
#[allow(clippy::cognitive_complexity)]
async fn killed_in_the_middle(bed: &Bed, mut replica: Replica) {
    std::fs::write(bed.dir.join("sent.log"), "").unwrap();
    let asked = |path: &'static str, body: Value| {
        let base = replica.base.clone();
        tokio::spawn(async move { post(&base, path, &[], body).await })
    };
    let all = [
        asked("/halved", json!({ "text": "MARKHALF", "ms": 60_000 })),
        asked("/steps", json!({ "ref": "doc8", "ms": 4_000 })),
        asked("/lost", json!({ "ref": "doc9", "ms": 4_000 })),
    ];
    for _ in 0..500 {
        if bed.times("slow") == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(bed.times("slow"), 3, "{:?}", bed.sent());
    replica.kill9();
    for one in all {
        assert_eq!(one.await.unwrap().status, 0, "the server was gone");
    }
    let replica = bed.start().await;

    // No request, no second try: what it did stays done once, and the run says why it ended.
    let halved = bed.ended("workflows/halved@1").await;
    assert_eq!(halved["status"], "failed", "{halved}");
    let error = halved["error_text"].as_str().unwrap();
    assert!(error.contains("[input_not_kept]"), "{error}");
    // Its request is a reference: it goes on, asks for the content again and ends.
    let steps = bed.ended("workflows/steps@1").await;
    assert_eq!(steps["status"], "completed", "{steps}");
    // It needs what only the process that died had.
    let lost = bed.ended("workflows/lost@1").await;
    assert_eq!(lost["status"], "failed", "{lost}");
    let error = lost["error_text"].as_str().unwrap();
    assert!(error.contains("[output_not_kept]"), "{error}");

    // The step that worked at the kill is started again in the two runs that went on.
    for (id, count) in [
        ("first", 1),
        ("steps", 1),
        ("inner", 1),
        ("made", 1),
        ("last", 1),
        ("slow", 5),
        ("needs", 0),
    ] {
        assert_eq!(bed.times(id), count, "{id}: {:?}", bed.sent());
    }
    let places = bed.places(&replica).await;
    let found = holding(
        &places,
        &["MARKHALF", "FETCHED-DOC6", "FETCHED-DOC8", "FETCHED-DOC9"],
    );
    assert!(found.is_empty(), "{}", found.join("\n"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn content_that_is_never_stored_is_nowhere_on_sqlite() {
    scenario("never-store", 3271, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn content_that_is_never_stored_is_nowhere_on_postgres() {
    scenario("never-store-pg", 3273, true).await;
}
