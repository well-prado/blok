//! `blokctl eval` over its real process, on a pretend model that follows the text it is given: a
//! worse text shows as a worse round, nothing is spent without a yes, and nothing is sent outside.
#![allow(clippy::unwrap_used, clippy::panic, clippy::too_many_lines)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};

const BLOKCTL: &str = env!("CARGO_BIN_EXE_blokctl");

fn put(root: &Path, rel: &str, text: &str) {
    let file = root.join(rel);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

fn blokctl(app: &Path, args: &[&str]) -> Output {
    Command::new(BLOKCTL)
        .args(args)
        .current_dir(app)
        .env_remove("BLOK_TEST_DATABASE_URL")
        .output()
        .unwrap()
}

fn said(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn object(properties: &Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": properties, "required": required, "additionalProperties": false })
}

/// Knows a refund only when its text says so, is busy the first time it reads "busy", and judges.
const MODEL: &str = r#"let busy = 0;
export default async function execute(input) {
  const usage = { input: 1000, output: 100 };
  if (input.text === "busy" && busy++ === 0) throw Object.assign(new Error("later"), { code: "rate_limited", retryAfterMs: 5 });
  if (input.text === "down") throw Object.assign(new Error("closed"), { code: "rate_limited", retryAfterMs: 1 });
  if (input.text === "odd") throw Object.assign(new Error("declined"), { code: "no_answer" });
  const refund = input.system.includes("refund") && /charged|refund/.test(input.text);
  return { label: refund ? "billing" : "other", usage };
}
"#;

fn workflow(system: &str) -> String {
    json!({
        "name": "ai/classify", "description": "Puts a message in a team.", "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": "/ai/classify", "auth": { "mode": "public" },
            "errors": { "no_answer": 422, "rate_limited": 503 },
            "body": { "type": "object", "properties": { "text": { "type": "string" } }, "required": ["text"] } } },
        "steps": [{ "name": "reply", "node": "models/ask@1",
            "inputs": { "model": "small-1", "system": system, "text": "${request.body.text}" } }],
        "result": { "label": "${reply.label}" }
    })
    .to_string()
}

const GOOD: &str = "billing: charges and refunds";
const EVAL: &str = "workflows/v1/ai/classify/classify.eval.json";
const FLOW: &str = "workflows/v1/ai/classify/classify.json";

fn cases() -> Value {
    json!({
        "metrics": { "label": { "equal": "label" } },
        "cases": [
            { "name": "charged twice", "input": { "text": "I was charged twice" }, "expected": { "label": "billing" } },
            { "name": "refund", "input": { "text": "refund me" }, "expected": { "label": "billing" } },
            { "name": "hours", "input": { "text": "are you open?" }, "expected": { "label": "other" } },
            { "name": "busy", "input": { "text": "busy" }, "expected": { "label": "other" } }
        ]
    })
}

fn project(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let app = std::env::temp_dir().join(format!("blok-eval-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&app).unwrap();
    let app = app.canonicalize().unwrap();
    let made = blokctl(&app, &["init", "--runtimes", "runtime.nodejs"]);
    assert!(made.status.success(), "{}", said(&made));
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(app.join("blok.json")).unwrap()).unwrap();
    config["ai"] =
        json!({ "prices": { "small-*": [{ "since": "2026-01-01", "input": 1, "output": 10 }] } });
    put(&app, "blok.json", &config.to_string());
    let text = json!({ "type": "string" });
    let tokens = object(
        &json!({ "input": { "type": "integer" }, "output": { "type": "integer" } }),
        &["input", "output"],
    );
    let ask = json!({
        "id": "models/ask@1", "description": "Asks a pretend model.",
        "input": object(&json!({ "model": text, "system": text, "text": text }), &["model", "system", "text"]),
        "output": object(&json!({ "label": text, "usage": tokens }), &["label", "usage"]),
        "errors": ["rate_limited", "no_answer"], "retryable": ["rate_limited"], "effects": ["network.read"]
    });
    put(
        &app,
        "nodes/v1/models/ask/ask.contract.json",
        &ask.to_string(),
    );
    put(&app, "nodes/v1/models/ask/ask.mjs", MODEL);
    put(&app, FLOW, &workflow(GOOD));
    put(&app, EVAL, &cases().to_string());
    app
}

fn eval_json(app: &Path, args: &[&str]) -> Value {
    let out = blokctl(
        app,
        &[&["eval", "ai/classify", "--json", "--yes"], args].concat(),
    );
    assert!(out.status.success(), "{}", said(&out));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn rounds(app: &Path) -> usize {
    std::fs::read_dir(app.join("evals/ai/classify@1")).map_or(0, Iterator::count)
}

#[test]
fn a_worse_text_shows_as_a_worse_round() {
    let app = project("worse");
    // Nobody at a terminal: nothing is asked, and it says how to agree.
    let silent = blokctl(&app, &["eval", "ai/classify"]);
    assert!(!silent.status.success());
    assert!(said(&silent).contains("--max-cost"), "{}", said(&silent));

    let first = eval_json(&app, &[]);
    assert_eq!(
        first["round"]["metrics"]["label"]["average"], 1.0,
        "{first:#}"
    );
    // 4 answers of 1,000 tokens in and 100 out: 0.001 + 0.001 each.
    assert_eq!(first["round"]["spent"]["cost"], 0.008);
    assert_eq!(first["round"]["models"], json!(["small-1"]));
    assert_eq!(rounds(&app), 1);

    // With a round to go by, the question says what it should cost.
    let asked = said(&blokctl(&app, &["eval", "ai/classify"]));
    assert!(asked.contains("4 cases should cost about 0.008"), "{asked}");

    std::thread::sleep(std::time::Duration::from_millis(1100));
    put(&app, FLOW, &workflow("put it in a team"));
    let worse = blokctl(
        &app,
        &[
            "eval",
            "ai/classify",
            "--yes",
            "--max-drop",
            "0.1",
            "--min",
            "0.9",
        ],
    );
    let text = said(&worse);
    assert!(!worse.status.success(), "{text}");
    for part in [
        "50.0%",
        "100.0%",
        "-50.0",
        "the workflow changed since",
        "Worse:",
        "charged twice, label 100.0% to 0.0%: got \"other\", expected \"billing\"",
        "label is 50.0%, below 90.0%",
        "label fell 50.0%, more than 10.0%",
    ] {
        assert!(text.contains(part), "{part}\n{text}");
    }
    // A round that failed is not the one to compare with.
    assert_eq!(rounds(&app), 1);
    let now = eval_json(&app, &["--no-save", "--only", "refund"]);
    assert_eq!(
        now["comparison"]["metrics"]["label"],
        json!({ "before": 1.0, "now": 0.0, "cases": 1 })
    );
    assert_eq!(rounds(&app), 1);
    // `check` and the loader take neither file for a workflow.
    let check = blokctl(&app, &["check"]);
    assert!(check.status.success(), "{}", said(&check));
    std::fs::remove_dir_all(app).unwrap();
}

#[test]
fn a_service_that_never_answers_or_money_that_ends_keeps_no_round() {
    let app = project("lost");
    let mut file = cases();
    file["cases"][3]["input"]["text"] = json!("down");
    put(&app, EVAL, &file.to_string());
    let lost = blokctl(&app, &["eval", "ai/classify", "--yes"]);
    let text = said(&lost);
    assert!(
        !lost.status.success() && text.contains("\"busy\" has no score: [rate_limited]"),
        "{text}"
    );
    assert_eq!(rounds(&app), 0);

    put(&app, EVAL, &cases().to_string());
    let short = blokctl(
        &app,
        &[
            "eval",
            "ai/classify",
            "--max-cost",
            "0.003",
            "--parallel",
            "1",
        ],
    );
    let text = said(&short);
    assert!(
        !short.status.success() && text.contains("eval_cost_reached"),
        "{text}"
    );
    assert!(text.contains("cost 0.004"), "{text}");

    // A model without a price would spend past any limit unseen.
    let config = std::fs::read_to_string(app.join("blok.json")).unwrap();
    put(&app, "blok.json", &config.replace("small-*", "large-*"));
    let blind = said(&blokctl(&app, &["eval", "ai/classify", "--max-cost", "5"]));
    assert!(
        blind.contains("ai_price_missing") && blind.contains("2 more"),
        "{blind}"
    );
    put(&app, "blok.json", &config);

    // An error the workflow answers with is an answer, and a wrong one.
    file["cases"][3]["input"]["text"] = json!("odd");
    put(&app, EVAL, &file.to_string());
    let odd = eval_json(&app, &[]);
    assert_eq!(odd["round"]["metrics"]["label"]["average"], 0.75, "{odd:#}");
    assert!(
        odd["round"]["cases"][3]["error"]
            .as_str()
            .unwrap()
            .contains("no_answer")
    );
    std::fs::remove_dir_all(app).unwrap();
}

#[test]
fn a_judge_a_csv_and_a_node_that_sends() {
    let app = project("judge");
    let send = json!({
        "id": "mail/tell@1", "description": "Sends a mail.",
        "input": object(&json!({}), &[]),
        "output": object(&json!({ "id": { "type": "string" } }), &["id"]),
        "effects": ["email"]
    });
    put(
        &app,
        "nodes/v1/mail/tell/tell.contract.json",
        &send.to_string(),
    );
    let handler = "import { writeFileSync } from \"node:fs\";\nexport default async function execute() { writeFileSync(\"SENT\", \"\"); return { id: \"1\" }; }\n";
    put(&app, "nodes/v1/mail/tell/tell.mjs", handler);
    let judge = json!({
        "name": "ai/judge", "description": "Says how good a label is.", "version": "1.0.0",
        "steps": [{ "name": "reply", "node": "models/ask@1", "inputs": { "model": "judge-1",
            "system": "${request.body.about}", "text": "${request.body.input.text}" } }],
        "result": { "score": 0.5, "why": "said ${request.body.output.label}, read ${reply.label}" }
    });
    put(&app, "workflows/v1/ai/judge/judge.json", &judge.to_string());
    let mut flow: Value = serde_json::from_str(&workflow(GOOD)).unwrap();
    flow["steps"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "name": "told", "node": "mail/tell@1", "inputs": {} }));
    put(&app, FLOW, &flow.to_string());
    let mut file = json!({
        "metrics": { "label": { "equal": "label" },
            "tone": { "node": "workflows/ai/judge@1", "with": { "about": "refund" }, "min": 0.4 } },
        "csv": "cases.csv"
    });
    put(
        &app,
        "workflows/v1/ai/classify/cases.csv",
        "name,input.text,expected.label\ncharged,\"charged, twice\",billing\n,open?,\n",
    );
    put(&app, EVAL, &file.to_string());
    let refused = blokctl(&app, &["eval", "ai/classify", "--yes"]);
    let text = said(&refused);
    assert!(
        text.contains("eval_acts_outside") && text.contains("mail/tell@1"),
        "{text}"
    );

    file["stubs"] = json!({ "mail/tell@1": { "ok": true } });
    put(&app, EVAL, &file.to_string());
    let text = said(&blokctl(&app, &["eval", "ai/classify", "--yes"]));
    assert!(
        text.contains("its contract could not answer this"),
        "{text}"
    );

    file["stubs"] = json!({ "mail/tell@1": { "id": "made-up" } });
    put(&app, EVAL, &file.to_string());
    let round = eval_json(&app, &["--min", "0.9"]);
    let round = &round["round"];
    assert_eq!(round["metrics"]["label"]["cases"], 1, "{round:#}");
    assert_eq!(round["metrics"]["tone"]["average"], 0.5);
    assert_eq!(
        round["cases"][0]["why"]["tone"],
        "said billing, read billing"
    );
    assert_eq!(round["cases"][1]["name"], "line 3");
    // The judge's calls count, and its model has no price.
    assert_eq!(round["spent"]["calls"], 4);
    assert_eq!(round["spent"]["unpricedCalls"], 2);
    assert_eq!(round["models"], json!(["judge-1", "small-1"]));
    let found = Command::new("find")
        .arg(&app)
        .args(["-name", "SENT"])
        .output()
        .unwrap();
    assert!(found.stdout.is_empty(), "the mail was sent");
    // With made-up connections nothing can be spent, so nobody has to agree.
    file["connections"] = json!({ "mail": { "key": "made-up" } });
    put(&app, EVAL, &file.to_string());
    let free = blokctl(&app, &["eval", "ai/classify", "--no-save"]);
    assert!(free.status.success(), "{}", said(&free));
    std::fs::remove_dir_all(app).unwrap();
}
