//! Shared steps of the `polyglot_deps_<lang>` tests (ADR 0042): a one-node project whose contract
//! declares one package, refused until `deps::lock` writes `locks/<slug>/`, then built, called and
//! refused again once the contract names another version.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use blok_domain::{JsonSchema, NodeContract};
use blok_engine::EngineBuilder;
use blok_triggers::polyglot::deps;
use blok_triggers::{
    LocalScriptNodeHandler, LocalWorkerPool, PolyHandler, PolyLang, PolyglotWorkers,
    polyglot_required,
};
use serde_json::json;

const NODE_ID: &str = "demo/greet@1";

/// One language's case: its handler file, the toolchain probe, the package (name, version, another
/// version), the lock files expected under `locks/<slug>/`, and the call's input and `id` output.
pub struct Case {
    pub lang: PolyLang,
    pub file: &'static str,
    pub source: &'static str,
    pub probe: (&'static str, &'static str),
    pub package: (&'static str, &'static str, &'static str),
    pub lock_files: &'static [&'static str],
    pub input: &'static str,
    pub expected: &'static str,
}

fn skip(lang: &str, why: &str) {
    assert!(!polyglot_required(lang), "{lang} is required but {why}");
    eprintln!("skip {lang}: {why}");
}

fn ready(case: &Case) -> bool {
    let slug = case.lang.slug();
    if std::env::var("BLOK_POLYGLOT_E2E").as_deref() != Ok("1") {
        skip(slug, "compiled workers are off (set BLOK_POLYGLOT_E2E=1)");
        return false;
    }
    let (tool, arg) = case.probe;
    let ok = std::process::Command::new(blok_triggers::tool_binary(tool))
        .arg(arg)
        .output()
        .is_ok_and(|out| out.status.success());
    if !ok {
        skip(slug, &format!("{tool} is not installed"));
    }
    ok
}

fn write_contract(node_dir: &Path, case: &Case, version: &str) {
    let (name, _, _) = case.package;
    let contract = json!({
        "id": NODE_ID,
        "input": { "type": "object" },
        "output": { "type": "object", "additionalProperties": false },
        "uses": { "packages": { name: version } }
    });
    std::fs::write(
        node_dir.join("greet.contract.json"),
        serde_json::to_string_pretty(&contract).unwrap(),
    )
    .unwrap();
}

async fn build(dir: &Path, handlers: &[PolyHandler], lang: PolyLang) -> Result<(), String> {
    PolyglotWorkers::new(dir, handlers.to_vec())
        .launch(lang)
        .await
        .map(|_| ())
        .map_err(|err| err.code)
}

/// Builds the project's worker of the handler's language and calls the node once.
async fn call(
    dir: &Path,
    handlers: &[PolyHandler],
    path: std::path::PathBuf,
    input: &str,
) -> serde_json::Value {
    let lang = handlers[0].lang;
    let launch = PolyglotWorkers::new(dir, handlers.to_vec())
        .launch(lang)
        .await
        .unwrap();
    let mut output = BTreeMap::new();
    output.insert("id".to_owned(), JsonSchema::kind("string"));
    let contract = NodeContract::new(
        NODE_ID,
        JsonSchema::kind("object"),
        JsonSchema::object(output, vec!["id".to_owned()]).closed(),
    );
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(LocalScriptNodeHandler::new(
            contract,
            launch,
            path,
            Arc::new(LocalWorkerPool::new()),
        )))
        .build()
        .unwrap();
    engine
        .call(NODE_ID, json!({ "name": input }))
        .await
        .unwrap()
}

pub async fn prove(case: Case) {
    if !ready(&case) {
        return;
    }
    let lang = case.lang;
    let (name, version, other) = case.package;
    let dir =
        std::env::temp_dir().join(format!("blok-deps-{}-{}", lang.slug(), std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let node_dir = dir.join("nodes/v1/greet");
    std::fs::create_dir_all(&node_dir).unwrap();
    write_contract(&node_dir, &case, version);
    let path = node_dir.join(case.file);
    std::fs::write(&path, case.source).unwrap();
    let handlers = vec![PolyHandler {
        lang,
        node_id: NODE_ID.to_owned(),
        path: path.clone(),
        types: None,
    }];

    assert_eq!(
        build(&dir, &handlers, lang).await,
        Err("deps_not_locked".to_owned())
    );

    let uses = deps::uses_of(&handlers).unwrap();
    let wanted = deps::wanted(&handlers, &uses)
        .unwrap()
        .remove(&lang)
        .unwrap();
    assert_eq!(wanted[0].name, name);
    let refs: Vec<&PolyHandler> = handlers.iter().collect();
    deps::lock(&dir, lang, &refs, &wanted).await.unwrap();
    let locks = deps::locks_dir(&dir, lang);
    for file in case.lock_files.iter().chain([&deps::STAMP_FILE]) {
        assert!(locks.join(file).is_file(), "locks/{}/{file}", lang.slug());
    }
    assert_eq!(
        deps::lock_state(&dir, lang, &wanted),
        deps::LockState::Fresh
    );

    let out = call(&dir, &handlers, path, case.input).await;
    assert_eq!(out["id"], case.expected, "{} output", lang.slug());

    write_contract(&node_dir, &case, other);
    assert_eq!(
        build(&dir, &handlers, lang).await,
        Err("deps_not_locked".to_owned())
    );
    let _ = std::fs::remove_dir_all(&dir);
}
