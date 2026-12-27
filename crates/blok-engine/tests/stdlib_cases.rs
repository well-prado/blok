//! Runs every system node's cases in `src/nodes/tests/<domain>.<name>.test.json` (the node test
//! format `blokctl test` reads) through an engine, the way a workflow step calls the node: its
//! input validated against the contract, its connections resolved, its output checked.
//! `expect.output` matches as a subset (objects may hold more keys; arrays and scalars exact).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use blok_engine::{
    CallOptions, EngineBuilder, MemorySecretStore, system_contracts, system_node_tests,
};
use serde_json::Value;

/// The files `system_node_tests()` embeds, which must be every one in the folder.
fn case_files() -> Vec<(String, Value)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/nodes/tests");
    let on_disk = std::fs::read_dir(&dir)
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".test.json")
        })
        .count();
    let embedded = system_node_tests();
    assert_eq!(embedded.len(), on_disk);
    embedded
        .into_iter()
        .map(|(name, text)| (name.to_owned(), serde_json::from_str(text).expect(name)))
        .collect()
}

/// Whether `actual` holds everything `expected` names.
fn subset(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::Object(e), Value::Object(a)) => e
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|got| subset(v, got))),
        (Value::Array(e), Value::Array(a)) => {
            e.len() == a.len() && e.iter().zip(a).all(|(x, y)| subset(x, y))
        }
        (Value::Number(e), Value::Number(a)) => e.as_f64() == a.as_f64(),
        _ => expected == actual,
    }
}

fn connections(file: &Value, case: &Value) -> BTreeMap<String, BTreeMap<String, String>> {
    let given = case.get("connections").or_else(|| file.get("connections"));
    given
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .map(|(handle, fields)| {
                    let fields = serde_json::from_value(fields.clone()).unwrap();
                    (handle.clone(), fields)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The case's `"now"`, or the file's.
fn now(file: &Value, case: &Value) -> Option<u64> {
    let now = case.get("now").or_else(|| file.get("now"))?.as_str()?;
    let at = chrono::DateTime::parse_from_rfc3339(now).unwrap();
    Some(u64::try_from(at.timestamp_millis()).unwrap())
}

async fn run_case(node: &str, file: &Value, case: &Value) -> Result<(), String> {
    let conns = connections(file, case);
    let mut secrets = MemorySecretStore::new();
    for (handle, fields) in &conns {
        secrets.insert(handle.clone(), fields.clone());
    }
    let (engine, _) = EngineBuilder::new()
        .secrets(Arc::new(secrets))
        .build()
        .map_err(|p| format!("{p:?}"))?;
    let options = CallOptions {
        connect: conns.keys().map(|h| (h.clone(), h.clone())).collect(),
        now_ms: now(file, case),
        ..CallOptions::default()
    };
    let input = case.get("input").cloned().unwrap_or(Value::Null);
    let got = engine.call_with_options(node, input, options).await;
    let expect = &case["expect"];
    match (got, expect.get("error").and_then(Value::as_str)) {
        (Err(e), Some(code)) if e.code == code => Ok(()),
        (Err(e), _) => Err(format!("failed with {}: {}", e.code, e.message)),
        (Ok(out), Some(code)) => Err(format!("expected {code}, got {out}")),
        (Ok(out), None) if subset(&expect["output"], &out) => Ok(()),
        (Ok(out), None) => Err(format!("expected {}, got {out}", expect["output"])),
    }
}

#[tokio::test]
async fn every_case_of_every_system_node_test_file_passes() {
    let mut failures = Vec::new();
    let mut count = 0;
    // Nodes on the project database run their cases on SQLite in blok-store-sql's
    // `tests/db_node_cases.rs` (and in `blokctl test --builtin`): this engine has no database.
    let on_db: Vec<String> = system_contracts()
        .into_iter()
        .filter(|c| {
            c.effects
                .iter()
                .any(|e| matches!(e.as_str(), "db" | "db.read" | "kv"))
        })
        .map(|c| c.id)
        .collect();
    for (name, file) in case_files() {
        let node = file["node"].as_str().expect(&name);
        if on_db.iter().any(|id| id == node) {
            continue;
        }
        for case in file["cases"].as_array().expect(&name) {
            count += 1;
            if let Err(why) = run_case(node, &file, case).await {
                failures.push(format!("{name} / {}: {why}", case["name"]));
            }
        }
    }
    assert!(count > 0);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every standard library node ships its test file, a description that starts with what it
/// does, a closed output, and a contract that parsed (not the fallback of a typo).
#[test]
fn every_stdlib_node_has_a_test_file_and_a_closed_contract() {
    let tested: Vec<String> = case_files()
        .iter()
        .map(|(_, f)| f["node"].as_str().unwrap().to_owned())
        .collect();
    // The core nodes that run project files or effects with their own tests; every other system
    // node is the standard library and must carry a test file.
    let core = [
        "db/query@1",
        "db/write@1",
        "db/touch@1",
        "data/map@1",
        "render/template@1",
        "captcha/verify@1",
        "http/request@1",
        "queue/enqueue@1",
        "run/signal@1",
        "run/start@1",
        "run/cancel@1",
    ];
    // Standard library nodes that keep state in BLOK's own tables (`blok_locks`, ...).
    let db_nodes = [
        "db/claim@1",
        "lock/",
        "limit/",
        "once/",
        "counter/",
        "stream/",
        "queue/",
        "realtime/",
    ];
    let mut checked = 0;
    for contract in system_contracts() {
        if core.contains(&contract.id.as_str()) {
            continue;
        }
        checked += 1;
        let id = &contract.id;
        assert!(tested.contains(id), "{id} has no src/nodes/tests file");
        assert!(!contract.description.is_empty(), "{id} has no description");
        assert!(
            contract.output.properties.is_some() && contract.output.additional_properties.is_some(),
            "{id}'s output is not a closed object"
        );
        if id == "jwt/revoke@1" {
            assert_eq!(contract.effects, vec!["kv".to_owned()], "{id}'s effects");
        } else if id == "queue/stats@1" || id == "stream/read@1" {
            assert_eq!(
                contract.effects,
                vec!["db.read".to_owned()],
                "{id}'s effects"
            );
        } else if db_nodes.iter().any(|p| id.starts_with(p)) {
            assert_eq!(contract.effects, vec!["db".to_owned()], "{id}'s effects");
        } else {
            assert!(contract.effects.is_empty(), "{id} declares effects");
        }
        for code in &contract.errors {
            assert!(
                contract.error_meanings.contains_key(code),
                "{id}: {code} has no meaning"
            );
        }
    }
    // Batch 1 (18) and batches 2 to 8 (13 data, 9 text, 6 money, 11 tokens, 6 concurrency,
    // 6 files, 4 Brazil), stream/append@1 (CLOUD-8) and stream/append-batch@1 (CLOUD-9)
    // and jwt/revoke@1 (BLOK-222), and the nodes of a fair queue (BLOK-270, BLOK-271)
    // and of schedules kept in a table (BLOK-272), and what a live route reads and hears (BLOK-269)
    // and otlp/decode@1 (BLOK-275) and answer/write@1 (BLOK-350)
    // and ai/cost@1 (BLOK-424) and workflow/describe@1 (BLOK-419).
    assert_eq!(
        checked,
        18 + 13 + 9 + 6 + 11 + 6 + 6 + 4 + 2 + 1 + 7 + 2 + 2 + 1 + 1 + 1 + 1
    );
}

/// The nodes compose in a workflow: the checker types each step's output from its contract, so
/// a field a node does not give is caught before any run.
#[tokio::test]
async fn stdlib_nodes_compose_in_a_checked_workflow() {
    use blok_domain::Workflow;
    use serde_json::json;
    let wf = |last: &str| -> Workflow {
        serde_json::from_value(json!({
            "name": "invite", "version": "1.0.0",
            "steps": [
                { "name": "email", "node": "validate/email@1", "inputs": { "email": "${request.body.email}" } },
                { "name": "token", "node": "crypto/random@1", "inputs": { "bytes": 16, "prefix": "inv_" } },
                { "name": "stored", "node": "crypto/hash@1", "inputs": { "value": "${token.value}" } },
                { "name": "expires", "node": "time/add@1", "inputs": { "date": "${request.body.at}", "days": 7, "timezone": "America/Sao_Paulo" } },
                { "name": "shown", "node": "time/format@1", "inputs": { "date": "${expires.iso}", "format": "%d/%m/%Y", "timezone": "America/Sao_Paulo" } },
                { "name": "team", "node": "text/slug@1", "inputs": { "text": "${request.body.team}" } },
                { "name": "link", "node": "url/build@1", "inputs": {
                    "base": "https://app.example.com/{team}/join", "params": { "team": "${team.slug}" },
                    "query": { "t": "${token.value}" } } }
            ],
            "result": { "email": "${email.email}", "until": "${shown.text}", "link": "${link.url}", "hash": last }
        }))
        .unwrap()
    };
    let (engine, _) = EngineBuilder::new()
        .workflow("workflows/invite@1", wf("${stored.hash}"))
        .build()
        .unwrap();
    let body = json!({ "body": { "email": " Ana@Example.COM", "at": "2026-12-19", "team": "Time Híbrido" } });
    let out = engine.call("workflows/invite@1", body).await.unwrap();
    assert_eq!(out["email"], "ana@example.com");
    assert_eq!(out["until"], "26/12/2026");
    let link = out["link"].as_str().unwrap();
    assert!(
        link.starts_with("https://app.example.com/time-hibrido/join?t=inv_"),
        "{link}"
    );
    assert_eq!(out["hash"].as_str().unwrap().len(), 64);

    let Err(problems) = EngineBuilder::new()
        .workflow("workflows/invite@1", wf("${stored.digest}"))
        .build()
    else {
        panic!("a field crypto/hash@1 does not give was accepted");
    };
    assert!(
        problems.iter().any(|p| p.contains("digest")),
        "{problems:?}"
    );
}
