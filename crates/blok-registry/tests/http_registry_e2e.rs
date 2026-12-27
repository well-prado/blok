//! E2E tests for all official modular blocks + live HTTP Registry `publish` & `install_remote`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_domain::{NodeContract, Workflow, check_workflows, workflow_id};
use blok_registry::{
    BuiltinCatalogFetcher, HttpRegistryClient, HttpRegistryConfig, PackageFetcher, PackageRef,
    PublishPackageRequest, RemotePackageManifest, add_block, builtin_block_catalog, decode_hex,
    verify_lockfile_integrity, with_features,
};

fn fresh_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-http-reg-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn all_official_modular_blocks_eject_and_pass_static_checker() {
    let dir = fresh_temp_dir("all8");
    let catalog = builtin_block_catalog();
    assert!(catalog.len() >= 9, "{}", catalog.len());

    for template in &catalog {
        let adapter = &template.supported_adapters[0];
        // As `blokctl add block` does without `--with`: no optional feature.
        let template = &with_features(template, adapter, &[]).unwrap();
        let report = add_block(&dir, template, adapter, false).unwrap();
        assert_ne!(report.written_files.len(), 0);
    }

    // Load every ejected contract and workflow and verify 0 static checker problems!
    let mut contracts = BTreeMap::new();
    let mut workflows = Vec::new();
    for entry in walk_json_files(&dir.join("nodes")) {
        if !entry.to_string_lossy().ends_with(".contract.json") {
            continue;
        }
        let c: NodeContract =
            serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
        contracts.insert(c.id.clone(), c);
    }
    let wf_root = dir.join("workflows");
    for entry in walk_json_files(&wf_root) {
        let wf: Workflow = serde_json::from_str(&std::fs::read_to_string(&entry).unwrap()).unwrap();
        let rel = entry.strip_prefix(&wf_root).unwrap().with_extension("");
        let mut parts: Vec<String> = rel
            .components()
            .filter_map(|c| c.as_os_str().to_str().map(str::to_owned))
            .collect();
        if parts.first().is_some_and(|p| p.starts_with('v')) {
            parts.remove(0);
        }
        if parts.len() >= 2 && parts[parts.len() - 1] == parts[parts.len() - 2] {
            parts.pop();
        }
        workflows.push((workflow_id(&parts.join("/"), &wf), wf));
    }

    // Every contract and workflow each block ships (with its first adapter) was ejected.
    let shipped = |suffix: &str, root: &str| {
        catalog
            .iter()
            .flat_map(|b| {
                let adapter = &b.supported_adapters[0];
                with_features(b, adapter, &[]).unwrap().files_for(adapter)
            })
            .filter(|f| f.relative_path.starts_with(root) && f.relative_path.ends_with(suffix))
            .count()
    };
    assert_eq!(contracts.len(), shipped(".contract.json", "nodes/"));
    assert_eq!(workflows.len(), shipped(".json", "workflows/"));
    // A block's workflow may use the built-in nodes (`db/write@1` in the ledger's hold sweep).
    for contract in blok_engine::system_contracts() {
        contracts.entry(contract.id.clone()).or_insert(contract);
    }
    // The agent's model is a node of the catalog.
    let model = include_str!("../../blok-cli/tests/agent_model/chat.contract.json");
    let model: NodeContract = serde_json::from_str(model).unwrap();
    contracts.insert(model.id.clone(), model);
    let (problems, shapes) = check_workflows(&workflows, &contracts);
    assert_eq!(problems.len(), 0, "checker problems: {problems:?}");
    assert_eq!(shapes.len(), workflows.len());

    let _ = std::fs::remove_dir_all(&dir);
}

fn walk_json_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !dir.exists() {
        return out;
    }
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(walk_json_files(&path));
        } else if path.extension().is_some_and(|e| e == "json") {
            out.push(path);
        }
    }
    out
}

type StoredPackage = (RemotePackageManifest, Vec<u8>);
type PackageMap = BTreeMap<(String, String), StoredPackage>;

#[derive(Default)]
struct MockRegistryState {
    items: RwLock<PackageMap>,
    tamper_wasm: RwLock<bool>,
}

async fn handle_publish(
    State(state): State<Arc<MockRegistryState>>,
    headers: HeaderMap,
    Json(req): Json<PublishPackageRequest>,
) -> (StatusCode, String) {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if auth != "Bearer reg-secret-token" {
        return (StatusCode::UNAUTHORIZED, "unauthorized".to_owned());
    }
    let bytes = decode_hex(&req.artifact_hex).unwrap();
    let slug: String = req
        .manifest
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    state
        .items
        .write()
        .unwrap()
        .insert((slug, req.manifest.version.clone()), (req.manifest, bytes));
    (StatusCode::CREATED, "published".to_owned())
}

async fn handle_manifest(
    State(state): State<Arc<MockRegistryState>>,
    AxumPath((slug, version)): AxumPath<(String, String)>,
) -> Result<Json<RemotePackageManifest>, StatusCode> {
    state
        .items
        .read()
        .unwrap()
        .get(&(slug, version))
        .map(|(m, _)| Json(m.clone()))
        .ok_or(StatusCode::NOT_FOUND)
}

async fn handle_wasm(
    State(state): State<Arc<MockRegistryState>>,
    AxumPath((slug, version)): AxumPath<(String, String)>,
) -> Result<Vec<u8>, StatusCode> {
    let mut bytes = state
        .items
        .read()
        .unwrap()
        .get(&(slug, version))
        .map(|(_, b)| b.clone())
        .ok_or(StatusCode::NOT_FOUND)?;
    if *state.tamper_wasm.read().unwrap() {
        bytes.push(0xFF);
    }
    Ok(bytes)
}

#[tokio::test]
async fn http_registry_publish_install_and_tamper_rejection_over_tcp() {
    if std::env::var("BLOK_TEST_HTTP_REGISTRY").as_deref() != Ok("1") {
        return;
    }
    let state = Arc::new(MockRegistryState::default());
    let app = Router::new()
        .route("/v1/packages", post(handle_publish))
        .route(
            "/v1/packages/:slug/:version/package.json",
            get(handle_manifest),
        )
        .route(
            "/v1/packages/:slug/:version/component.wasm",
            get(handle_wasm),
        )
        .with_state(Arc::clone(&state));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let base_url = format!("http://{addr}");
    let unauth_client = HttpRegistryClient::new(HttpRegistryConfig::new(&base_url)).unwrap();
    let authed_client =
        HttpRegistryClient::new(HttpRegistryConfig::new(&base_url).with_token("reg-secret-token"))
            .unwrap();

    let pkg_ref = PackageRef::parse("@blok/stripe@1.0.0").unwrap();
    let artifact = BuiltinCatalogFetcher.fetch(&pkg_ref).unwrap();

    // 1. Unauthenticated publish is rejected (401)
    assert_eq!(
        unauth_client
            .publish_artifact(&artifact)
            .await
            .unwrap_err()
            .code,
        "registry_publish_failed"
    );

    // 2. Authenticated publish succeeds
    let pub_rep = authed_client.publish_artifact(&artifact).await.unwrap();
    assert_eq!(pub_rep.name, "@blok/stripe");

    // 3. Remote HTTP install downloads, verifies SRI + provenance, and updates blok.lock
    let dir = fresh_temp_dir("http-install");
    let inst = unauth_client
        .install_remote(&dir, &pkg_ref, true)
        .await
        .unwrap();
    assert_eq!(inst.locked.name, "@blok/stripe");
    assert_eq!(verify_lockfile_integrity(&dir).unwrap().len(), 0);

    // 4. If CDN/registry serves tampered bytes, install FAILS CLOSED with registry_integrity_mismatch!
    *state.tamper_wasm.write().unwrap() = true;
    let dir_bad = fresh_temp_dir("http-tamper");
    let tamper_err = unauth_client
        .install_remote(&dir_bad, &pkg_ref, true)
        .await
        .unwrap_err();
    assert_eq!(tamper_err.code, "registry_integrity_mismatch");
    assert!(!dir_bad.join("blok.lock").exists());

    srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir_bad);
}
