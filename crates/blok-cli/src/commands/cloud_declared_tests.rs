use super::super::cloud_api::detection;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn app(name: &str, blok: &Value) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blokctl-declared-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    write(&dir, "blok.json", blok);
    dir
}

fn write(dir: &Path, rel: &str, body: &Value) {
    let path = dir.join(rel);
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(dir));
    let _ = std::fs::write(path, body.to_string());
}

fn node(dir: &Path, name: &str, connections: &Value) {
    let contract = json!({
        "id": format!("app/{name}@1"),
        "runtime": "nodejs",
        "input": { "type": "object" },
        "output": { "type": "object", "additionalProperties": false },
        "connections": connections,
    });
    write(
        dir,
        &format!("nodes/v1/{name}/{name}.contract.json"),
        &contract,
    );
}

fn workflow(dir: &Path, name: &str, steps: &Value) {
    let trigger = json!({ "http": { "method": "GET", "path": format!("/{name}") } });
    let wf = json!({ "name": name, "version": "1.0.0", "trigger": trigger, "steps": steps });
    write(dir, &format!("workflows/v1/{name}/{name}.json"), &wf);
}

#[test]
fn a_connection_lists_its_nodes_and_is_optional_only_when_all_can_do_without() {
    let dir = app("nodes", &json!({ "name": "x", "blok": "3.0.0" }));
    let slack = |optional: bool| json!({ "slack": { "provider": "slack", "optional": optional } });
    node(&dir, "tell", &slack(true));
    node(&dir, "ask", &slack(false));
    node(
        &dir,
        "track",
        &json!({ "sentry": { "provider": "sentry", "optional": true } }),
    );
    let found = detection(&dir, "img:1");
    assert_eq!(
        found["connections"],
        json!([
            { "name": "sentry", "provider": "sentry", "optional": true, "nodes": ["app/track@1"] },
            { "name": "slack", "provider": "slack", "optional": false, "nodes": ["app/ask@1", "app/tell@1"] },
        ])
    );
    assert_eq!(found["accounts"], json!([]));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_database_a_step_binds_is_listed_wherever_the_step_is() {
    let dir = app("sql", &json!({ "name": "x", "blok": "3.0.0" }));
    let step = |name: &str, node: &str, db: &str| json!({ "name": name, "node": node, "inputs": { "query": "q" }, "connect": { "db": db } });
    workflow(
        &dir,
        "read",
        &json!([
            step("a", "db/query@1", "reports"),
            { "transaction": "save", "steps": [step("b", "db/write@1", "reports")] },
            step("c", "app/other@1", "elsewhere"),
        ]),
    );
    let found = detection(&dir, "img:1");
    assert_eq!(
        found["connections"],
        json!([{ "name": "reports", "provider": "sql", "optional": true, "nodes": ["db/query@1", "db/write@1"] }])
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_account_is_listed_by_itself_and_its_client_as_a_connection_to_fill() {
    let accounts = json!({
        "mail": { "client": "google-app", "scopes": ["mail.read"] },
        "drive": { "client": "robot", "grant": "jwt_bearer" },
        "crm": { "client": "crm-app", "grant": "client_credentials" },
        "bad name": { "client": "google-app" },
        "lost": {},
    });
    let blok = json!({ "name": "x", "blok": "3.0.0", "connections": { "accounts": accounts } });
    let dir = app("accounts", &blok);
    node(
        &dir,
        "read-mail",
        &json!({ "mail": { "provider": "gmail" } }),
    );
    let maybe = json!({ "crm-app": { "provider": "crm", "optional": true } });
    node(&dir, "sync", &maybe);
    let found = detection(&dir, "img:1");
    assert_eq!(
        found["accounts"],
        json!([
            { "name": "crm", "client": "crm-app", "person": false },
            { "name": "drive", "client": "robot", "person": false },
            { "name": "mail", "client": "google-app", "person": true },
        ])
    );
    let client = ["clientId", "clientSecret"];
    assert_eq!(
        found["connections"],
        json!([
            { "name": "crm-app", "provider": "crm", "optional": false, "nodes": ["app/sync@1"] },
            { "name": "google-app", "provider": "oauth-client", "optional": false, "nodes": ["app/read-mail@1"], "fields": client },
            { "name": "robot", "provider": "oauth-client", "optional": false, "nodes": [], "fields": ["serviceAccount"] },
        ])
    );
    let _ = std::fs::remove_dir_all(&dir);
}
