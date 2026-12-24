//! What an app that keeps another server's API needs of its routes (names in brackets, a step made
//! in both sides of an `else`, `$http` answers), and of its connections when a node runs alone.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::{BlokError, HostOs};
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::{Value, json};

async fn cli(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let args = ["blokctl"].iter().chain(args);
    let probe = FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.0.0");
    execute_cli(Cli::parse_from(args), dir, &probe).await
}

fn write(path: &Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, value.to_string()).unwrap();
}

async fn empty_app(label: &str) -> PathBuf {
    let app = std::env::temp_dir().join(format!("blok-gaps-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&app);
    std::fs::create_dir_all(&app).unwrap();
    cli(&app, &["init", "--runtimes", "runtime.wasi"])
        .await
        .unwrap();
    for made in ["workflows", "nodes"] {
        let _ = std::fs::remove_dir_all(app.join(made));
    }
    app
}

/// A route of `app` and its test file.
fn route(app: &Path, name: &str, mut workflow: Value, cases: &Value) {
    let slug = name.rsplit('/').next().unwrap();
    workflow["name"] = json!(name);
    workflow["description"] = json!("Answers a request.");
    let dir = app.join(format!("workflows/v1/{name}"));
    write(&dir.join(format!("{slug}.json")), &workflow);
    write(
        &dir.join(format!("{slug}.test.json")),
        &json!({ "cases": cases }),
    );
}

/// BLOK-305, BLOK-313: `?page[size]=2` is typed by the route's schema, and `size` comes from the
/// branch that ran.
fn list_runs(app: &Path) {
    let make = |name: &str, size: &str| json!([{ "name": "size", "node": "data/map@1", "inputs": { "asked": size, "from": name } }]);
    let query = json!({ "type": "object", "additionalProperties": false, "properties": {
        "page[size]": { "type": "integer" }, "limit": { "type": "integer", "default": 10 } } });
    route(
        app,
        "runs/list",
        json!({
            "trigger": { "http": { "method": "GET", "path": "/runs/list", "query": query } },
            "steps": [{ "conditions": [
                { "if": "${request.query['page[size]']} != null", "steps": make("page", "${request.query['page[size]']}") },
                { "else": make("limit", "${request.query.limit}") }
            ] }],
            "result": { "size": "${size.asked}", "from": "${size.from}" }
        }),
        &json!([
            { "name": "in brackets", "request": { "path": "/runs/list?page%5Bsize%5D=2" },
              "expect": { "status": 200, "body": { "size": 2, "from": "page" } } },
            { "name": "without", "request": { "path": "/runs/list" },
              "expect": { "status": 200, "body": { "size": 10, "from": "limit" } } },
            { "name": "not a number", "request": { "path": "/runs/list?page%5Bsize%5D=x" },
              "expect": { "status": 400 } }
        ]),
    );
}

/// BLOK-295: the two `$http` examples of docs/guides/modular-projects.md.
fn http_answers(app: &Path) {
    let step = json!([{ "name": "run", "node": "data/map@1", "inputs": { "id": "${request.params.id}" } }]);
    let get = |path: &str| json!({ "http": { "method": "GET", "path": path } });
    route(
        app,
        "runs/cancel",
        json!({
            "trigger": get("/runs/cancel/:id"), "steps": step,
            "result": { "$http": { "status": 204 } }
        }),
        &json!([{ "name": "no body", "request": { "path": "/runs/cancel/r1" }, "expect": { "status": 204 } }]),
    );
    route(
        app,
        "runs/log",
        json!({
            "trigger": get("/runs/log/:id"), "steps": step,
            "result": { "$http": { "rawText": "run ${run.id}\n", "headers": { "Content-Type": "text/plain; charset=utf-8" } } }
        }),
        &json!([{ "name": "as text", "request": { "path": "/runs/log/r1" }, "expect": {
            "status": 200, "body": "run r1\n", "headers": { "content-type": "text/plain; charset=utf-8" } } }]),
    );
}

#[tokio::test]
async fn a_route_keeps_the_shape_of_another_servers_api() {
    let app = empty_app("routes").await;
    list_runs(&app);
    http_answers(&app);
    cli(&app, &["check"]).await.unwrap();
    let out = cli(&app, &["test"]).await.unwrap();
    assert!(out.contains("5 passed, 0 failed"), "{out}");
    let _ = std::fs::remove_dir_all(app);
}

/// The signature `crypto/hmac@1` gives for `x`.
async fn sign(app: &Path, more: &[&str]) -> Result<String, BlokError> {
    let mut args = vec!["run", "crypto/hmac@1", "--input", r#"{"value":"x"}"#];
    args.extend(more);
    let out: Value = serde_json::from_str(&cli(app, &args).await?).unwrap();
    Ok(out["signature"].as_str().unwrap().to_owned())
}

/// BLOK-306, BLOK-309: a node run on its own gets the connection of its handle's name, whose
/// fields are text however the file writes them.
#[tokio::test]
async fn a_node_run_alone_gets_its_connections() {
    let app = empty_app("run").await;
    let file = app.join(".blok/connections.secret.json");
    let connections = |key: Value| {
        json!({ "connections": {
            "key": { "provider": "secret", "fields": { "secret": key, "on": true, "unset": null } },
            "other": { "provider": "secret", "fields": { "secret": "another" } }
        } })
    };
    write(&file, &connections(json!("4711")));
    let by_text = sign(&app, &[]).await.unwrap();
    write(&file, &connections(json!(4711)));
    assert_eq!(sign(&app, &[]).await.unwrap(), by_text);
    let other = sign(&app, &["--connect", "key=other"]).await.unwrap();
    assert_ne!(other, by_text);
    for (given, why) in [
        ("lock=other", "has no connection \"lock\". It has: key."),
        ("key", "handle=name"),
    ] {
        let err = sign(&app, &["--connect", given]).await.unwrap_err();
        assert!(err.message.contains(why), "{}", err.message);
    }
    write(&file, &connections(json!(["hidden-value"])));
    let err = sign(&app, &[]).await.unwrap_err();
    assert!(
        err.message
            .contains("field \"secret\" of connection \"key\""),
        "{}",
        err.message
    );
    assert!(!err.message.contains("hidden-value"), "{}", err.message);
    let _ = std::fs::remove_dir_all(app);
}
