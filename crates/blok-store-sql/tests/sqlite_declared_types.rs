//! BLOK-71: SQLite columns declared `BOOLEAN`, `DATE`, `TIME`, `DATETIME` or `TIMESTAMP` are types
//! sqlx's `Any` driver refused, after the statement ran: a `RETURNING` insert then failed as a
//! retryable `store_sql_error` and its durable run retried forever. They read as JSON now, a
//! `BOOLEAN` as true/false (on Postgres too).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use blok_engine::{SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

fn st(sql: &str, params: Value) -> SqlStatement {
    let Value::Array(params) = params else {
        panic!("params must be a list: {params}")
    };
    SqlStatement {
        sql: sql.into(),
        params,
        expect: None,
    }
}

fn create(at: &str) -> String {
    format!(
        "CREATE TABLE t (id TEXT PRIMARY KEY, done BOOLEAN, flag BOOL, \
         day DATE, at_time TIME, at {at}, stamp TIMESTAMP)"
    )
}

async fn reads_declared_types(store: &SqlStore, create: &str, insert: &str, select: &str) {
    store.run(&[st(create, json!([]))]).await.unwrap();
    let inserted = store
        .run(&[st(
            insert,
            json!([
                "a",
                true,
                false,
                "2026-12-20",
                "10:30:00",
                "2026-12-20 10:30:00",
                "2026-12-20T10:30:00Z"
            ]),
        )])
        .await
        .unwrap();
    assert_eq!(inserted[0].rows[0]["id"], json!("a"));
    assert_eq!(inserted[0].rows[0]["done"], json!(true));
    let nulls = store
        .run(&[st(
            insert,
            json!(["b", false, null, null, null, null, null]),
        )])
        .await
        .unwrap();
    assert_eq!(nulls[0].rows[0]["done"], json!(false));
    assert_eq!(nulls[0].rows[0]["flag"], json!(null));
    for rows in [
        store.run(&[st(select, json!([]))]).await.unwrap(),
        store.read(&[st(select, json!([]))]).await.unwrap(),
    ] {
        let rows = &rows[0].rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["done"], json!(true));
        assert_eq!(rows[0]["flag"], json!(false));
        assert_eq!(rows[0]["day"], json!("2026-12-20"));
        assert_eq!(rows[1]["done"], json!(false));
        assert_eq!(rows[1]["day"], json!(null));
    }
}

#[tokio::test]
async fn sqlite_boolean_and_time_columns_read_back_through_returning_and_select() {
    let store = SqlStore::connect("sqlite::memory:").await.unwrap();
    reads_declared_types(
        &store,
        &create("DATETIME"),
        "INSERT INTO t (id, done, flag, day, at_time, at, stamp) VALUES (?, ?, ?, ?, ?, ?, ?) \
         RETURNING id, done, flag, day, at_time, at, stamp",
        "SELECT id, done, flag, day, at_time, at, stamp FROM t ORDER BY id",
    )
    .await;
    let tx = store.begin().await.unwrap();
    let got = tx
        .run(&[st("SELECT done FROM t WHERE id = ?", json!(["a"]))], true)
        .await
        .unwrap();
    assert_eq!(got[0].rows[0]["done"], json!(true));
    tx.rollback().await.unwrap();
    store.close().await;
}

#[tokio::test]
async fn postgres_boolean_and_time_columns_read_back_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = SqlStore::connect(&dsn).await.unwrap();
    store
        .run(&[st("DROP TABLE IF EXISTS t", json!([]))])
        .await
        .unwrap();
    reads_declared_types(
        &store,
        &create("TIMESTAMPTZ"),
        "INSERT INTO t (id, done, flag, day, at_time, at, stamp) VALUES ($1, $2::boolean, $3::boolean, $4::date, \
         $5::time, $6::timestamptz, $7::timestamp) RETURNING id, done, flag, day, at_time, at, stamp",
        "SELECT id, done, flag, day, at_time, at, stamp FROM t ORDER BY id",
    )
    .await;
    store.run(&[st("DROP TABLE t", json!([]))]).await.unwrap();
    store.close().await;
}
