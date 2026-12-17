//! `db/query@1` and `db/write@1` on another database, named by the step's `db` connection
//! (ADR 0032): rows come from that database and not the project's, reads stay read-only there,
//! `expect` guards a write, the database never gets BLOK's tables, a bound connection that does
//! not exist fails instead of reading the project's database, and a `transaction` block refuses
//! such a step. Runs when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::{BlokError, Workflow};
use blok_engine::{
    EngineBuilder, ExternalSql, MemorySecretStore, RunJournal, SqlGateway, SqlStatement,
};
use blok_store_sql::{ExternalDatabases, SqlStore};
use serde_json::{Value, json};

fn st(sql: &str) -> SqlStatement {
    SqlStatement {
        sql: sql.to_owned(),
        params: vec![],
        expect: None,
    }
}

fn queries() -> BTreeMap<String, String> {
    BTreeMap::from([
        (
            "stock/list".to_owned(),
            "SELECT sku, qty, counted_at FROM stock WHERE qty >= :min ORDER BY sku".to_owned(),
        ),
        (
            "stock/take".to_owned(),
            "UPDATE stock SET qty = qty - :n WHERE sku = :sku AND qty >= :n RETURNING qty"
                .to_owned(),
        ),
        (
            "stock/sneak".to_owned(),
            "UPDATE stock SET qty = 0 RETURNING sku".to_owned(),
        ),
    ])
}

fn workflow(steps: &Value) -> Workflow {
    serde_json::from_value(json!({ "name": "stock", "version": "1.0.0", "steps": steps })).unwrap()
}

fn step(node: &str, query: &str, params: &Value, connect: &str) -> Value {
    json!({ "name": "s", "node": node, "connect": { "db": connect },
        "inputs": { "query": query, "params": params } })
}

/// The project database is an empty SQLite; `warehouse` names the Postgres schema under test.
async fn call(url: &str, steps: &Value) -> Result<Value, BlokError> {
    let project = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let mut secrets = MemorySecretStore::new();
    secrets.insert(
        "warehouse",
        BTreeMap::from([("url".to_owned(), url.to_owned())]),
    );
    let (engine, _) = EngineBuilder::new()
        .journal(Arc::clone(&project) as Arc<dyn RunJournal>)
        .sql(project as Arc<dyn SqlGateway>)
        .external_sql(Arc::new(ExternalDatabases::default()))
        .secrets(Arc::new(secrets))
        .queries(queries())
        .workflow("workflows/stock@1", workflow(steps))
        .build()
        .map_err(|p| BlokError::invalid_input(p.join("\n"), "test"))?;
    engine.call("workflows/stock@1", json!({})).await
}

#[tokio::test]
async fn a_step_reads_and_writes_another_postgres_database() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let schema = format!("blok_ext_{nanos}");
    let admin = SqlStore::connect(&dsn).await.unwrap();
    admin
        .run(&[
            st(&format!("CREATE SCHEMA {schema}")),
            st(&format!(
                "CREATE TABLE {schema}.stock (sku TEXT PRIMARY KEY, qty INT NOT NULL, counted_at TIMESTAMPTZ NOT NULL)"
            )),
            st(&format!(
                "INSERT INTO {schema}.stock VALUES ('pen', 5, '2026-12-01T10:00:00Z'), ('ink', 0, '2026-12-01T10:00:00Z')"
            )),
        ])
        .await
        .unwrap();
    let sep = if dsn.contains('?') { '&' } else { '?' };
    let url = format!("{dsn}{sep}options=-c%20search_path%3D{schema}");

    scenarios(&url).await;

    let tables = format!(
        "SELECT COUNT(*) AS c FROM information_schema.tables WHERE table_schema = '{schema}'"
    );
    let count = admin.run(&[st(&tables)]).await.unwrap()[0].rows[0]["c"].clone();
    admin
        .run(&[st(&format!("DROP SCHEMA {schema} CASCADE"))])
        .await
        .unwrap();
    assert_eq!(count, json!(1), "another database never gets BLOK's tables");
}

async fn scenarios(url: &str) {
    let list = step(
        "db/query@1",
        "stock/list",
        &json!({ "min": 1 }),
        "warehouse",
    );
    let out = call(url, &json!([list])).await.unwrap();
    assert_eq!(
        out["rows"],
        json!([{ "sku": "pen", "qty": 5, "counted_at": "2026-12-01T10:00:00+00:00" }])
    );

    let take = |n: i64| {
        let mut s = step(
            "db/write@1",
            "stock/take",
            &json!({ "sku": "pen", "n": n }),
            "warehouse",
        );
        s["inputs"]["expect"] = json!(1);
        s
    };
    let out = call(url, &json!([take(2)])).await.unwrap();
    assert_eq!(
        (out["rows"].clone(), out["rowsAffected"].clone()),
        (json!([{ "qty": 3 }]), json!(1))
    );
    let err = call(url, &json!([take(9)])).await.unwrap_err();
    assert_eq!(err.code, "sql_expect_failed");

    let sneak = step("db/query@1", "stock/sneak", &json!({}), "warehouse");
    assert!(
        call(url, &json!([sneak])).await.is_err(),
        "db/query@1 cannot write there"
    );
    let out = call(url, &json!([list])).await.unwrap();
    assert_eq!(
        out["rows"][0]["qty"],
        json!(3),
        "the refused write changed nothing"
    );

    let nowhere = step("db/query@1", "stock/list", &json!({ "min": 1 }), "nowhere");
    let err = call(url, &json!([nowhere])).await.unwrap_err();
    assert_eq!(
        err.code, "missing_connection",
        "never the project's database instead"
    );
}

#[tokio::test]
async fn a_transaction_block_refuses_a_step_on_another_database() {
    let write = step(
        "db/write@1",
        "stock/take",
        &json!({ "sku": "pen", "n": 1 }),
        "warehouse",
    );
    let err = call(
        "postgres://unused",
        &json!([{ "transaction": "t", "steps": [write] }]),
    )
    .await
    .unwrap_err();
    assert!(err.message.contains("another database"), "{}", err.message);
}

#[tokio::test]
async fn each_url_is_one_pool_and_mysql_is_refused_for_now() {
    let databases = ExternalDatabases::default();
    let err = databases
        .gateway("mysql://u:p@localhost/db")
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, "sql_url_unsupported");
    assert!(!err.message.contains("u:p"), "never the URL's password");
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let a = databases.gateway(&dsn).await.unwrap();
    let b = databases.gateway(&dsn).await.unwrap();
    assert!(Arc::ptr_eq(&a, &b));
}
