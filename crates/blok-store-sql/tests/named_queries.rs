//! `db/query@1` and `db/write@1` run `queries/<name>.sql` with `:name` parameters: reads stay
//! read-only, `expect` guards a write, and a step that names a missing query or the wrong
//! parameters is refused before any run. On SQLite, and on Postgres when `BLOK_TEST_POSTGRES_URL`
//! is set.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::Workflow;
use blok_engine::{Engine, EngineBuilder, RunJournal, SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

fn queries(table: &str) -> BTreeMap<String, String> {
    let q = |name: &str, sql: &str| (name.to_owned(), sql.replace("items", table));
    BTreeMap::from([
        q(
            "shop/add",
            "INSERT INTO items (id, name, cents) VALUES (:id, :name, :cents) RETURNING id",
        ),
        q(
            "shop/list",
            "SELECT id, name, cents FROM items -- :ignored\n WHERE (:name IS NULL OR name = :name) ORDER BY id",
        ),
        q(
            "shop/rename",
            "UPDATE items SET name = :name WHERE id = :id",
        ),
    ])
}

fn workflow(steps: &Value) -> Workflow {
    serde_json::from_value(json!({ "name": "shop", "version": "1.0.0", "steps": steps })).unwrap()
}

fn step(name: &str, node: &str, query: &str, params: &Value) -> Value {
    json!({ "name": name, "node": node, "inputs": { "query": query, "params": params } })
}

fn engine(store: &Arc<SqlStore>, table: &str, wf: Workflow) -> Result<Engine, String> {
    EngineBuilder::new()
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .sql(Arc::clone(store) as Arc<dyn SqlGateway>)
        .queries(queries(table))
        .workflow("workflows/shop@1", wf)
        .build()
        .map(|(engine, _)| engine)
        .map_err(|p| p.join("\n"))
}

async fn scenarios(store: Arc<SqlStore>, table: &str) {
    let ddl =
        format!("CREATE TABLE {table} (id TEXT PRIMARY KEY, name TEXT NOT NULL, cents BIGINT)");
    store
        .run(&[SqlStatement {
            sql: ddl,
            params: vec![],
            expect: None,
        }])
        .await
        .unwrap();
    let add = |id: &str, name: &str| {
        step(
            id,
            "db/write@1",
            "shop/add",
            &json!({ "id": id, "name": name, "cents": 150 }),
        )
    };
    let mut wf = workflow(&json!([
        add("a", "pen"),
        add("b", "ink"),
        step(
            "all",
            "db/query@1",
            "shop/list",
            &json!({ "name": "${request.body.name}" })
        ),
        step("pens", "db/query@1", "shop/list", &json!({ "name": "pen" })),
    ]));
    wf.result = Some(json!({ "all": "${all.rows}", "pens": "${pens.rows}", "added": "${a.rows}" }));
    let out = engine(&store, table, wf)
        .unwrap()
        .call("workflows/shop@1", json!({ "body": {} }))
        .await
        .unwrap();
    assert_eq!(out["added"], json!([{ "id": "a" }]));
    assert_eq!(out["all"].as_array().map(Vec::len), Some(2), "{out}");
    assert_eq!(
        out["pens"],
        json!([{ "id": "a", "name": "pen", "cents": 150 }])
    );
    guards(&store, table).await;
}

async fn guards(store: &Arc<SqlStore>, table: &str) {
    // `expect` guards a write: no row with that id, so the write rolls back and fails.
    let mut rename = step(
        "rename",
        "db/write@1",
        "shop/rename",
        &json!({ "id": "zz", "name": "x" }),
    );
    rename["inputs"]["expect"] = json!(1);
    let err = engine(store, table, workflow(&json!([rename])))
        .unwrap()
        .call("workflows/shop@1", json!({}))
        .await
        .unwrap_err();
    assert_eq!(err.code, "sql_expect_failed", "{}", err.message);

    // A read never writes.
    let sneaky = step(
        "w",
        "db/query@1",
        "shop/rename",
        &json!({ "id": "a", "name": "x" }),
    );
    let refused = engine(store, table, workflow(&json!([sneaky])))
        .unwrap()
        .call("workflows/shop@1", json!({}))
        .await;
    assert!(refused.is_err(), "a db/query@1 step wrote: {refused:?}");
}

#[test]
fn a_step_that_misuses_a_query_is_refused_before_any_run() {
    let store_less = |steps: &Value| {
        EngineBuilder::new()
            .queries(queries("items"))
            .workflow("workflows/shop@1", workflow(steps))
            .build()
            .err()
            .unwrap_or_default()
            .join("\n")
    };
    let problems = store_less(&json!([
        step("a", "db/query@1", "shop/nope", &json!({})),
        step("b", "db/query@1", "shop/list", &json!({ "nmae": "x" })),
    ]));
    for expected in [
        "there is no queries/shop/nope.sql",
        "missing [\"name\"], unknown [\"nmae\"]",
    ] {
        assert!(
            problems.contains(expected),
            "{expected} not in:\n{problems}"
        );
    }
    let mut numbered = queries("items");
    numbered.insert(
        "bad".to_owned(),
        "SELECT * FROM items WHERE id = $1".to_owned(),
    );
    let problems = EngineBuilder::new()
        .queries(numbered)
        .build()
        .err()
        .unwrap_or_default();
    assert!(
        problems
            .iter()
            .any(|p| p.contains("queries/bad.sql: Use :name")),
        "{problems:?}"
    );
}

fn unique(tag: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    format!("items_{tag}_{}", nanos.as_nanos() % 1_000_000_000)
}

#[tokio::test]
async fn named_queries_read_write_and_guard_on_sqlite() {
    scenarios(
        Arc::new(SqlStore::in_memory_sqlite().await.unwrap()),
        &unique("sq"),
    )
    .await;
}

#[tokio::test]
async fn named_queries_read_write_and_guard_on_postgres() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    scenarios(
        Arc::new(SqlStore::connect(&dsn).await.unwrap()),
        &unique("pg"),
    )
    .await;
}
