//! Blocks v2 follow-ups on a real app: `@blok/ledger` 1.1 (hold sweep, balanced property inputs,
//! `doctor --reuse` clean), `@blok/audit` 1.1 and `@blok/auth` 3.1, each ejected by `blokctl add
//! block` and run by `blokctl test --properties` in its own worker.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::HostOs;
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::Value;

fn fresh_root(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("blok-blocks-e2e-{label}-{nanos}"));
    std::fs::create_dir_all(&root).unwrap();
    root
}

async fn cli(dir: &Path, args: &[&str]) -> Result<String, blok_domain::BlokError> {
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(
        Cli::parse_from(full),
        dir,
        &FakeBinaryProbe::new(HostOs::Linux).with_binary("node", "22.12.0"),
    )
    .await
}

async fn app_with(label: &str, block: &[&str]) -> PathBuf {
    let root = fresh_root(label);
    cli(&root, &["init", "app", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let dir = root.join("app");
    let mut args = vec!["add", "block"];
    args.extend_from_slice(block);
    cli(&dir, &args).await.unwrap();
    dir
}

async fn sql(dir: &Path, statement: &str) -> Vec<Value> {
    use blok_engine::{SqlGateway, SqlStatement};
    let dsn = format!(
        "sqlite://{}?mode=rwc",
        dir.join(".blok/dev.sqlite").display()
    );
    let store = blok_store_sql::SqlStore::connect(&dsn).await.unwrap();
    let statement = SqlStatement {
        sql: statement.to_owned(),
        params: vec![],
        expect: None,
    };
    store
        .run(&[statement])
        .await
        .unwrap()
        .into_iter()
        .flat_map(|r| r.rows)
        .map(Value::Object)
        .collect()
}

#[tokio::test]
async fn ledger_sweeps_expired_holds_and_checks_postings_on_balanced_inputs() {
    let dir = app_with("ledger", &["@blok/ledger", "--db", "sql"]).await;
    cli(&dir, &["check"]).await.unwrap();
    let reuse = cli(&dir, &["doctor", "--reuse"]).await.unwrap();
    assert!(!reuse.contains("builtin_queue"), "{reuse}");
    cli(&dir, &["migrate", "up"]).await.unwrap();
    for (id, expires, status) in [
        ("h_old", "'2020-01-01T00:00:00.000Z'", "open"),
        ("h_live", "'2999-01-01T00:00:00.000Z'", "open"),
        ("h_forever", "NULL", "open"),
        ("h_done", "'2020-01-01T00:00:00.000Z'", "captured"),
    ] {
        sql(&dir, &format!(
            "INSERT INTO blok_ledger_holds (id, idempotency_key, request_hash, account, currency, amount, status, expires_at, created_at) VALUES ('{id}', 'k_{id}', 'x', 'acct', 'BRL', 100, '{status}', {expires}, '2019-01-01T00:00:00.000Z')"
        ))
        .await;
    }
    let out = cli(&dir, &["run", "workflows/ledger/expire-holds@1"])
        .await
        .unwrap();
    assert!(out.contains("h_old") && !out.contains("h_live"), "{out}");
    let rows = sql(&dir, "SELECT id, status FROM blok_ledger_holds ORDER BY id").await;
    let status: Vec<(String, String)> = rows
        .iter()
        .map(|r| {
            (
                r["id"].as_str().unwrap().to_owned(),
                r["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        status,
        [
            ("h_done", "captured"),
            ("h_forever", "open"),
            ("h_live", "open"),
            ("h_old", "released")
        ]
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
    );

    let props = cli(&dir, &["test", "--properties", "ledger/post"])
        .await
        .unwrap();
    let held: u32 = props
        .split("held on ")
        .nth(1)
        .and_then(|rest| rest.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap();
    // Without `balance` the generated lines almost never add up to zero (19 postings in 200).
    assert!(held >= 50, "{props}");
}

type Seen = std::sync::Arc<std::sync::Mutex<Vec<(String, String, axum::http::HeaderMap, String)>>>;

/// A store that takes every request and keeps it: method, path, headers and body.
async fn fake_store() -> (String, Seen, tokio::task::JoinHandle<()>) {
    let seen: Seen = std::sync::Arc::default();
    let keep = std::sync::Arc::clone(&seen);
    let app = axum::Router::new().fallback(
        move |method: axum::http::Method,
              uri: axum::http::Uri,
              headers: axum::http::HeaderMap,
              body: String| {
            let keep = std::sync::Arc::clone(&keep);
            async move {
                keep.lock().unwrap().push((
                    method.to_string(),
                    uri.path().to_owned(),
                    headers,
                    body,
                ));
                axum::http::StatusCode::OK
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, seen, task)
}

const SEALED: &str = "INSERT INTO blok_audit_seals (stream, seq, hash, sealed_at) VALUES ('orders', 3, 'cdce7d71e9f6630c860b9941b7c0817b68da8b4a553794ee7a75213679b422ef', '2026-12-01T00:05:00.000Z')";

#[tokio::test]
async fn audit_ships_seals_to_an_http_store_and_an_s3_bucket() {
    let dir = app_with("audit", &["@blok/audit", "--db", "sql", "--with", "ship"]).await;
    cli(&dir, &["check"]).await.unwrap();
    cli(&dir, &["doctor", "--reuse"]).await.unwrap();
    let tests = cli(&dir, &["test", "--properties", "audit/"])
        .await
        .unwrap();
    assert!(tests.contains(" 0 failed"), "{tests}");
    cli(&dir, &["migrate", "up"]).await.unwrap();
    sql(&dir, SEALED).await;

    let (url, seen, task) = fake_store().await;
    let field = format!("url={url}/seals");
    let add = [
        "connection",
        "add",
        "seal-store",
        "--name",
        "seal-store",
        "--field",
    ];
    let mut args = add.to_vec();
    args.extend([field.as_str(), "--field", "token=t0ken"]);
    cli(&dir, &args).await.unwrap();
    let out = cli(&dir, &["run", "workflows/audit/ship@1"]).await.unwrap();
    assert!(out.contains("\"orders\""), "{out}");
    {
        let got = seen.lock().unwrap();
        let (method, path, headers, body) = &got[0];
        assert_eq!((method.as_str(), path.as_str()), ("POST", "/seals"));
        assert_eq!(headers["idempotency-key"], "blok-audit:orders:3");
        assert_eq!(headers["authorization"], "Bearer t0ken");
        let seal: Value = serde_json::from_str(body).unwrap();
        assert_eq!(seal["seq"], 3);
        assert_eq!(seal["hash"].as_str().unwrap().len(), 64);
    }
    let rows = sql(&dir, "SELECT sent_at, send_error FROM blok_audit_seals").await;
    assert!(
        rows[0]["sent_at"].is_string() && rows[0]["send_error"].is_null(),
        "{rows:?}"
    );
    // A sent seal is not sent again.
    cli(&dir, &["run", "workflows/audit/ship@1"]).await.unwrap();
    assert_eq!(seen.lock().unwrap().len(), 1);

    // An S3 bucket: a PUT of audit-seals/<stream>/<seq>.json signed with Signature V4, locked.
    sql(&dir, "UPDATE blok_audit_seals SET sent_at = NULL").await;
    let bucket = format!("url={url}/audit-bucket");
    let mut args = add.to_vec();
    args.extend([
        bucket.as_str(),
        "--field",
        "region=us-east-1",
        "--field",
        "accessKeyId=AKIDEXAMPLE",
        "--field",
        "secretAccessKey=secret",
        "--field",
        "retainDays=3650",
    ]);
    cli(&dir, &args).await.unwrap();
    cli(&dir, &["run", "workflows/audit/ship@1"]).await.unwrap();
    let got = seen.lock().unwrap();
    let (method, path, headers, _) = &got[1];
    assert_eq!(
        (method.as_str(), path.as_str()),
        ("PUT", "/audit-bucket/audit-seals/orders/3.json")
    );
    let auth = headers["authorization"].to_str().unwrap();
    assert!(
        auth.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/")
            && auth.contains("/us-east-1/s3/aws4_request")
            && auth.contains("x-amz-object-lock-mode"),
        "{auth}"
    );
    assert_eq!(headers["x-amz-object-lock-mode"], "COMPLIANCE");
    assert!(
        headers["x-amz-object-lock-retain-until-date"]
            .to_str()
            .unwrap()
            .starts_with("2036-")
    );
    drop(got);
    task.abort();
}

/// On Postgres the app's role loses UPDATE, DELETE and TRUNCATE on the audit events: appending
/// still works, rewriting fails (BLOK-163). Runs when BLOK_TEST_POSTGRES_URL names a server.
#[tokio::test]
async fn on_postgres_the_app_role_cannot_rewrite_audit_events() {
    use blok_engine::{SqlGateway, SqlStatement};
    let Ok(admin_dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let (role, schema) = (format!("blok_app_{nanos}"), format!("blok_audit_{nanos}"));
    let admin = blok_store_sql::SqlStore::connect(&admin_dsn).await.unwrap();
    let run = |sql: String| SqlStatement {
        sql,
        params: vec![],
        expect: None,
    };
    admin
        .run(&[run(format!("CREATE ROLE {role} LOGIN PASSWORD 'pw'"))])
        .await
        .unwrap();
    admin
        .run(&[run(format!("CREATE SCHEMA {schema} AUTHORIZATION {role}"))])
        .await
        .unwrap();
    let base = admin_dsn.rsplit_once('@').unwrap().1;
    let host_db = base.split('?').next().unwrap();
    let app_dsn = format!("postgres://{role}:pw@{host_db}?options=-c%20search_path%3D{schema}");

    let dir = app_with("audit-pg", &["@blok/audit", "--db", "sql"]).await;
    let up = cli(&dir, &["migrate", "up", "--db", &app_dsn])
        .await
        .unwrap();
    assert!(up.contains("append_only.postgres.sql"), "{up}");
    let app = blok_store_sql::SqlStore::connect(&app_dsn).await.unwrap();
    app.run(&[run(
        "INSERT INTO blok_audit_events (id, stream, seq, actor, action, at, prev_hash, hash) VALUES ('e1', 's', 1, 'a', 'x', 't', 'p', 'h')".to_owned(),
    )])
    .await
    .unwrap();
    for rewrite in [
        "UPDATE blok_audit_events SET actor = 'mallory'",
        "DELETE FROM blok_audit_events",
        "TRUNCATE blok_audit_events",
    ] {
        let err = app.run(&[run(rewrite.to_owned())]).await.unwrap_err();
        assert!(
            err.message.contains("permission denied"),
            "{rewrite}: {}",
            err.message
        );
    }
    app.close().await;
    admin
        .run(&[run(format!("DROP SCHEMA {schema} CASCADE"))])
        .await
        .unwrap();
    admin
        .run(&[run(format!("DROP ROLE {role}"))])
        .await
        .unwrap();
}
