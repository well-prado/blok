//! `blokctl check --json` and Studio's check of a draft (BLOK-443), on a project of 100 workflows:
//! each problem says its code, place and what to do, and a draft is checked while the app runs.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const PORT: u16 = 3199;
const WORKFLOWS: usize = 100;

struct App {
    child: Option<Child>,
    root: PathBuf,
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

fn file(index: usize) -> String {
    format!("workflows/v1/shop/w{index}/w{index}.json")
}

/// A route of ten steps, each reading the one before; every tenth workflow calls the one before it.
fn workflow(index: usize) -> Value {
    let mut steps: Vec<Value> = (0..10)
        .map(|n| {
            let read = match n {
                0 => "${request.body.name}".to_owned(),
                _ => format!("${{s{}.text}}", n - 1),
            };
            json!({ "name": format!("s{n}"), "node": "data/map@1", "inputs": { "text": read } })
        })
        .collect();
    if index % 10 == 9 {
        let before = format!("workflows/shop/w{}@1", index - 1);
        steps.push(json!({ "name": "call", "node": before, "inputs": { "name": "${s0.text}" } }));
    }
    json!({
        "name": format!("shop/w{index}"), "version": "1.0.0", "description": "Passes a name on.",
        "trigger": { "http": { "method": "POST", "path": format!("/w{index}") } },
        "steps": steps, "result": { "text": "${s9.text}" }
    })
}

fn write(root: &Path, file: &str, value: &Value) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
}

/// The report, and whether the command said the project is fine.
fn check(root: &Path) -> (Value, bool) {
    let mut command = Command::new(BIN);
    let out = command.current_dir(root).args(["check", "--json"]).output();
    let out = out.unwrap();
    let said = if out.status.success() {
        out.stdout
    } else {
        out.stderr
    };
    let said = String::from_utf8(said).unwrap();
    let from = said
        .find('{')
        .unwrap_or_else(|| panic!("no JSON in {said}"));
    let to = said.rfind('}').unwrap();
    let report = serde_json::from_str(&said[from..=to]).unwrap();
    (report, out.status.success())
}

fn only(report: &Value) -> &Value {
    let problems = report["problems"].as_array().unwrap();
    assert_eq!(problems.len(), 1, "{report:#}");
    &problems[0]
}

fn project(name: &str) -> App {
    let nanos = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
    let root = std::env::temp_dir().join(format!("blok-check-{name}-{nanos}"));
    std::fs::create_dir_all(&root).unwrap();
    let config = json!({ "name": "shop", "version": "1.0.0", "runtimes": {} });
    write(&root, "blok.json", &config);
    for index in 0..WORKFLOWS {
        write(&root, &file(index), &workflow(index));
    }
    App { child: None, root }
}

#[test]
fn the_report_says_where_each_problem_is() {
    let app = project("json");
    let (report, passed) = check(&app.root);
    assert!(passed && report["ok"] == true, "{report:#}");
    assert_eq!(report["workflows"], WORKFLOWS);
    assert_eq!(report["problems"], json!([]));

    let mut broken = workflow(3);
    broken["steps"][4]["inputs"]["text"] = json!("${s3.txet}");
    write(&app.root, &file(3), &broken);
    let (report, passed) = check(&app.root);
    assert!(!passed && report["ok"] == false);
    let problem = only(&report);
    let place = [
        "code", "severity", "workflow", "at", "step", "field", "file",
    ];
    assert_eq!(
        place.map(|key| problem[key].as_str().unwrap()),
        [
            "unknown-reference",
            "error",
            "workflows/shop/w3@1",
            "/steps/4",
            "s4",
            "inputs.text",
            &file(3)
        ]
    );
    let text = std::fs::read_to_string(app.root.join(file(3))).unwrap();
    let line = 1 + text.lines().position(|l| l.contains("txet")).unwrap() as u64;
    let lines = &problem["lines"];
    assert!(lines["first"].as_u64().unwrap() <= line && line <= lines["last"].as_u64().unwrap());
    assert_eq!(problem["suggestion"], "It has: text.");

    // A file that does not read is a problem too, with its name.
    std::fs::write(app.root.join(file(3)), "{").unwrap();
    let (report, _) = check(&app.root);
    assert_eq!(only(&report)["code"], "unreadable-file");
    assert_eq!(only(&report)["file"], file(3));
}

async fn draft(file: &str, value: &Value) -> Value {
    let url = format!("http://127.0.0.1:{PORT}/__blok/api/v1/check");
    let ask = json!({ "file": file, "text": serde_json::to_string_pretty(value).unwrap() });
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(answer) = reqwest::Client::new().post(&url).json(&ask).send().await {
            return answer.json().await.unwrap();
        }
        assert!(Instant::now() < deadline, "blokctl dev never answered");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn a_draft_is_checked_while_the_app_runs() {
    let mut app = project("draft");
    let child = Command::new(BIN)
        .current_dir(&app.root)
        .args(["dev", "--port", &PORT.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    app.child = Some(child.unwrap());
    let same = draft(&file(8), &workflow(8)).await;
    assert_eq!(
        same,
        json!({ "ok": true, "workflow": "workflows/shop/w8@1", "problems": [] })
    );

    // A tag no run would keep is only a warning.
    let mut tagged = workflow(8);
    tagged["tags"] = json!({ "card": "${request.body.cardNumber}" });
    let said = draft(&file(8), &tagged).await;
    assert_eq!(said["ok"], true, "{said:#}");
    let tag = [
        &said["problems"][0]["code"],
        &said["problems"][0]["severity"],
        &said["problems"][0]["field"],
    ];
    assert_eq!(tag, ["hidden-tag", "warning", "tags.card"], "{said:#}");

    // A problem of the draft, at its place.
    let mut wrong = workflow(8);
    wrong["steps"][2]["node"] = json!("data/mpa@1");
    let said = draft(&file(8), &wrong).await;
    assert_eq!(said["problems"][0]["code"], "unknown-node", "{said:#}");
    assert_eq!(said["problems"][0]["at"], "/steps/2");

    // One it makes in the workflow that calls it.
    let mut asks = workflow(8);
    let slug = json!({ "name": "slug", "node": "text/slug@1",
        "inputs": { "text": "${request.query.page}" } });
    asks["steps"].as_array_mut().unwrap().push(slug);
    let said = draft(&file(8), &asks).await;
    let caller = only(&said);
    assert_eq!(caller["workflow"], "workflows/shop/w9@1", "{said:#}");
    assert_eq!(
        (&caller["at"], &caller["step"]),
        (&json!("/steps/10"), &json!("call"))
    );
    assert_eq!(caller["file"], file(9));

    // A new file, one that takes a route, one that does not read, and one outside workflows/.
    let mut new = workflow(8);
    new["trigger"]["http"]["path"] = json!("/new");
    let at = "workflows/v1/shop/new/new.json";
    assert_eq!(draft(at, &new).await["ok"], true);
    let taken = draft(at, &workflow(8)).await;
    assert_eq!(only(&taken)["code"], "already-taken");
    assert_eq!(
        only(&draft(at, &json!([])).await)["code"],
        "unreadable-file"
    );
    let outside = draft("../other.json", &new).await;
    assert_eq!(only(&outside)["code"], "unreadable-file");
    assert!(!app.root.join(at).exists(), "a draft is not written");

    let mut took = Vec::new();
    for _ in 0..20 {
        let start = Instant::now();
        draft(&file(8), &asks).await;
        took.push(start.elapsed());
    }
    took.sort();
    println!(
        "a draft among {WORKFLOWS} workflows: median {:?}, worst {:?}",
        took[10], took[19]
    );
    assert!(took[10] < Duration::from_secs(1), "{took:?}");
}
