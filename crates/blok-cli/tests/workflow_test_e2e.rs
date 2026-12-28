//! `blokctl test` runs a workflow's `<name>.test.json` through the app's own router (auth, body
//! schema, status map) on a fresh database, and `--junit` writes the report for CI (BLOK-12/14).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-wf-test-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn cli(dir: &Path, args: &[&str]) -> Result<String, blok_domain::BlokError> {
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(
        Cli::parse_from(full),
        dir,
        &FakeBinaryProbe::new(HostOs::Linux),
    )
    .await
}

const CREATE_TEST: &str = r#"{
  "cases": [
    { "name": "anonymous is refused", "request": { "body": { "title": "a" } }, "expect": { "status": 401 } },
    { "name": "the body schema refuses a number", "request": { "auth": "alice", "body": { "title": 7 } }, "expect": { "status": 422 } },
    {
      "name": "creates the caller's note",
      "request": { "auth": "alice", "body": { "title": "hello" } },
      "expect": {
        "status": 201,
        "body": { "title": "hello" },
        "sql": [{ "sql": "SELECT owner, title FROM notes", "rows": [{ "owner": "alice", "title": "hello" }] }]
      }
    }
  ]
}"#;

const GET_TEST: &str = r#"{
  "setup": [{ "sql": "INSERT INTO notes (id, owner, title) VALUES ('n1', 'alice', 'mine')" }],
  "cases": [
    { "name": "reads it", "request": { "auth": "alice", "path": "/notes/n1" }, "expect": { "status": 200, "body": { "title": "mine" } } },
    { "name": "another user gets 404", "request": { "auth": "bob", "path": "/notes/n1" }, "expect": { "status": 404 } },
    { "name": "a wrong expectation fails", "request": { "auth": "alice", "path": "/notes/n1" }, "expect": { "status": 418 } }
  ]
}"#;

#[tokio::test]
async fn workflow_tests_go_through_the_router_and_report_junit() {
    let root = fresh_dir("notes");
    cli(&root, &["new", "app", "--blueprint", "api"])
        .await
        .unwrap();
    let app = root.join("app");
    let notes = app.join("workflows/v1/notes");
    std::fs::write(notes.join("create/create.test.json"), CREATE_TEST).unwrap();
    // The project still checks with the test files beside the workflows.
    cli(&app, &["check"]).await.unwrap();
    let out = cli(&app, &["test", "notes/create"]).await.unwrap();
    assert!(out.contains("3 passed, 0 failed"), "{out}");

    std::fs::write(notes.join("get/get.test.json"), GET_TEST).unwrap();
    let junit = app.join("out/junit.xml");
    let err = cli(
        &app,
        &["test", "notes/", "--junit", junit.to_str().unwrap()],
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "node_tests_failed");
    assert!(
        err.message.contains("expected status 418"),
        "{}",
        err.message
    );
    assert!(
        err.message.contains("5 passed, 1 failed"),
        "{}",
        err.message
    );
    let xml = std::fs::read_to_string(junit).unwrap();
    assert!(xml.contains("tests=\"6\" failures=\"1\""), "{xml}");
    assert!(
        xml.contains("<failure message=\"expected status 418\">"),
        "{xml}"
    );
}

/// BLOK-505: a test file that names a workflow that does not exist, or one with no route, says
/// what is right, in `test` and in `check`.
#[tokio::test]
async fn a_test_of_the_wrong_workflow_says_the_right_one() {
    let root = fresh_dir("wrong-workflow");
    cli(&root, &["new", "app", "--blueprint", "api"])
        .await
        .unwrap();
    let app = root.join("app");
    let file = app.join("workflows/v1/notes/create/create.test.json");
    let case = |workflow: &str, cases: &str| {
        let text = format!(r#"{{ "workflow": "{workflow}", "cases": [{cases}] }}"#);
        std::fs::write(&file, text).unwrap();
    };
    let one = r#"{ "name": "asks", "expect": { "status": 401 } }"#;
    case("notes/create", one);
    for command in [&["check"][..], &["test", "notes/create"]] {
        let err = cli(&app, command).await.unwrap_err().message;
        assert!(err.contains("\"notes/create\" is no workflow"), "{err}");
        assert!(err.contains("\"workflows/notes/create@1\""), "{err}");
        assert!(err.contains("no \"workflow\" key"), "{err}");
    }
    let json = cli(&app, &["check", "--json"]).await.unwrap_err().message;
    assert!(json.contains("bad-test"), "{json}");

    // A workflow with no route: its file may only lend its setup to `--faults`.
    let quiet = app.join("workflows/v1/quiet");
    std::fs::create_dir_all(&quiet).unwrap();
    std::fs::write(
        quiet.join("quiet.json"),
        r#"{ "name": "quiet", "version": "1.0.0", "description": "Says nothing.",
            "steps": [{ "name": "said", "node": "data/map@1", "inputs": {} }] }"#,
    )
    .unwrap();
    case("workflows/quiet@1", one);
    let err = cli(&app, &["check"]).await.unwrap_err().message;
    assert!(
        err.contains("workflows/quiet@1 has no http trigger"),
        "{err}"
    );
    assert!(err.contains("--faults workflows/quiet@1"), "{err}");
    case("workflows/quiet@1", "");
    cli(&app, &["check"]).await.unwrap();
}

/// `blokctl test --faults` (CLOUD-37) runs a blueprint route under every fault of the kit on its
/// real nodes: a crash around its insert, the insert delivered twice, a lost lease, a failure, and the run stopped.
#[tokio::test]
async fn faults_run_a_route_under_every_fault_of_the_kit() {
    let root = fresh_dir("faults");
    cli(&root, &["new", "app", "--blueprint", "api"])
        .await
        .unwrap();
    let app = root.join("app");
    let args = [
        "test",
        "--faults",
        "workflows/notes/create@1",
        "--input",
        r#"{"body":{"title":"x"}}"#,
        "--auth",
        "alice",
    ];
    let out = cli(&app, &args).await.unwrap();
    assert!(out.contains("clean run completed"), "{out}");
    assert!(out.contains("6 fault plans, 0 broken"), "{out}");
    assert!(
        out.contains("ok   crash after step #1 -> completed"),
        "{out}"
    );

    let mut as_json = args.to_vec();
    as_json.push("--json");
    let report: serde_json::Value =
        serde_json::from_str(&cli(&app, &as_json).await.unwrap()).unwrap();
    assert_eq!(report["steps"], 1);
    assert_eq!(report["outcomes"].as_array().unwrap().len(), 6);

    // Without a caller the route's own step fails: the command fails, says why and runs no plan.
    let refused = cli(&app, &args[..5]).await.unwrap_err();
    assert_eq!(refused.code, "fault_tests_failed");
    let anonymous = refused.message;
    assert!(anonymous.contains("clean run failed"), "{anonymous}");
    assert!(anonymous.contains("clean run error:"), "{anonymous}");
    assert!(anonymous.contains("no plan ran"), "{anonymous}");
    assert!(!anonymous.contains("ok   "), "{anonymous}");
}

/// BLOK-265: `--faults` lends the workflow the connections and setup of its own test file; without
/// them the clean run fails, and so does the command.
#[tokio::test]
async fn faults_use_the_connections_and_setup_of_the_workflow_test() {
    let root = fresh_dir("faults-connections");
    cli(&root, &["init", "app"]).await.unwrap();
    let app = root.join("app");
    let write = |path: &str, text: &str| {
        let file = app.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write(
        "migrations/0001_sent.sql",
        "CREATE TABLE sent (id TEXT PRIMARY KEY, region TEXT NOT NULL);\nCREATE TABLE places (region TEXT NOT NULL);\n",
    );
    write(
        "nodes/v1/send/send.contract.json",
        r#"{
  "id": "mail/send@1",
  "description": "Writes a line with the region of its connection.",
  "input": { "type": "object", "properties": {}, "additionalProperties": false },
  "output": { "type": "object", "properties": { "region": { "type": "string" } }, "required": ["region"], "additionalProperties": false },
  "errors": [],
  "effects": ["db"],
  "connections": { "mailer": { "provider": "mailer" } }
}"#,
    );
    write(
        "nodes/v1/send/send.mjs",
        r#"export default async function execute(_input, ctx) {
  const { region } = ctx.connections.mailer;
  const { rows } = await ctx.sql("SELECT region FROM places WHERE region = $1", [region]);
  await ctx.sql("INSERT INTO sent (id, region) VALUES ($1, $2)", [ctx.stepKey, rows[0].region]);
  return { region: rows[0].region };
}
"#,
    );
    write(
        "workflows/v1/send/send.json",
        r#"{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "Send",
  "description": "Sends one message.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/send" } },
  "steps": [
    { "name": "sent", "node": "mail/send@1", "connect": { "mailer": "mailer" }, "inputs": {} },
    { "name": "again", "node": "mail/send@1", "connect": { "mailer": "mailer" }, "inputs": {} }
  ],
  "result": "${sent}"
}"#,
    );
    let args = ["test", "--faults", "workflows/send@1"];
    let without = cli(&app, &args).await.unwrap_err();
    assert_eq!(without.code, "fault_tests_failed", "{without}");
    assert!(without.message.contains("missing_connection"), "{without}");
    assert!(without.message.contains("no plan ran"), "{without}");

    write(
        "workflows/v1/send/send.test.json",
        r#"{
  "connections": { "mailer": { "region": "south" } },
  "setup": [{ "sql": "INSERT INTO places (region) VALUES ('south')" }],
  "cases": [{ "name": "sends", "expect": { "status": 200, "body": { "region": "south" } } }]
}"#,
    );
    let with = cli(&app, &args).await.unwrap();
    assert!(with.contains("clean run completed, 2 steps"), "{with}");
    assert!(with.contains("0 broken"), "{with}");
}

/// BLOK-739: a step takes the absence of its connection as an answer, also from a workflow it runs;
/// `check` still refuses the code on a step that has no connection.
#[tokio::test]
async fn a_step_catches_a_connection_that_is_not_there() {
    let root = fresh_dir("catch-missing-connection");
    cli(&root, &["init", "app"]).await.unwrap();
    let app = root.join("app");
    let write = |path: &str, text: &str| {
        let file = app.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write(
        "nodes/v1/key/key.contract.json",
        r#"{
  "id": "push/key@1",
  "description": "Answers the public key of its connection.",
  "input": { "type": "object", "properties": {}, "additionalProperties": false },
  "output": { "type": "object", "properties": { "key": { "type": "string" } }, "required": ["key"], "additionalProperties": false },
  "errors": [],
  "effects": [],
  "connections": { "push": { "provider": "push" } }
}"#,
    );
    write(
        "nodes/v1/key/key.mjs",
        "export default async (_input, ctx) => ({ key: ctx.connections.push.publicKey });\n",
    );
    let workflow = |name: &str, trigger: &str, step: &str| {
        let text = format!(
            r#"{{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "{name}", "description": "Says whether push is on.", "version": "1.0.0", {trigger}
  "steps": [{{ "name": "key", {step}, "inputs": {{}} }}],
  "result": {{ "key": "${{key.key}}" }}
}}"#
        );
        write(&format!("workflows/v1/{name}/{name}.json"), &text);
        let cases = r#"{ "cases": [{ "name": "off", "expect": { "status": 200 } }] }"#;
        if !trigger.is_empty() {
            write(&format!("workflows/v1/{name}/{name}.test.json"), cases);
        }
    };
    let get = |path: &str| {
        format!(r#""trigger": {{ "http": {{ "method": "GET", "path": "/{path}" }} }},"#)
    };
    let off = r#""catch": { "as": "off", "codes": ["missing_connection"] }"#;
    let bound = r#""node": "push/key@1", "connect": { "push": "push" }"#;
    workflow("inner", "", bound);
    workflow("direct", &get("direct"), &format!("{bound}, {off}"));
    let through = format!(r#""node": "workflows/inner@1", {off}"#);
    workflow("nested", &get("nested"), &through);
    let checked = cli(&app, &["check"]).await.unwrap();
    assert!(!checked.contains("missing_connection"), "{checked}");
    let ran = cli(&app, &["test"]).await.unwrap();
    assert!(ran.contains("direct") && ran.contains("nested"), "{ran}");

    workflow(
        "never",
        &get("never"),
        &format!(r#""node": "id/uuid@1", {off}"#),
    );
    let refused = cli(&app, &["check"]).await.unwrap_err();
    assert!(
        refused.message.contains("which it never fails with"),
        "{refused}"
    );
}

/// BLOK-652: each run starts on a fresh database, so an id of the input is never taken.
#[tokio::test]
async fn faults_start_each_run_on_a_fresh_database() {
    let root = fresh_dir("faults-fresh");
    cli(&root, &["init", "app"]).await.unwrap();
    let app = root.join("app");
    let write = |path: &str, text: &str| {
        let file = app.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write(
        "migrations/0001_sent.sql",
        "CREATE TABLE sent (id TEXT PRIMARY KEY, region TEXT NOT NULL);\n",
    );
    write(
        "queries/keep.sql",
        "INSERT INTO sent (id, region) VALUES (:id, 'north');\n",
    );
    write(
        "workflows/v1/keep/keep.json",
        r#"{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "Keep",
  "description": "Keeps one message under the id it came with.",
  "version": "1.0.0",
  "input": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] },
  "steps": [{ "name": "kept", "node": "db/write@1",
    "inputs": { "query": "keep", "params": { "id": "${request.body.id}" } } }]
}"#,
    );
    let args = [
        "test",
        "--faults",
        "workflows/keep@1",
        "--input",
        r#"{"body":{"id":"m1"}}"#,
    ];
    let kept = cli(&app, &args).await.unwrap();
    assert!(kept.contains("6 fault plans, 0 broken"), "{kept}");
}

/// BLOK-709: a `transaction` block that dies runs again whole, and what it wrote the first time was
/// rolled back: no step of it ran twice, though its inserts would refuse a second copy.
#[tokio::test]
async fn faults_know_that_a_block_is_one_commit() {
    let root = fresh_dir("faults-block");
    cli(&root, &["init", "app"]).await.unwrap();
    let app = root.join("app");
    let write = |path: &str, text: &str| {
        let file = app.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write(
        "migrations/0001_orders.sql",
        "CREATE TABLE orders (id TEXT PRIMARY KEY);\nCREATE TABLE lines (id TEXT PRIMARY KEY);\n",
    );
    write(
        "queries/order.sql",
        "INSERT INTO orders (id) VALUES (:id);\n",
    );
    write("queries/line.sql", "INSERT INTO lines (id) VALUES (:id);\n");
    write(
        "workflows/v1/place/place.json",
        r#"{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "Place",
  "description": "Keeps an order and its line together.",
  "version": "1.0.0",
  "input": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"] },
  "steps": [
    { "transaction": "placed", "steps": [
      { "name": "order", "node": "db/write@1", "inputs": { "query": "order", "params": { "id": "${request.body.id}" } } },
      { "name": "line", "node": "db/write@1", "inputs": { "query": "line", "params": { "id": "${request.body.id}" } } }
    ] },
    { "name": "after", "node": "db/write@1", "inputs": { "query": "line", "params": { "id": "after" } } }
  ]
}"#,
    );
    let args = [
        "test",
        "--faults",
        "workflows/place@1",
        "--input",
        r#"{"body":{"id":"o1"}}"#,
    ];
    let placed = cli(&app, &args).await.unwrap();
    assert!(placed.contains("18 fault plans, 0 broken"), "{placed}");
}

/// BLOK-412: the `"http"` answers of a workflow's test file reach the nodes of its route, under
/// `blokctl test` and under `--faults`.
#[tokio::test]
async fn a_workflow_test_serves_its_own_outside_service() {
    let root = fresh_dir("fake-http");
    cli(&root, &["init", "app"]).await.unwrap();
    let app = root.join("app");
    let write = |path: &str, text: &str| {
        let file = app.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write(
        "nodes/v1/charge/charge.contract.json",
        r#"{
  "id": "psp/charge@1",
  "description": "Charges at the outside service.",
  "input": { "type": "object", "properties": { "cents": { "type": "integer" } }, "required": ["cents"], "additionalProperties": false },
  "output": { "type": "object", "properties": { "id": { "type": "string" } }, "required": ["id"], "additionalProperties": false },
  "errors": ["psp_refused"],
  "effects": ["http.write"],
  "connections": { "psp": { "provider": "psp" } }
}"#,
    );
    write(
        "nodes/v1/charge/charge.mjs",
        r#"export default async function execute({ cents }, ctx) {
  const answer = await fetch(`${ctx.connections.psp.baseUrl}/charges`, { method: "POST", body: JSON.stringify({ cents }) });
  if (!answer.ok) throw Object.assign(new Error("refused"), { code: "psp_refused" });
  return { id: (await answer.json()).id };
}
"#,
    );
    write(
        "workflows/v1/pay/pay.json",
        r#"{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "pay",
  "description": "Charges one order.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/pay", "errors": { "psp_refused": 402 } } },
  "steps": [{ "name": "charge", "node": "psp/charge@1", "connect": { "psp": "psp" }, "inputs": { "cents": 990 } }],
  "result": "${charge}"
}"#,
    );
    let test = |status: u16| {
        format!(
            r#"{{
  "connections": {{ "psp": {{ "baseUrl": "{{{{http}}}}" }} }},
  "http": [{{ "method": "POST", "path": "/charges", "status": {status}, "body": {{ "id": "ch_1" }} }}],
  "cases": [{{ "name": "charges", "expect": {{ "status": 200, "body": {{ "id": "ch_1" }} }} }}]
}}"#
        )
    };
    write("workflows/v1/pay/pay.test.json", &test(201));
    let out = cli(&app, &["test", "workflows/pay"]).await.unwrap();
    assert!(out.contains("1 passed, 0 failed"), "{out}");
    let faults = cli(&app, &["test", "--faults", "workflows/pay@1"])
        .await
        .unwrap();
    assert!(faults.contains("clean run completed, 1 steps"), "{faults}");

    // The service's answer is what decides: refused, the route fails.
    write("workflows/v1/pay/pay.test.json", &test(402));
    let refused = cli(&app, &["test", "workflows/pay"]).await.unwrap_err();
    assert_eq!(refused.code, "node_tests_failed", "{refused}");
}

/// BLOK-236: through the route, a wrong sign-in code spends a try, so the right one is refused
/// after the last, and a spent refresh token that comes back ends its session.
#[tokio::test]
async fn auth_refusals_keep_what_they_wrote_through_the_routes() {
    let root = fresh_dir("auth-refusals");
    cli(&root, &["init", "app"]).await.unwrap();
    let app = root.join("app");
    cli(
        &app,
        &[
            "add",
            "block",
            "@blok/auth",
            "--db",
            "sql",
            "--with",
            "code",
        ],
    )
    .await
    .unwrap();
    let sha = |text: &str| format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(text));
    let request =
        |code: &str| serde_json::json!({ "body": { "email": "ana@example.com", "code": code } });
    let mut cases = vec![
        serde_json::json!({ "name": "wrong", "request": request("000000"), "expect": { "status": 401 } });
        2
    ];
    cases.push(serde_json::json!({
        "name": "the right code after the last try", "request": request("123456"), "expect": { "status": 401 }
    }));
    let code = serde_json::json!({
        "setup": [{
            "sql": "INSERT INTO blok_auth_codes (id, email, code_hash, attempts, max_attempts, expires_at, created_at) VALUES ('lc_1', 'ana@example.com', ?, 0, 2, 4102444800, 1)",
            "params": [sha("lc_1:ana@example.com:123456")]
        }],
        "cases": cases
    });
    let refresh = serde_json::json!({
        "setup": [
            { "sql": "INSERT INTO blok_auth_users (id, email, password_hash, adapter, created_at) VALUES ('usr_1', 'ana@example.com', '!', 'sql', '2026')" },
            {
                "sql": "INSERT INTO blok_auth_refresh_tokens (token_hash, family_id, user_id, expires_at, used_at, created_at) VALUES (?, 'f', 'usr_1', 4102444800, 1, 0), (?, 'f', 'usr_1', 4102444800, NULL, 0)",
                "params": [sha("rt_spent"), sha("rt_live")]
            }
        ],
        "cases": [
            { "name": "a spent token comes back", "request": { "body": { "refreshToken": "rt_spent" } }, "expect": { "status": 401 } },
            { "name": "its session is over", "request": { "body": { "refreshToken": "rt_live" } }, "expect": { "status": 401 } }
        ]
    });
    for (name, doc) in [("code-verify", code), ("refresh", refresh)] {
        let path = app.join(format!("workflows/v1/auth/{name}/{name}.test.json"));
        std::fs::write(path, doc.to_string()).unwrap();
    }
    let out = cli(&app, &["test", "workflows/v1/auth"]).await.unwrap();
    assert!(out.contains("5 passed, 0 failed"), "{out}");
}

/// BLOK-238: blok.json `"neverStore"` reaches the app's engine: a step reads the header, while the
/// row of its own open run does not hold it (its `network` effect gives the run a journal).
#[tokio::test]
async fn a_never_stored_header_is_not_in_the_row_of_its_open_run() {
    let root = fresh_dir("never-store");
    cli(&root, &["init", "app"]).await.unwrap();
    let app = root.join("app");
    let write = |path: &str, text: &str| {
        let path = app.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        "nodes/v1/peek/peek.contract.json",
        r#"{ "id": "cards/peek@1", "effects": ["db", "network"], "errors": [],
             "input": { "type": "object", "properties": { "card": { "type": "string" } }, "required": ["card"], "additionalProperties": false },
             "output": { "type": "object", "properties": { "last4": { "type": "string" }, "stored": { "type": "boolean" }, "rows": { "type": "integer" } }, "additionalProperties": false } }"#,
    );
    write(
        "nodes/v1/peek/peek.mjs",
        r#"export default async function execute(input, ctx) {
  const { rows } = await ctx.sql("SELECT input_json FROM blok_runs WHERE status = 'running'");
  return { last4: input.card.slice(-4), rows: rows.length, stored: JSON.stringify(rows).includes(input.card) };
}
"#,
    );
    write(
        "workflows/v1/peek/peek.json",
        r#"{ "name": "peek", "version": "1.0.0",
             "trigger": { "http": { "method": "POST", "path": "/peek" } },
             "steps": [{ "name": "peek", "node": "cards/peek@1", "inputs": { "card": "${request.headers.x-card-secret}" } }],
             "result": "${peek}" }"#,
    );
    let case = |stored: bool| {
        serde_json::json!({ "cases": [{
            "name": "peek",
            "request": { "headers": { "x-card-secret": "4242424242424242" }, "body": {} },
            "expect": { "status": 200, "body": { "last4": "4242", "rows": 1, "stored": stored } }
        }] })
        .to_string()
    };
    // Without the setting the open run keeps it, so a retry can read it (BLOK-148).
    write("workflows/v1/peek/peek.test.json", &case(true));
    let out = cli(&app, &["test", "workflows/v1/peek"]).await.unwrap();
    assert!(out.contains("1 passed, 0 failed"), "{out}");

    let config = std::fs::read_to_string(app.join("blok.json")).unwrap();
    let mut config: serde_json::Value = serde_json::from_str(&config).unwrap();
    config["neverStore"] = serde_json::json!(["X-Card-Secret"]);
    write("blok.json", &config.to_string());
    write("workflows/v1/peek/peek.test.json", &case(false));
    cli(&app, &["check"]).await.unwrap();
    let out = cli(&app, &["test", "workflows/v1/peek"]).await.unwrap();
    assert!(out.contains("1 passed, 0 failed"), "{out}");
}
