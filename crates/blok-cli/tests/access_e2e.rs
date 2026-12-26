//! Access rules (ADR 0060): blok.json `access` names them, a route picks one in `auth.access`, and
//! a route that names none in such a project neither checks nor runs.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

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

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A route that answers what its access rule returned.
fn route(app: &Path, name: &str, auth: &Value) -> PathBuf {
    let slug = name.rsplit('/').next().unwrap();
    let file = app.join(format!("workflows/v1/{name}/{slug}.json"));
    let workflow = json!({
        "name": name, "description": "Reads a shop.", "version": "1.0.0",
        "trigger": { "http": { "method": "GET", "path": format!("/{name}/:shop"), "auth": auth } },
        "steps": [{ "name": "run", "node": "data/map@1", "inputs": { "shop": "${request.params.shop}" } }],
        "result": { "shop": "${run.shop}" }
    });
    write(&file, &workflow.to_string());
    file
}

fn set_rules(app: &Path, rules: &Value) {
    let file = app.join("blok.json");
    let mut config: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    config["access"] = rules.clone();
    std::fs::write(file, config.to_string()).unwrap();
}

/// Two rules: `member` finds the caller among the shop's people, `own` says why it checks nothing.
fn rules() -> Value {
    json!({
        "member": {
            "node": "db/query@1",
            "inputs": {
                "query": "access/member",
                "params": { "shop": "${request.params.shop}", "person": "${auth.subject}" }
            },
            "allow": "${access.rows.0.role} != null"
        },
        "own": { "open": "Answers only what the caller sent." }
    })
}

async fn shop(label: &str) -> PathBuf {
    let app = std::env::temp_dir().join(format!("blok-access-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&app);
    std::fs::create_dir_all(&app).unwrap();
    cli(&app, &["init", "--runtimes", "runtime.wasi"])
        .await
        .unwrap();
    for made in ["workflows", "nodes"] {
        let _ = std::fs::remove_dir_all(app.join(made));
    }
    write(
        &app.join("migrations/0001_people.sql"),
        "CREATE TABLE people (shop TEXT NOT NULL, person TEXT NOT NULL, role TEXT NOT NULL);",
    );
    write(
        &app.join("queries/access/member.sql"),
        "SELECT role FROM people WHERE shop = :shop AND person = :person",
    );
    set_rules(&app, &rules());
    app
}

#[tokio::test]
async fn a_rule_lets_in_whom_it_finds_and_its_answer_is_readable() {
    let app = shop("runs").await;
    let file = route(
        &app,
        "shops/show",
        &json!({ "mode": "required", "access": "member" }),
    );
    let mut wf: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    wf["result"]["role"] = json!("${access.rows.0.role}");
    std::fs::write(&file, wf.to_string()).unwrap();
    route(
        &app,
        "shops/echo",
        &json!({ "mode": "required", "access": "own" }),
    );
    let person = json!([{ "sql": "INSERT INTO people VALUES ('s1', 'alice', 'admin')" }]);
    let case = |name: &str, path: &str, auth: Option<&str>, expect: Value| {
        let mut request = json!({ "path": path });
        if let Some(auth) = auth {
            request["auth"] = json!(auth);
        }
        json!({ "name": name, "request": request, "expect": expect })
    };
    let show = json!({ "setup": person, "cases": [
        case("a member", "/shops/show/s1", Some("alice"), json!({ "status": 200, "body": { "shop": "s1", "role": "admin" } })),
        case("someone else", "/shops/show/s1", Some("bob"), json!({ "status": 403 })),
        case("another shop", "/shops/show/s2", Some("alice"), json!({ "status": 403 })),
        case("nobody signed in", "/shops/show/s1", None, json!({ "status": 401 })),
    ]});
    let echo = json!({ "cases": [
        case("anyone signed in", "/shops/echo/s2", Some("bob"), json!({ "status": 200, "body": { "shop": "s2" } })),
    ]});
    write(
        &app.join("workflows/v1/shops/show/show.test.json"),
        &show.to_string(),
    );
    write(
        &app.join("workflows/v1/shops/echo/echo.test.json"),
        &echo.to_string(),
    );
    cli(&app, &["check"]).await.unwrap();
    let out = cli(&app, &["test"]).await.unwrap();
    assert!(out.contains("5 passed, 0 failed"), "{out}");

    // The rule is written once, so the reuse score counts it once.
    let reuse = cli(&app, &["doctor", "--reuse", "--json"]).await.unwrap();
    let reuse: Value = serde_json::from_str(&reuse).unwrap();
    assert_eq!(reuse["stats"]["steps"], 3, "{reuse}");
    let _ = std::fs::remove_dir_all(app);
}

#[tokio::test]
async fn a_route_without_a_rule_neither_checks_nor_runs() {
    let app = shop("missing").await;
    route(
        &app,
        "shops/show",
        &json!({ "mode": "required", "access": "member" }),
    );
    route(&app, "shops/one", &json!({ "mode": "required" }));
    route(&app, "shops/two", &json!({ "mode": "public" }));
    let run = ["run", "workflows/shops/show@1", "--input", "{}"];
    for args in [&["check"][..], &["test"][..], &run[..]] {
        let err = cli(&app, args).await.unwrap_err();
        // Both are named at once.
        for name in ["one.json", "two.json"] {
            assert!(err.message.contains(name), "{args:?}: {}", err.message);
        }
        assert!(!err.message.contains("show.json"), "{}", err.message);
    }
    // A blok.json that lacks something else keeps its rules, and an unreadable one loads nothing.
    let kept = json!({ "access": rules() }).to_string();
    for config in [kept.as_str(), "{ \"access\": "] {
        std::fs::write(app.join("blok.json"), config).unwrap();
        assert!(cli(&app, &["check"]).await.is_err(), "{config}");
    }
    let _ = std::fs::remove_dir_all(app);
}

#[tokio::test]
async fn a_rule_that_could_not_decide_is_refused() {
    let app = shop("broken").await;
    route(
        &app,
        "shops/show",
        &json!({ "mode": "public", "access": "member" }),
    );
    // `${auth.subject}` needs a caller, as in a step written by hand.
    let err = cli(&app, &["check"]).await.unwrap_err();
    assert!(err.message.contains("auth"), "{}", err.message);

    let mut one = rules();
    for (node, why) in [
        ("db/write@1", "may only read"),
        ("shop/none@1", "not a known node"),
    ] {
        one["member"]["node"] = json!(node);
        set_rules(&app, &one);
        let err = cli(&app, &["check"]).await.unwrap_err();
        assert!(err.message.contains(why), "{}", err.message);
    }
    // A rule that reads a parameter the route does not have.
    let mut other = rules();
    other["member"]["inputs"]["params"]["shop"] = json!("${request.params.store}");
    set_rules(&app, &other);
    route(
        &app,
        "shops/show",
        &json!({ "mode": "required", "access": "member" }),
    );
    let err = cli(&app, &["check"]).await.unwrap_err();
    assert!(err.message.contains("no \":store\""), "{}", err.message);
    let _ = std::fs::remove_dir_all(app);
}

/// Everything in the app, by path.
fn tree(app: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut found = std::collections::BTreeMap::new();
    let mut dirs = vec![app.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                found.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    found
}

#[tokio::test]
async fn a_block_whose_routes_need_a_rule_writes_nothing_until_it_is_named() {
    let app = shop("block").await;
    let before = tree(&app);
    let add = ["add", "block", "@blok/mail", "--db", "resend"];
    let refused = cli(&app, &add).await.unwrap_err();
    assert_eq!(refused.code, "access_rule_needed");
    assert!(
        refused.message.contains("workflows/v1/mail/send/send.json"),
        "{refused:?}"
    );
    let unknown = cli(&app, &[&add[..], &["--access", "nobody"]].concat()).await;
    assert_eq!(unknown.unwrap_err().code, "invalid_input");
    assert!(tree(&app) == before, "a refused add left files behind");

    let out = cli(&app, &[&add[..], &["--access", "own"]].concat())
        .await
        .unwrap();
    assert!(out.contains("Access rule \"own\" on 1 route(s)"), "{out}");
    cli(&app, &["check"]).await.unwrap();
    // The rule is the app's own edit: an upgrade of the block keeps it.
    cli(&app, &["upgrade", "block", "@blok/mail"])
        .await
        .unwrap();
    let send = std::fs::read_to_string(app.join("workflows/v1/mail/send/send.json")).unwrap();
    assert!(send.contains("\"access\": \"own\""), "{send}");
    std::fs::remove_dir_all(app).unwrap();
}

#[tokio::test]
async fn a_feature_added_later_needs_the_rule_too() {
    let app = shop("feature").await;
    let add = [
        "add",
        "block",
        "@blok/auth",
        "--db",
        "sql",
        "--access",
        "own",
    ];
    cli(&app, &add).await.unwrap();
    let before = tree(&app);
    let feature = ["add", "block", "@blok/auth", "--with", "code"];
    let refused = cli(&app, &feature).await.unwrap_err();
    assert_eq!(refused.code, "access_rule_needed");
    assert!(tree(&app) == before, "a refused feature left files behind");
    cli(&app, &[&feature[..], &["--access", "own"]].concat())
        .await
        .unwrap();
    cli(&app, &["check"]).await.unwrap();
    std::fs::remove_dir_all(app).unwrap();
}
