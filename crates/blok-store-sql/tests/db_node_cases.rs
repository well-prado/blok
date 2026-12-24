//! Runs the cases of every system node on the project database (`effects: ["db"]` or `["kv"]`: `db/claim@1`,
//! `lock/*`, `limit/check@1`, `once/claim@1`, `counter/incr@1`, `jwt/revoke@1`) from
//! `blok-engine/src/nodes/tests/*.test.json` on a fresh SQLite with the host migrations, the way
//! `blokctl test --builtin` does: the file's `setup`, then each case's, the call, its output as a
//! subset, and its `sql` checks. The engine's own case runner has no database and skips them.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use blok_engine::{
    Clock, EngineBuilder, FixedClock, KvStore, SqlGateway, SqlStatement, SystemClock,
    system_contracts, system_node_tests,
};
use blok_store_sql::{SqlKv, SqlStore};
use serde_json::Value;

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

fn statements(list: Option<&Value>) -> Vec<SqlStatement> {
    list.map(|l| serde_json::from_value(l.clone()).unwrap())
        .unwrap_or_default()
}

/// The case's `"now"`, or the host's clock.
fn clock(case: &Value) -> Arc<dyn Clock> {
    let Some(now) = case.get("now").and_then(Value::as_str) else {
        return Arc::new(SystemClock);
    };
    let at = chrono::DateTime::parse_from_rfc3339(now).unwrap();
    let ms = u64::try_from(at.timestamp_millis()).unwrap();
    Arc::new(FixedClock::new(ms))
}

async fn run_case(
    engine: &blok_engine::Engine,
    store: &SqlStore,
    node: &str,
    case: &Value,
) -> Result<(), String> {
    for statement in statements(case.get("setup")) {
        store.run(&[statement]).await.map_err(|e| e.message)?;
    }
    let got = engine.call(node, case["input"].clone()).await;
    let expect = &case["expect"];
    match (got, expect.get("error").and_then(Value::as_str)) {
        (Err(e), Some(code)) if e.code == code => {}
        (Err(e), _) => return Err(format!("failed with {}: {}", e.code, e.message)),
        (Ok(out), Some(code)) => return Err(format!("expected {code}, got {out}")),
        (Ok(out), None) if subset(&expect["output"], &out) => {}
        (Ok(out), None) => return Err(format!("expected {}, got {out}", expect["output"])),
    }
    for check in expect
        .get("sql")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let statement = SqlStatement {
            sql: check["sql"].as_str().unwrap().to_owned(),
            params: Vec::new(),
            expect: None,
        };
        let rows: Vec<Value> = store.run(&[statement]).await.map_err(|e| e.message)?[0]
            .rows
            .iter()
            .cloned()
            .map(Value::Object)
            .collect();
        let rows = Value::Array(rows);
        if !subset(&check["rows"], &rows) {
            return Err(format!(
                "sql `{}`: expected {}, got {rows}",
                check["sql"], check["rows"]
            ));
        }
    }
    Ok(())
}

#[tokio::test]
async fn every_case_of_the_database_nodes_passes_on_sqlite() {
    let on_db: Vec<String> = system_contracts()
        .into_iter()
        .filter(|c| {
            c.effects
                .iter()
                .any(|e| matches!(e.as_str(), "db" | "db.read" | "kv"))
        })
        .map(|c| c.id)
        .collect();
    let (mut failures, mut count) = (Vec::new(), 0);
    for (name, text) in system_node_tests() {
        let file: Value = serde_json::from_str(text).expect(name);
        let node = file["node"].as_str().expect(name);
        if !on_db.iter().any(|id| id == node) {
            continue;
        }
        let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
        for statement in statements(file.get("setup")) {
            store.run(&[statement]).await.unwrap();
        }
        let kv: Arc<dyn KvStore> = Arc::new(SqlKv::new(Arc::clone(&store), None, 0));
        for case in file["cases"].as_array().expect(name) {
            let (engine, _) = EngineBuilder::new()
                .sql(Arc::clone(&store) as Arc<dyn SqlGateway>)
                .kv(Arc::clone(&kv))
                .clock(clock(case))
                .build()
                .unwrap();
            count += 1;
            if let Err(why) = run_case(&engine, &store, node, case).await {
                failures.push(format!("{name} / {}: {why}", case["name"]));
            }
        }
    }
    assert!(count >= 30, "only {count} cases");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
