//! `ctx.sql` (ADR 0020): Node.js, Bun and Python handlers run parameterized SQL on the host's
//! `SqlStore`, only when their contract declares `effects: ["db"]`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use blok_domain::{JsonSchema, NodeContract};
use blok_engine::{EngineBuilder, SqlGateway};
use blok_store_sql::SqlStore;
use blok_triggers::{LocalScriptNodeHandler, LocalWorkerKind, LocalWorkerPool};
use serde_json::{Value, json};

const KV_JS: &str = r#"
export default async function execute(input, ctx) {
  await ctx.sql([
    { sql: "CREATE TABLE IF NOT EXISTS kv (k TEXT PRIMARY KEY, v BIGINT NOT NULL)" },
    { sql: "INSERT INTO kv (k, v) VALUES ($1, $2)", params: [input.k, input.v] },
  ]);
  let duplicate = "none";
  try {
    await ctx.sql("INSERT INTO kv (k, v) VALUES ($1, $2)", [input.k, 0]);
  } catch (err) {
    duplicate = err.code;
  }
  const { rows } = await ctx.sql("SELECT k, v FROM kv WHERE v >= $1 ORDER BY k", [0]);
  return { rows, duplicate };
}
"#;

const COUNT_PY: &str = r#"
def execute(input, ctx):
    result = ctx["sql"]("SELECT COUNT(*) AS n FROM kv WHERE v >= $1", [input["min"]])
    return {"n": result["rows"][0]["n"]}
"#;

const UNDECLARED_JS: &str = r#"
export default async function execute(input, ctx) {
  try {
    await ctx.sql("SELECT COUNT(*) AS n FROM kv");
    return { code: "allowed" };
  } catch (err) {
    return { code: err.code };
  }
}
"#;

fn contract(id: &str, effects: &[&str]) -> NodeContract {
    let mut c = NodeContract::new(
        id,
        JsonSchema::object(BTreeMap::new(), vec![]),
        JsonSchema::object(BTreeMap::new(), vec![]),
    );
    c.effects = effects.iter().map(|e| (*e).to_owned()).collect();
    c
}

fn write(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

#[tokio::test]
async fn handlers_in_node_bun_and_python_share_the_host_database_only_with_effect_db() {
    let dir = std::env::temp_dir().join(format!("blok-ctx-sql-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let kv = write(&dir, "kv.mjs", KV_JS);
    let count = write(&dir, "count.py", COUNT_PY);
    let undeclared = write(&dir, "undeclared.mjs", UNDECLARED_JS);

    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let pool = Arc::new(LocalWorkerPool::new());
    let local = |id: &str, effects: &[&str], kind: LocalWorkerKind, path: &PathBuf| {
        Arc::new(LocalScriptNodeHandler::new(
            contract(id, effects),
            Arc::new(kind.launch()),
            path.clone(),
            Arc::clone(&pool),
        ))
    };
    let (engine, _) = EngineBuilder::new()
        .sql(Arc::clone(&store) as Arc<dyn SqlGateway>)
        .node(local("t/kv-node@1", &["db"], LocalWorkerKind::NodeJs, &kv))
        .node(local("t/kv-bun@1", &["db"], LocalWorkerKind::Bun, &kv))
        .node(local(
            "t/count@1",
            &["db"],
            LocalWorkerKind::Python3,
            &count,
        ))
        .node(local(
            "t/undeclared@1",
            &["network"],
            LocalWorkerKind::NodeJs,
            &undeclared,
        ))
        .build()
        .unwrap();

    let node = engine
        .call("t/kv-node@1", json!({ "k": "a", "v": 1 }))
        .await
        .unwrap();
    assert_eq!(node["rows"], json!([{ "k": "a", "v": 1 }]));
    assert_eq!(node["duplicate"], "sql_error");

    let bun = engine
        .call("t/kv-bun@1", json!({ "k": "b", "v": 2 }))
        .await
        .unwrap();
    assert_eq!(
        bun["rows"],
        json!([{ "k": "a", "v": 1 }, { "k": "b", "v": 2 }])
    );

    let py = engine.call("t/count@1", json!({ "min": 0 })).await.unwrap();
    assert_eq!(py["n"], 2);

    let denied = engine.call("t/undeclared@1", json!({})).await.unwrap();
    assert_eq!(denied["code"], "capability_denied");

    // The rows are in the host's store, not in a file next to the handlers.
    let rows = store
        .run(&[serde_json::from_value(json!({ "sql": "SELECT k FROM kv ORDER BY k" })).unwrap()])
        .await
        .unwrap();
    let keys: Vec<Value> = rows[0].rows.iter().map(|r| r["k"].clone()).collect();
    assert_eq!(keys, vec![json!("a"), json!("b")]);
    let _ = std::fs::remove_dir_all(&dir);
}
