//! The published v1 schemas (`schemas/v1/`) and the generated reference (`docs/reference/`):
//! the committed files are what `blokctl reference` writes, and the schemas accept every file
//! BLOK ships or scaffolds (blocks, the standard library's tests, a blueprint app) while refusing
//! a misspelled key.
#![allow(unknown_lints, clippy::assert_is_empty)]
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};

use blok_cli::commands::reference::{REGENERATE, stale};
use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_domain::schemas::{blok_json_v1, contract_v1, dashboard_v1, node_test_v1, workflow_v1};
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use regex::Regex;
use serde_json::{Value, json};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn the_committed_schemas_and_reference_pages_are_current() {
    let stale = stale(&repo_root()).expect("generate the reference");
    assert!(
        stale.is_empty(),
        "These generated files differ from what the code makes: {stale:?}. A change to a v1 \
         schema must keep docs/reference/schemas.md's rules (a minor only adds optional fields, \
         enum values and descriptions). Run `{REGENERATE}` at the repository's root and commit."
    );
}

/// A small JSON Schema validator for what the BLOK schemas use: type, properties, required,
/// additionalProperties, items, enum, anyOf, pattern, minimum, maximum and local `$ref`s.
fn errors(root: &Value, schema: &Value, value: &Value, at: &str, out: &mut Vec<String>) {
    let Some(map) = schema.as_object() else {
        return;
    };
    if let Some(target) = map.get("$ref").and_then(Value::as_str) {
        let def = root.pointer(target.trim_start_matches('#')).unwrap();
        errors(root, def, value, at, out);
    }
    if let Some(values) = map.get("enum").and_then(Value::as_array)
        && !values.contains(value)
    {
        out.push(format!("{at}: {value} is not one of {values:?}"));
    }
    if let Some(any) = map.get("anyOf").and_then(Value::as_array) {
        let fits = any.iter().any(|alt| {
            let mut alt_errors = Vec::new();
            errors(root, alt, value, at, &mut alt_errors);
            alt_errors.is_empty()
        });
        if !fits {
            out.push(format!("{at}: matches none of anyOf"));
        }
    }
    if let Some(kind) = map.get("type").and_then(Value::as_str)
        && !is_kind(kind, value)
    {
        out.push(format!("{at}: want {kind}, got {value}"));
        return;
    }
    scalar_errors(map, value, at, out);
    match value {
        Value::Object(fields) => object_errors(root, map, fields, at, out),
        Value::Array(items) => {
            if let Some(item) = map.get("items") {
                for (i, v) in items.iter().enumerate() {
                    errors(root, item, v, &format!("{at}[{i}]"), out);
                }
            }
        }
        _ => {}
    }
}

fn is_kind(kind: &str, value: &Value) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn scalar_errors(
    map: &serde_json::Map<String, Value>,
    value: &Value,
    at: &str,
    out: &mut Vec<String>,
) {
    if let (Some(pattern), Some(text)) =
        (map.get("pattern").and_then(Value::as_str), value.as_str())
        && !Regex::new(pattern).unwrap().is_match(text)
    {
        out.push(format!("{at}: \"{text}\" does not match {pattern}"));
    }
    if let (Some(min), Some(n)) = (map.get("minimum").and_then(Value::as_f64), value.as_f64())
        && n < min
    {
        out.push(format!("{at}: {n} < {min}"));
    }
    if let (Some(max), Some(n)) = (map.get("maximum").and_then(Value::as_f64), value.as_f64())
        && n > max
    {
        out.push(format!("{at}: {n} > {max}"));
    }
}

fn object_errors(
    root: &Value,
    map: &serde_json::Map<String, Value>,
    fields: &serde_json::Map<String, Value>,
    at: &str,
    out: &mut Vec<String>,
) {
    for key in map
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if !fields.contains_key(key.as_str().unwrap()) {
            out.push(format!("{at}: missing {key}"));
        }
    }
    let props = map.get("properties").and_then(Value::as_object);
    for (key, v) in fields {
        let here = format!("{at}.{key}");
        match (
            props.and_then(|p| p.get(key)),
            map.get("additionalProperties"),
        ) {
            (Some(prop), _) => errors(root, prop, v, &here, out),
            (None, Some(Value::Bool(false))) => out.push(format!("{here}: not allowed")),
            (None, Some(extra)) => errors(root, extra, v, &here, out),
            (None, None) => {}
        }
    }
}

fn check(schema: &Value, value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    errors(schema, schema, value, "$", &mut out);
    out
}

/// Every BLOK file under `dir` with the schema it follows.
fn blok_files(dir: &Path, found: &mut Vec<(PathBuf, &'static str)>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if !matches!(name.as_str(), "node_modules" | "target" | ".blok" | ".git") {
                blok_files(&path, found);
            }
            continue;
        }
        let in_workflows = path.components().any(|c| c.as_os_str() == "workflows");
        // An app's own dashboards/, not Grafana's under observability/.
        let in_dashboards = path.parent().and_then(Path::file_name) == Some("dashboards".as_ref())
            && !path.components().any(|c| c.as_os_str() == "observability");
        let kind = if name.ends_with(".contract.json") {
            "contract"
        } else if name.ends_with(".test.json") {
            if in_workflows {
                continue; // A route's own test (`request` cases): v1 has no schema for it.
            }
            "node-test"
        } else if name == "blok.json" {
            "blok"
        } else if in_workflows && path.extension().is_some_and(|ext| ext == "json") {
            "workflow"
        } else if in_dashboards && path.extension().is_some_and(|ext| ext == "json") {
            "dashboard"
        } else {
            continue;
        };
        found.push((path, kind));
    }
}

fn schema_for(kind: &str) -> Value {
    match kind {
        "contract" => contract_v1(),
        "node-test" => node_test_v1(),
        "blok" => blok_json_v1(),
        "dashboard" => dashboard_v1(),
        _ => workflow_v1(),
    }
}

fn assert_all_valid(files: &[(PathBuf, &'static str)]) {
    let mut failures = Vec::new();
    for (path, kind) in files {
        let value: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let errs = check(&schema_for(kind), &value);
        if !errs.is_empty() {
            failures.push(format!("{} ({kind}): {errs:?}", path.display()));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_schemas_accept_every_file_blok_ships() {
    let mut files = Vec::new();
    for dir in ["crates/blok-registry/blocks", "crates/blok-engine/src"] {
        blok_files(&repo_root().join(dir), &mut files);
    }
    for kind in ["contract", "node-test", "workflow"] {
        assert!(files.iter().any(|(_, k)| *k == kind), "no {kind} found");
    }
    assert_all_valid(&files);
}

async fn run(args: &[&str], dir: &Path) -> String {
    let probe = FakeBinaryProbe::new(HostOs::MacOs)
        .with_binary("node", "22.0.0")
        .with_binary("bun", "1.4.5");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(Cli::parse_from(full), dir, &probe)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_schemas_accept_a_scaffolded_app_and_its_project_schema() {
    let base = std::env::temp_dir().join(format!(
        "blok-schemas-e2e-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).unwrap();
    run(&["new", "app", "--blueprint", "saas"], &base).await;
    let app = base.join("app");
    run(&["new", "node", "orders/price@1"], &app).await;
    run(
        &["new", "workflow", "price", "--node", "orders/price@1"],
        &app,
    )
    .await;
    let mut files = Vec::new();
    blok_files(&app, &mut files);
    assert_all_valid(&files);
    let contract: Value = serde_json::from_str(
        &std::fs::read_to_string(app.join("nodes/v1/price/price.contract.json"))
            .or_else(|_| {
                std::fs::read_to_string(app.join("nodes/v1/orders/price/price.contract.json"))
            })
            .unwrap(),
    )
    .unwrap();
    assert_eq!(contract["$schema"], contract_v1()["$id"]);
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(app.join("blok.json")).unwrap()).unwrap();
    assert_eq!(manifest["$schema"], blok_json_v1()["$id"]);

    let project: Value = serde_json::from_str(
        &std::fs::read_to_string(app.join(".blok/project-workflow.schema.json")).unwrap(),
    )
    .unwrap();
    assert!(project.get("$id").is_none());
    assert!(
        project["$comment"]
            .as_str()
            .unwrap()
            .contains("/schemas/v1/workflow.schema.json")
    );
    for (path, _) in files.iter().filter(|(_, kind)| *kind == "workflow") {
        let value: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(
            check(&project, &value),
            Vec::<String>::new(),
            "{}",
            path.display()
        );
    }
    let unknown = json!({ "name": "x", "steps": [{ "name": "a", "node": "nope/missing@1" }] });
    assert!(
        !check(&project, &unknown).is_empty(),
        "a node the project lacks is refused"
    );
}

/// CLOUD-12/13: the BLOK overview `obs add dashboards --backend blok` writes, and what
/// `obs import-grafana` writes, follow the dashboard schema `.blok/dashboard.schema.json` holds.
#[tokio::test]
async fn the_dashboards_blokctl_writes_follow_the_dashboard_schema() {
    let base = std::env::temp_dir().join(format!(
        "blok-dashboards-e2e-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).unwrap();
    run(&["init", "app"], &base).await;
    let app = base.join("app");
    let out = run(&["obs", "add", "dashboards", "--backend", "blok"], &app).await;
    assert!(out.contains("dashboards/blok-overview.json"), "{out}");
    assert!(
        !app.join("observability/grafana").exists(),
        "blok backend writes no Grafana files"
    );
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(app.join("blok.json")).unwrap()).unwrap();
    assert_eq!(manifest["observability"]["dashboardsBackend"], "blok");

    let fixtures = repo_root().join("crates/blok-cli/tests/fixtures/grafana-import");
    std::fs::copy(
        fixtures.join("node-host.grafana.json"),
        app.join("host.json"),
    )
    .unwrap();
    let out = run(&["obs", "import-grafana", "host.json"], &app).await;
    assert!(out.contains("Wrote dashboards/host-overview.json"), "{out}");
    assert!(out.contains("piechart"), "the warnings are listed: {out}");
    run(&["check"], &app).await;
    let schema: Value = serde_json::from_str(
        &std::fs::read_to_string(app.join(".blok/dashboard.schema.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(schema, dashboard_v1());

    let mut files = Vec::new();
    blok_files(&app.join("dashboards"), &mut files);
    assert_eq!(files.len(), 2, "{files:?}");
    assert_all_valid(&files);
    let overview: Value = serde_json::from_str(
        &std::fs::read_to_string(app.join("dashboards/blok-overview.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(overview["$schema"], "../.blok/dashboard.schema.json");
    for name in ["node-host", "legacy-rows", "blok-overview"] {
        let expected: Value = serde_json::from_str(
            &std::fs::read_to_string(fixtures.join(format!("{name}.blok.json"))).unwrap(),
        )
        .unwrap();
        assert_eq!(
            check(&schema, &expected["dashboard"]),
            Vec::<String>::new(),
            "{name}"
        );
    }
    assert!(!check(&schema, &json!({ "title": "x", "panels": [{ "id": 1, "title": "p", "type": "pie", "grid": { "x": 0, "y": 0, "w": 1, "h": 1 } }] })).is_empty());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn a_misspelled_key_is_refused_everywhere() {
    let cases = [
        (
            workflow_v1(),
            json!({ "name": "w", "steps": [{ "name": "a", "node": "x/y@1", "inptus": {} }] }),
        ),
        (
            workflow_v1(),
            json!({ "name": "w", "trigger": { "http": { "method": "GET", "path": "/", "rateLimit": { "limit": 1, "per": "1m", "bye": "ip" } } } }),
        ),
        (
            workflow_v1(),
            json!({ "name": "w", "response": { "redirct": "/" } }),
        ),
        (
            contract_v1(),
            json!({ "id": "a/b@1", "input": {}, "output": {}, "erorrs": [] }),
        ),
        (
            blok_json_v1(),
            json!({ "name": "a", "version": "1", "runtims": {} }),
        ),
        (
            node_test_v1(),
            json!({ "cases": [{ "name": "c", "expcet": {} }] }),
        ),
    ];
    for (schema, value) in cases {
        assert!(!check(&schema, &value).is_empty(), "{value} was accepted");
    }
    let good = json!({ "name": "w", "steps": [
        { "conditions": [{ "if": "${a.b} == 1", "steps": [{ "fail": "nope" }] }, { "else": [] }] },
        { "parallel": [{ "name": "p", "wait": { "for": "1s" } }] },
        { "transaction": "t", "steps": [{ "name": "s", "node": "db/write@1", "undo": [] }] }
    ] });
    assert_eq!(check(&workflow_v1(), &good), Vec::<String>::new());
}

#[test]
fn the_edge_schemas_accept_the_documented_files_and_refuse_a_misspelled_key() {
    let edge = blok_domain::schemas::edge_v1();
    let file = json!({
        "$schema": "https://raw.githubusercontent.com/well-prado/blok/main/schemas/v1/edge.schema.json",
        "listen": { "https": "0.0.0.0:443", "http": "0.0.0.0:80", "admin": "127.0.0.1:9180" },
        "routes": [
            { "hosts": ["shop.example.com"], "upstreams": ["127.0.0.1:8081", "127.0.0.1:8082"], "maxRequestBody": 10_485_760 },
            { "hosts": ["docs.example.com"], "static": { "dir": "sites/docs" } }
        ],
        "certs": [{ "cert": "certs/shop.pem", "key": "certs/shop.key" }],
        "acme": { "email": "ops@example.com" },
        "drainTimeout": "30s",
        "trustedProxies": ["10.0.0.1"]
    });
    assert_eq!(check(&edge, &file), Vec::<String>::new());
    let mut bad = file.clone();
    bad["routes"][0]["upstream"] = json!(["x:1"]);
    assert_ne!(check(&edge, &bad).len(), 0);
    let manifest = json!({
        "name": "shop", "version": "0.1.0",
        "edge": { "domains": ["shop.example.com"], "httpsPort": 8443, "httpPort": 8080,
                  "certs": [{ "cert": "certs/shop.pem", "key": "certs/shop.key" }],
                  "acme": { "email": "ops@example.com", "directory": "https://acme-staging-v02.api.letsencrypt.org/directory" },
                  "static": { "dir": "public" }, "drainTimeout": "10s" }
    });
    assert_eq!(check(&blok_json_v1(), &manifest), Vec::<String>::new());
    let mut bad = manifest.clone();
    bad["edge"]["domain"] = json!(["x"]);
    assert_ne!(check(&blok_json_v1(), &bad).len(), 0);
}

/// BLOK-413: `ratelimit` for `rateLimit` loaded as if it were not there, and the route had no limit.
#[tokio::test]
async fn check_refuses_a_misspelled_key_and_names_the_right_one() {
    let base = std::env::temp_dir().join(format!(
        "blok-unknown-keys-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).unwrap();
    run(&["init", "app"], &base).await;
    let app = base.join("app");
    let folder = app.join("workflows/v1/typo");
    std::fs::create_dir_all(&folder).unwrap();
    let typo = |trigger_key: &str, step_key: &str| {
        let mut wf = json!({
            "name": "typo", "description": "A typo.",
            "trigger": { "http": { "method": "GET", "path": "/typo" } },
            "steps": [{ "name": "now", "node": "time/now@1" }]
        });
        wf["trigger"]["http"][trigger_key] = json!({ "limit": 1, "per": "1h" });
        wf["steps"][0][step_key] = json!(2);
        std::fs::write(folder.join("typo.json"), wf.to_string()).unwrap();
    };
    typo("ratelimit", "retires");
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("node", "22.0.0");
    let check = || execute_cli(Cli::parse_from(["blokctl", "check"]), &app, &probe);
    let err = check().await.unwrap_err();
    assert_eq!(err.code.as_str(), "unknown_workflow_key");
    for said in [
        "typo.json",
        "trigger.http has no key \"ratelimit\". Did you mean \"rateLimit\"?",
        "steps[0] has no key \"retires\". Did you mean \"retries\"?",
    ] {
        assert!(err.message.contains(said), "{said}: {}", err.message);
    }
    typo("rateLimit", "retries");
    check().await.unwrap();
}
