//! CORE-26: sqlx caches a Postgres statement per connection by its text, with the parameter types
//! of its first run. The same `ctx.sql` text run again with a JSON value of another type must
//! still read that value, inside one list and across calls on one connection.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use blok_engine::{SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

/// (sql, params a, params b, what a answers, what b answers), each run as a, b, a.
fn cases() -> Vec<(&'static str, Value, Value, Value, Value)> {
    let f8 = "SELECT $1::float8 AS v";
    let i8 = "SELECT $1::bigint AS v";
    let text = "SELECT $1::text AS v";
    vec![
        (f8, json!([100]), json!([2.5]), json!(100.0), json!(2.5)),
        (f8, json!([2.5]), json!([100]), json!(2.5), json!(100.0)),
        (i8, json!([null]), json!([5]), json!(null), json!(5)),
        (text, json!([5]), json!(["abc"]), json!("5"), json!("abc")),
        (text, json!(["abc"]), json!([5]), json!("abc"), json!("5")),
        (
            text,
            json!(["abc"]),
            json!([true]),
            json!("abc"),
            json!("true"),
        ),
        (
            i8,
            json!([5]),
            json!(["12345678"]),
            json!(5),
            json!(12_345_678),
        ),
        (
            "SELECT $1::boolean AS v",
            json!([true]),
            json!(["f"]),
            json!(true),
            json!(false),
        ),
        (
            "SELECT $1::float8 + $2::float8 AS v",
            json!([100, 1]),
            json!([2.5, 0.5]),
            json!(101.0),
            json!(3.0),
        ),
        (i8, json!([5]), json!([null]), json!(5), json!(null)),
    ]
}

fn st(sql: &str, params: &Value) -> SqlStatement {
    SqlStatement {
        sql: sql.into(),
        params: params.as_array().unwrap().clone(),
        expect: None,
    }
}

fn answer(got: Result<Vec<blok_engine::SqlResult>, blok_domain::BlokError>) -> Vec<Value> {
    match got {
        Ok(results) => results.iter().map(|r| r.rows[0]["v"].clone()).collect(),
        Err(e) => vec![json!(format!("error: {}", e.message))],
    }
}

#[tokio::test]
async fn postgres_a_statement_reads_every_json_type_it_is_given_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    // One connection: each call meets the statements the earlier ones left in its cache.
    let store = SqlStore::connect_with_max_connections(&dsn, 1)
        .await
        .unwrap();
    let mut wrong = Vec::new();
    for (i, (sql, a, b, want_a, want_b)) in cases().into_iter().enumerate() {
        let want = vec![want_a.clone(), want_b.clone(), want_a.clone()];
        // A trailing `--` comment: whatever keys the statement must not land after it.
        let list = format!("{sql} -- case {i} in one list");
        let got = answer(
            store
                .run(&[st(&list, &a), st(&list, &b), st(&list, &a)])
                .await,
        );
        if got != want {
            wrong.push(format!("case {i} in one list, {a} {b} {a}: {got:?}"));
        }
        let calls = format!("{sql} -- case {i} across calls");
        let mut got = Vec::new();
        for params in [&a, &b, &a] {
            got.extend(answer(store.run(&[st(&calls, params)]).await));
        }
        if got != want {
            wrong.push(format!("case {i} across calls, {a} {b} {a}: {got:?}"));
        }
    }
    store.close().await;
    assert!(wrong.is_empty(), "wrong answers:\n{}", wrong.join("\n"));
}
