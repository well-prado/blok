#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_domain::{BlokError, ConnectionRequirement, JsonSchema, NodeContract, Workflow};
use blok_engine::{
    CallOptions, EngineBuilder, MemorySecretStore, NodeContext, NodeHandler, SecretReader,
    SecretStore, SqlGateway, SqlStatement,
};
use blok_store_sql::SqlStore;
use serde_json::{Map, Value, json};

use super::db::{Chain, DbStore};
use super::seal::Keyring;
use super::*;
use crate::project::{ConnectionStoreKind, ProjectConnectionsConfig};

pub(super) const KEY: [u8; 32] = [42; 32];

/// A database of the test's own: `SQLite`, or with `BLOK_TEST_POSTGRES_URL` (a login that may
/// CREATE DATABASE) a new one on that server.
pub(super) async fn database(label: &str) -> Arc<SqlStore> {
    let id = format!("{label}-{}-{}", std::process::id(), db::now_ms());
    if let Ok(server) = std::env::var("BLOK_TEST_POSTGRES_URL") {
        let name = format!("blok_secrets_{}", id.replace('-', "_"));
        let scratch = blok_store_sql::ScratchDatabase::create(&server, &name)
            .await
            .unwrap();
        return Arc::new(SqlStore::connect(scratch.url()).await.unwrap());
    }
    let dir = std::env::temp_dir().join(format!("blok-secrets-{id}"));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("app.sqlite");
    Arc::new(
        SqlStore::connect(&format!("sqlite://{}?mode=rwc", path.display()))
            .await
            .unwrap(),
    )
}

fn store_on(sql: &Arc<SqlStore>) -> DbStore {
    DbStore::new(
        Arc::clone(sql) as Arc<dyn SqlGateway>,
        Keyring::single(KEY),
        "replica-a".to_owned(),
    )
}

fn fields(key: &str) -> Map<String, Value> {
    let Value::Object(map) = json!({ "apiKey": key }) else {
        unreachable!()
    };
    map
}

pub(super) fn reader(run: &str) -> SecretReader {
    SecretReader {
        run_id: Some(run.to_owned()),
        step: Some("use".to_owned()),
        node: "demo/use@1".to_owned(),
    }
}

pub(super) async fn exec(
    sql: &Arc<SqlStore>,
    text: &str,
    params: Vec<Value>,
) -> Result<(), BlokError> {
    let statement = SqlStatement {
        sql: text.to_owned(),
        params,
        expect: None,
    };
    sql.run(&[statement]).await.map(drop)
}

/// A node that answers with the `apiKey` of its `api` connection.
struct UseNode(NodeContract);

#[async_trait]
impl NodeHandler for UseNode {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let key = ctx
            .connection("api", "apiKey")
            .ok_or_else(|| BlokError::unexpected("no key", "demo/use@1"))?;
        Ok(json!({ "key": key }))
    }
}

fn use_node() -> UseNode {
    let mut props = BTreeMap::new();
    props.insert("key".to_owned(), JsonSchema::kind("string"));
    let mut c = NodeContract::new(
        "demo/use@1",
        JsonSchema::object(BTreeMap::new(), vec![]),
        JsonSchema::object(props, vec!["key".to_owned()]).closed(),
    );
    c.connections.insert(
        "api".to_owned(),
        ConnectionRequirement {
            provider: "vendor".to_owned(),
            optional: false,
        },
    );
    UseNode(c)
}

fn use_workflow() -> Workflow {
    serde_json::from_value(json!({
        "name": "Use",
        "version": "1.0.0",
        "steps": [{ "name": "use", "node": "demo/use@1", "inputs": {}, "connect": { "api": "vendor-rot" } }],
        "result": { "key": "${use.key}" }
    }))
    .unwrap()
}

#[tokio::test]
async fn rotation_reaches_a_running_workflow_within_the_cache_age_and_no_step_fails() {
    let sql = database("rotate").await;
    let store = store_on(&sql).without_local_invalidation();
    store
        .rotate("vendor-rot", &fields("sk_old"), "test", 60_000)
        .await
        .unwrap();
    let age = Duration::from_millis(300);
    let secrets = Arc::new(CachedStore::new(
        store_on(&sql),
        age,
        MemorySecretStore::new(),
    ));
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(use_node()))
        .workflow("workflows/use@1", use_workflow())
        .secrets(secrets as Arc<dyn SecretStore>)
        .build()
        .unwrap();
    let started = Instant::now();
    let mut rotated_at = None;
    let mut seen = Vec::new();
    for i in 0..80 {
        if i == 20 {
            // Another process (`blokctl connection rotate`): this one's cache is not told.
            store
                .rotate("vendor-rot", &fields("sk_new"), "test", 60_000)
                .await
                .unwrap();
            rotated_at = Some(started.elapsed());
        }
        let options = CallOptions {
            run_id: Some(format!("run_{i}")),
            ..CallOptions::default()
        };
        let out = engine
            .call_with_options("workflows/use@1", json!({}), options)
            .await
            .expect("no step fails during a rotation");
        seen.push((started.elapsed(), out["key"].as_str().unwrap().to_owned()));
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    let rotated_at = rotated_at.unwrap();
    for (at, key) in &seen {
        if *at < rotated_at {
            assert_eq!(key, "sk_old");
        }
        if *at > rotated_at + age + Duration::from_millis(50) {
            assert_eq!(key, "sk_new", "the new value arrives within the cache age");
        }
    }
    assert!(seen.iter().any(|(_, k)| k == "sk_new"));
    // Each resolution (not each use) is logged, with its run and step.
    let reads = store.rows(Chain::Reads, None).await.unwrap();
    assert!(
        reads.len() >= 2 && reads.len() < seen.len(),
        "{}",
        reads.len()
    );
    assert_eq!(reads[0]["reader"], json!("run_0:use"));
    assert_eq!(reads[0]["replica"], json!("replica-a"));
    assert!(reads.iter().any(|r| r["version"] == json!(2)));
    assert!(store.verify(Chain::Reads).await.unwrap().is_ok());
    assert!(store.verify(Chain::Audit).await.unwrap().is_ok());
}

#[tokio::test]
async fn a_value_copied_into_another_version_row_does_not_open() {
    let sql = database("copy").await;
    let store = store_on(&sql);
    store
        .rotate("vendor", &fields("sk_1"), "test", 0)
        .await
        .unwrap();
    store
        .rotate("vendor", &fields("sk_2"), "test", 0)
        .await
        .unwrap();
    // Copy version 1's ciphertext over version 2's (and fix the audit's hash would need the key).
    exec(
        &sql,
        "UPDATE blok_secret_versions SET sealed = (SELECT sealed FROM blok_secret_versions WHERE name = 'vendor' AND version = 1) WHERE name = 'vendor' AND version = 2",
        vec![],
    )
    .await
    .unwrap();
    let sealed_v1 = store.rows(Chain::Audit, None).await.unwrap();
    assert_ne!(sealed_v1.len(), 0);
    // Version 2 no longer opens; version 1 is retiring, so nothing active is served.
    assert_eq!(store.current("vendor").await.unwrap(), None);
    // Even with the audit's hash matching, the associated data refuses it: open directly.
    let rows = store.versions("vendor").await.unwrap();
    assert!(rows.iter().all(|r| !r.served || r.version == 1), "{rows:?}");
    let ring = Keyring::single(KEY);
    let v1 = ring.seal("{\"apiKey\":\"x\"}", "vendor", 1).unwrap();
    assert!(ring.open(&v1, "vendor", 2).is_none());
    assert!(ring.open(&v1, "other", 1).is_none());
}

#[tokio::test]
async fn a_version_row_inserted_by_hand_is_never_served() {
    let sql = database("hand").await;
    let store = store_on(&sql);
    store
        .rotate("vendor", &fields("sk_api"), "test", 0)
        .await
        .unwrap();
    // The 2026-12-19 incident: a newer version written straight into the table. Even sealed
    // correctly (the operator holds the key), it has no audited write.
    let sealed = Keyring::single(KEY)
        .seal("{\"apiKey\":\"sk_hand\"}", "vendor", 2)
        .unwrap();
    exec(
        &sql,
        "INSERT INTO blok_secret_versions (name, version, sealed, state, created_by, created_at_ms) VALUES ('vendor', 2, $1, 'active', 'ops', 0)",
        vec![json!(sealed)],
    )
    .await
    .unwrap();
    // A forged audit row without the chain key does not help either.
    exec(
        &sql,
        "INSERT INTO blok_secret_audit (id, at_ms, action, name, version, actor, sealed_hash, prev_hash, hash) VALUES (999, 0, 'write', 'vendor', 2, 'ops', $1, 'forged', 'forged')",
        vec![json!(seal::sha256_hex(&sealed))],
    )
    .await
    .unwrap();
    let current = store.current("vendor").await.unwrap().unwrap();
    assert_eq!(current.version, 1);
    assert_eq!(current.fields["apiKey"], "sk_api");
    let versions = store.versions("vendor").await.unwrap();
    assert!(!versions.iter().find(|v| v.version == 2).unwrap().served);
    // And the forged row breaks the audit chain.
    assert!(store.verify(Chain::Audit).await.unwrap().is_err());
}

async fn drop_trigger(sql: &Arc<SqlStore>, table: &str, what: &str) {
    let text = if sql.is_postgres() {
        format!("DROP TRIGGER {table}_append_only ON {table}")
    } else {
        format!("DROP TRIGGER {table}_{what}")
    };
    exec(sql, &text, vec![]).await.unwrap();
}

#[tokio::test]
async fn the_logs_are_append_only_and_verify_finds_an_edited_or_removed_row() {
    let sql = database("chain").await;
    let store = store_on(&sql);
    store
        .rotate("vendor", &fields("a"), "test", 0)
        .await
        .unwrap();
    store
        .rotate("vendor", &fields("b"), "test", 0)
        .await
        .unwrap();
    for run in ["r1", "r2", "r3"] {
        store.fetch("vendor", &reader(run)).await.unwrap();
    }
    assert_eq!(store.verify(Chain::Reads).await.unwrap(), Ok(3));
    assert!(store.verify(Chain::Audit).await.unwrap().is_ok());
    // The triggers refuse UPDATE and DELETE.
    let edit = "UPDATE blok_secret_reads SET reader = 'nobody' WHERE id = 2";
    assert!(exec(&sql, edit, vec![]).await.is_err());
    assert!(
        exec(&sql, "DELETE FROM blok_secret_audit WHERE id = 1", vec![])
            .await
            .is_err()
    );
    // Someone who drops the triggers can edit; the chain shows it.
    drop_trigger(&sql, "blok_secret_reads", "no_update").await;
    exec(&sql, edit, vec![]).await.unwrap();
    let broken = store.verify(Chain::Reads).await.unwrap().unwrap_err();
    assert!(broken.contains("row 2 was changed"), "{broken}");
    drop_trigger(&sql, "blok_secret_audit", "no_delete").await;
    exec(&sql, "DELETE FROM blok_secret_audit WHERE id = 2", vec![])
        .await
        .unwrap();
    let broken = store.verify(Chain::Audit).await.unwrap().unwrap_err();
    assert!(broken.contains("row 2 missing"), "{broken}");
}

#[tokio::test]
async fn destroy_wipes_a_retired_version_and_refuses_the_active_one() {
    let sql = database("destroy").await;
    let store = store_on(&sql);
    store
        .rotate("vendor", &fields("a"), "test", 0)
        .await
        .unwrap();
    store
        .rotate("vendor", &fields("b"), "test", 0)
        .await
        .unwrap();
    assert_eq!(
        store.destroy("vendor", 2, "test").await.unwrap_err().code,
        "conflict"
    );
    assert_eq!(
        store.destroy("vendor", 9, "test").await.unwrap_err().code,
        "not_found"
    );
    assert_eq!(
        store.sweep("test").await.unwrap(),
        1,
        "grace 0: v1 retires at once"
    );
    store.destroy("vendor", 1, "test").await.unwrap();
    let versions = store.versions("vendor").await.unwrap();
    let v1 = versions.iter().find(|v| v.version == 1).unwrap();
    assert_eq!(v1.state, "destroyed");
    let left = sql
        .run(&[SqlStatement {
            sql: "SELECT sealed FROM blok_secret_versions WHERE version = 1".to_owned(),
            params: vec![],
            expect: None,
        }])
        .await
        .unwrap();
    assert_eq!(left[0].rows[0]["sealed"], Value::Null);
    assert_eq!(
        store.current("vendor").await.unwrap().unwrap().fields["apiKey"],
        "b"
    );
    let actions: Vec<Value> = store
        .rows(Chain::Audit, None)
        .await
        .unwrap()
        .iter()
        .map(|r| r["action"].clone())
        .collect();
    assert_eq!(
        actions,
        vec![
            json!("write"),
            json!("retiring"),
            json!("write"),
            json!("retire"),
            json!("destroy")
        ]
    );
    assert!(store.verify(Chain::Audit).await.unwrap().is_ok());
}

#[tokio::test]
async fn retention_cuts_the_read_log_and_the_chain_still_verifies() {
    let sql = database("retention").await;
    let store = store_on(&sql);
    store
        .rotate("vendor", &fields("a"), "test", 0)
        .await
        .unwrap();
    for run in ["r1", "r2", "r3"] {
        store.fetch("vendor", &reader(run)).await.unwrap();
    }
    assert_eq!(
        store.prune_reads(db::now_ms() + 1, "test").await.unwrap(),
        3
    );
    store.fetch("vendor", &reader("r4")).await.unwrap();
    assert_eq!(store.verify(Chain::Reads).await.unwrap(), Ok(1));
    let reads = store.rows(Chain::Reads, None).await.unwrap();
    assert_eq!(reads[0]["id"], json!(4));
}

#[tokio::test]
async fn a_name_the_db_store_lacks_comes_from_env() {
    let sql = database("fallback").await;
    let mut env = MemorySecretStore::new();
    env.insert(
        "jwt",
        BTreeMap::from([("secret".to_owned(), "s".to_owned())]),
    );
    let store = CachedStore::new(store_on(&sql), DEFAULT_CACHE, env);
    let got = store.resolve_for_step("jwt", &reader("r")).await.unwrap();
    assert_eq!(got.unwrap()["secret"], "s");
    assert!(
        store
            .resolve_for_step("nope", &reader("r"))
            .await
            .unwrap()
            .is_none()
    );
}

async fn opened(
    config: &ProjectConnectionsConfig,
    env_store: MemorySecretStore,
) -> Result<Connections, BlokError> {
    build(Sources {
        project_dir: Path::new("."),
        config,
        env_store,
        sql: None,
        dev: false,
        file: None,
    })
    .await
}

#[tokio::test]
async fn the_env_store_is_unchanged() {
    let mut env = MemorySecretStore::new();
    env.insert(
        "stripe",
        BTreeMap::from([("apiKey".to_owned(), "sk".to_owned())]),
    );
    let config = ProjectConnectionsConfig::default();
    let store = opened(&config, env.clone()).await.unwrap().store;
    assert_eq!(
        store.resolve_connection("stripe"),
        env.resolve_connection("stripe")
    );
    let per_step = store
        .resolve_for_step("stripe", &reader("r"))
        .await
        .unwrap();
    assert_eq!(per_step, env.resolve_connection("stripe"));
    let db = ProjectConnectionsConfig {
        store: Some(ConnectionStoreKind::Db),
        ..ProjectConnectionsConfig::default()
    };
    let Err(err) = opened(&db, env).await else {
        panic!("db without a database must fail");
    };
    assert_eq!(err.code, "connection_store_unavailable");
}

/// A control plane answering the runtime connections contract.
mod mock {
    use super::*;
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::get;
    use axum::{Json, Router};
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct Plane {
        pub version: AtomicU32,
        pub hits: AtomicU32,
        pub fail: std::sync::atomic::AtomicBool,
        pub readers: Mutex<Vec<(String, String)>>,
    }

    fn one(plane: &Plane, name: &str) -> Value {
        let v = plane.version.load(Ordering::SeqCst);
        json!({ "name": name, "version": v, "fields": { "apiKey": format!("sk_v{v}") } })
    }

    async fn list(
        State(plane): State<Arc<Plane>>,
        headers: HeaderMap,
    ) -> (StatusCode, Json<Value>) {
        if headers.get("authorization").and_then(|h| h.to_str().ok()) != Some("Bearer tok") {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "unauthorized" })),
            );
        }
        (
            StatusCode::OK,
            Json(json!({ "connections": [one(&plane, "cloud-vendor")] })),
        )
    }

    async fn get_one(
        State(plane): State<Arc<Plane>>,
        Path(name): Path<String>,
        headers: HeaderMap,
    ) -> (StatusCode, Json<Value>) {
        plane.hits.fetch_add(1, Ordering::SeqCst);
        if plane.fail.load(Ordering::SeqCst) {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": "down" })),
            );
        }
        if headers.get("authorization").and_then(|h| h.to_str().ok()) != Some("Bearer tok") {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "unauthorized" })),
            );
        }
        let header = |n: &str| {
            headers
                .get(n)
                .and_then(|h| h.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        };
        plane
            .readers
            .lock()
            .unwrap()
            .push((header("x-blok-reader"), header("x-blok-replica")));
        if name != "cloud-vendor" {
            return (StatusCode::NOT_FOUND, Json(json!({ "error": "not_found" })));
        }
        (StatusCode::OK, Json(one(&plane, &name)))
    }

    pub async fn start() -> (String, Arc<Plane>) {
        let plane = Arc::new(Plane::default());
        plane.version.store(1, Ordering::SeqCst);
        let app = Router::new()
            .route("/v1/runtime/connections", get(list))
            .route("/v1/runtime/connections/:name", get(get_one))
            .with_state(Arc::clone(&plane));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (format!("http://{addr}"), plane)
    }
}

#[tokio::test]
async fn the_cloud_store_fetches_through_its_cache_and_falls_back_to_env_on_404() {
    let (base, plane) = mock::start().await;
    let backend = cloud::CloudStore::new(&base, "tok", "replica-b".to_owned()).unwrap();
    let primed = backend.list().await.unwrap();
    assert_eq!(primed[0].1.fields["apiKey"], "sk_v1");
    let mut env = MemorySecretStore::new();
    env.insert(
        "pinned",
        BTreeMap::from([("apiKey".to_owned(), "sk_pinned".to_owned())]),
    );
    let store = CachedStore::new(backend, Duration::from_millis(200), env);
    let key = |m: Option<BTreeMap<String, String>>| m.unwrap()["apiKey"].clone();

    assert_eq!(
        key(store
            .resolve_for_step("cloud-vendor", &reader("r1"))
            .await
            .unwrap()),
        "sk_v1"
    );
    assert_eq!(
        key(store
            .resolve_for_step("cloud-vendor", &reader("r2"))
            .await
            .unwrap()),
        "sk_v1"
    );
    assert_eq!(
        plane.hits.load(Ordering::SeqCst),
        1,
        "the second step is a cache hit"
    );
    assert_eq!(
        plane.readers.lock().unwrap()[0],
        ("r1:use".to_owned(), "replica-b".to_owned())
    );

    // Rotated on the control plane: seen once the cache age passes, without a restart.
    plane.version.store(2, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        key(store
            .resolve_for_step("cloud-vendor", &reader("r3"))
            .await
            .unwrap()),
        "sk_v2"
    );

    // 404: a pinned connection still comes from env.
    assert_eq!(
        key(store
            .resolve_for_step("pinned", &reader("r4"))
            .await
            .unwrap()),
        "sk_pinned"
    );
    assert!(
        store
            .resolve_for_step("absent", &reader("r5"))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn the_cloud_store_keeps_its_last_value_through_an_outage() {
    let (base, plane) = mock::start().await;
    let backend = cloud::CloudStore::new(&base, "tok", "replica-c".to_owned()).unwrap();
    let store = CachedStore::new(
        backend,
        Duration::from_millis(100),
        MemorySecretStore::new(),
    );
    let got = store
        .resolve_for_step("cloud-vendor", &reader("r1"))
        .await
        .unwrap();
    assert_eq!(got.unwrap()["apiKey"], "sk_v1");
    // The control plane down: the last value keeps serving; a name never fetched fails retryably.
    plane.fail.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let got = store
        .resolve_for_step("cloud-vendor", &reader("r2"))
        .await
        .unwrap();
    assert_eq!(got.unwrap()["apiKey"], "sk_v1");
    let err = store
        .resolve_for_step("never", &reader("r3"))
        .await
        .unwrap_err();
    assert_eq!(err.code, "connection_store_unavailable");
    assert!(err.retryable);
    // A wrong token is an outage, not an absence.
    plane.fail.store(false, Ordering::SeqCst);
    let wrong = cloud::CloudStore::new(&base, "bad", "x".to_owned()).unwrap();
    assert!(wrong.list().await.is_err());
}

#[tokio::test]
async fn an_invalidation_drops_a_cached_value_at_once() {
    let sql = database("notify").await;
    let store = store_on(&sql);
    store
        .rotate("vendor-n", &fields("a"), "test", 0)
        .await
        .unwrap();
    let cached = CachedStore::new(
        store_on(&sql),
        Duration::from_hours(1),
        MemorySecretStore::new(),
    );
    let key = |m: Option<BTreeMap<String, String>>| m.unwrap()["apiKey"].clone();
    assert_eq!(
        key(cached
            .resolve_for_step("vendor-n", &reader("r"))
            .await
            .unwrap()),
        "a"
    );
    // A write through the store in this process invalidates (NOTIFY does it across replicas).
    store
        .rotate("vendor-n", &fields("b"), "test", 0)
        .await
        .unwrap();
    assert_eq!(
        key(cached
            .resolve_for_step("vendor-n", &reader("r"))
            .await
            .unwrap()),
        "b"
    );
}

/// `cargo test -p blok-cli --lib connection_store::tests::read_latency -- --ignored --nocapture`:
/// the numbers in docs/benchmarks/secrets.md.
#[tokio::test]
#[ignore = "benchmark"]
async fn read_latency() {
    let sql = database("bench").await;
    let store = store_on(&sql);
    store
        .rotate("bench", &fields("sk"), "test", 0)
        .await
        .unwrap();
    let cached = CachedStore::new(
        store_on(&sql),
        Duration::from_hours(1),
        MemorySecretStore::new(),
    );
    let uncached = CachedStore::new(store_on(&sql), Duration::ZERO, MemorySecretStore::new());
    let (plane_base, _plane) = mock::start().await;
    let cloud = CachedStore::new(
        cloud::CloudStore::new(&plane_base, "tok", "bench".to_owned()).unwrap(),
        Duration::ZERO,
        MemorySecretStore::new(),
    );
    cached
        .resolve_for_step("bench", &reader("warm"))
        .await
        .unwrap();
    let measure = |label: &'static str, n: u32, times: &mut Vec<Duration>| {
        times.sort();
        let p = |q: usize| times[(times.len() * q / 100).min(times.len() - 1)];
        println!(
            "{label:<28} n={n:<6} p50={:>9.1?} p99={:>9.1?}",
            p(50),
            p(99)
        );
    };
    for (label, store, n) in [
        ("cache hit (db)", &cached, 20_000u32),
        ("db resolution (SQLite)", &uncached, 2_000),
    ] {
        let mut times = Vec::new();
        for i in 0..n {
            let t = Instant::now();
            store
                .resolve_for_step("bench", &reader(&format!("r{i}")))
                .await
                .unwrap();
            times.push(t.elapsed());
        }
        measure(label, n, &mut times);
    }
    let mut times = Vec::new();
    for i in 0..2_000u32 {
        let t = Instant::now();
        cloud
            .resolve_for_step("cloud-vendor", &reader(&format!("r{i}")))
            .await
            .unwrap();
        times.push(t.elapsed());
    }
    measure("cloud fetch (loopback mock)", 2_000, &mut times);
}
