//! Shared steps of the third-party package tests (ADR 0042): a project with one node whose
//! contract declares a package, built through the polyglot worker, called, cached, then refused
//! once its contract no longer matches the committed lock.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use blok_domain::{JsonSchema, NodeContract};
use blok_engine::{EngineBuilder, SqlGateway};
use blok_store_sql::SqlStore;
use blok_triggers::polyglot::deps::lock_dir;
use blok_triggers::{
    LocalScriptNodeHandler, LocalWorkerPool, PolyHandler, PolyLang, polyglot_required,
    prepare_poly_workers,
};
use serde_json::{Value, json};

const NODE_ID: &str = "deps/demo@1";

/// One language's case: the handler file, its source, the package entry and the lock it writes.
pub struct Case<'a> {
    pub lang: PolyLang,
    pub file: &'a str,
    pub source: &'a str,
    pub package: (&'a str, &'a str),
    /// A version the lock does not hold, to prove a stale lock fails the build.
    pub other_version: &'a str,
    pub lock: &'a str,
    pub probe: (&'a str, &'a str),
    pub expect: Value,
}

fn ready(case: &Case<'_>) -> bool {
    let slug = case.lang.slug();
    let why = if std::env::var("BLOK_POLYGLOT_E2E").as_deref() == Ok("1") {
        let (name, arg) = case.probe;
        let key = format!("BLOK_{}_BIN", name.to_ascii_uppercase());
        let bin = std::env::var(key).unwrap_or_else(|_| name.to_owned());
        let ok = std::process::Command::new(bin)
            .arg(arg)
            .output()
            .is_ok_and(|out| out.status.success());
        (!ok).then(|| format!("its toolchain is not installed ({name})"))
    } else {
        Some("compiled workers are off (set BLOK_POLYGLOT_E2E=1)".to_owned())
    };
    match why {
        None => true,
        Some(why) => {
            assert!(!polyglot_required(slug), "{slug} is required but {why}");
            eprintln!("skip {slug}: {why}");
            false
        }
    }
}

fn write_contract(node_dir: &Path, name: &str, version: &str) {
    let contract = json!({ "uses": { "packages": { name: version } } });
    std::fs::write(node_dir.join("demo.contract.json"), contract.to_string()).unwrap();
}

fn contract() -> NodeContract {
    NodeContract::new(
        NODE_ID,
        JsonSchema::kind("object"),
        JsonSchema::kind("object"),
    )
}

pub async fn run(case: Case<'_>) {
    if !ready(&case) {
        return;
    }
    let slug = case.lang.slug();
    let dir = std::env::temp_dir().join(format!("blok-deps-{slug}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let node_dir = dir.join("nodes/v1/demo");
    std::fs::create_dir_all(&node_dir).unwrap();
    std::fs::write(node_dir.join(case.file), case.source).unwrap();
    write_contract(&node_dir, case.package.0, case.package.1);
    let path: PathBuf = node_dir.join(case.file);
    let handlers = [PolyHandler {
        lang: case.lang,
        node_id: NODE_ID.to_owned(),
        path: path.clone(),
        types: None,
    }];

    let workers = prepare_poly_workers(&dir, &handlers).await;
    let launch = match workers.get(&case.lang) {
        Some(Ok(launch)) => Arc::clone(launch),
        other => panic!("{slug} worker with a package failed: {other:?}"),
    };
    let lock = lock_dir(&dir, case.lang).join(case.lock);
    assert!(
        lock.is_file(),
        "{slug}: the build must write {}",
        lock.display()
    );

    let started = Instant::now();
    let again = prepare_poly_workers(&dir, &handlers).await;
    assert!(matches!(again.get(&case.lang), Some(Ok(_))), "{again:?}");
    assert!(
        started.elapsed().as_secs() < 10,
        "{slug}: an unchanged build must be cached"
    );

    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let (engine, _) = EngineBuilder::new()
        .sql(store as Arc<dyn SqlGateway>)
        .node(Arc::new(LocalScriptNodeHandler::new(
            contract(),
            launch,
            path,
            Arc::new(LocalWorkerPool::new()),
        )))
        .build()
        .unwrap();
    let out = engine.call(NODE_ID, json!({})).await.unwrap();
    assert_eq!(out, case.expect, "{slug} output through its package");

    write_contract(&node_dir, case.package.0, case.other_version);
    let stale = prepare_poly_workers(&dir, &handlers).await;
    match stale.get(&case.lang) {
        Some(Err(err)) => assert!(
            err.message.contains("blokctl deps lock"),
            "{slug}: a stale lock must say to relock: {err}"
        ),
        other => panic!("{slug}: a contract that no longer matches its lock must fail: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
