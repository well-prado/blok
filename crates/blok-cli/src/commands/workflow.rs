//! Marketplace commands (`install`, `add block`, `upgrade block`, `remove block`) and workflow/connection commands.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{
    BlokError, ErrorCategory, NodeContract, RUNTIME_BUN, RUNTIME_NODEJS, RUNTIME_PYTHON3,
    RuntimeTransport, WasiComponentManifestV1, Workflow, WorkflowShape, check_workflows,
};
use blok_engine::{
    CallOptions, Engine, EngineBuilder, HostBinaryProbe, Logger, MemorySecretStore, NodeContext,
    NodeHandler, RunJournal, RuntimeManager, RuntimePlugin, SecretStore, SpanSink, TraceStore,
};
use blok_http::openapi_document;
use blok_registry::{
    BlokLockfile, BuiltinCatalogFetcher, HttpRegistryClient, HttpRegistryConfig, LocalDirFetcher,
    PackageFetcher, PackageKind, PackageRef, add_block, builtin_block_catalog, find_builtin_block,
    install_package, load_publishable_dir, remove_block, upgrade_block,
};
use blok_runtime_grpc::GrpcSidecarPlugin;
use blok_runtime_wasm::{WasiNodeHandler, WasmHost, WasmHostConfig};
use blok_triggers::{LocalScriptNodeHandler, LocalWorkerPool, discover_local_handler};
use serde_json::{Value, json};

use crate::migrate_v2::migrate_v2_workflow_json;
use crate::project::{
    BlokProjectConfig, ConnectionSecretsFile, StoredConnection, cli_io, load_project_units,
    write_dynamic_workflow_schema,
};

/// `blokctl check` — statically checks all workflows and writes `.blok/project-workflow.schema.json`.
pub fn cmd_check(project_dir: &Path) -> Result<String, BlokError> {
    let loaded = load_project_units(project_dir)?;
    let (problems, shapes) = check_workflows(&loaded.workflows, &loaded.contracts);
    let schema_path = write_dynamic_workflow_schema(project_dir, &loaded.contracts)?;
    if !problems.is_empty() {
        return Err(BlokError::new(
            "workflow_check_failed",
            problems.join("\n"),
            "cli.check",
            ErrorCategory::Validation,
        ));
    }
    Ok(format!(
        "Check OK: {} workflow(s) validated against {} contract(s). Schema written to {}.\n",
        shapes.len(),
        loaded.contracts.len(),
        schema_path.display()
    ))
}

/// `blokctl openapi` — generates `OpenAPI` 3.1 JSON for the project.
pub fn cmd_openapi(project_dir: &Path, out_file: Option<&Path>) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    let loaded = load_project_units(project_dir)?;
    let (problems, shapes) = check_workflows(&loaded.workflows, &loaded.contracts);
    if !problems.is_empty() {
        return Err(BlokError::new(
            "workflow_check_failed",
            problems.join("\n"),
            "cli.openapi",
            ErrorCategory::Validation,
        ));
    }
    let doc = openapi_document(&project.name, &project.version, &loaded.workflows, &shapes);
    let pretty = serde_json::to_string_pretty(&doc)
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.openapi"))?;
    if let Some(dest) = out_file {
        std::fs::write(dest, format!("{pretty}\n")).map_err(|e| cli_io("write openapi", &e))?;
        return Ok(format!("OpenAPI 3.1 written to {}.\n", dest.display()));
    }
    Ok(format!("{pretty}\n"))
}

/// `blokctl install <@scope/pkg[@ver]>` — Layer 1 SRI-verified package installer (remote HTTP CDN, local mirror, or built-in).
pub async fn cmd_install(
    project_dir: &Path,
    package: &str,
    registry_dir: Option<&Path>,
    registry_url: Option<&str>,
    token: Option<&str>,
    require_provenance: bool,
) -> Result<String, BlokError> {
    let pkg_ref = PackageRef::parse(package)?;
    let report = if let Some(url) = registry_url {
        let mut cfg = HttpRegistryConfig::new(url);
        if let Some(tok) = token {
            cfg = cfg.with_token(tok);
        }
        let client = HttpRegistryClient::new(cfg)?;
        client
            .install_remote(project_dir, &pkg_ref, require_provenance)
            .await?
    } else if let Some(dir) = registry_dir {
        let fetcher = LocalDirFetcher::new(dir);
        install_package(project_dir, &pkg_ref, &fetcher, require_provenance)?
    } else {
        let fetcher: &dyn PackageFetcher = &BuiltinCatalogFetcher;
        install_package(project_dir, &pkg_ref, fetcher, require_provenance)?
    };
    let loaded = load_project_units(project_dir)?;
    let _ = write_dynamic_workflow_schema(project_dir, &loaded.contracts);
    Ok(format!(
        "Installed {}@{} ({}) [{}]\nLocked in {}.\n",
        report.locked.name,
        report.locked.version,
        report.locked.runtime,
        report.locked.integrity,
        report.lockfile_path.display()
    ))
}

/// `blokctl publish <dir> --registry-url <url> [--token <tok>]` — publishes an SRI-hashed Layer 1 package.
pub async fn cmd_publish(
    artifact_dir: &Path,
    registry_url: &str,
    token: Option<&str>,
) -> Result<String, BlokError> {
    let artifact = load_publishable_dir(artifact_dir)?;
    let mut cfg = HttpRegistryConfig::new(registry_url);
    if let Some(tok) = token {
        cfg = cfg.with_token(tok);
    }
    let client = HttpRegistryClient::new(cfg)?;
    let report = client.publish_artifact(&artifact).await?;
    Ok(format!(
        "Published {}@{} [{}] -> {}\n",
        report.name, report.version, report.integrity, report.registry_url
    ))
}

/// `blokctl blocks list` — lists all official ejectable modular blocks.
pub fn cmd_blocks_list() -> String {
    use std::fmt::Write as _;
    let mut out = String::from("Official Blok Modular Blocks (Layer 2 — ejectable source):\n");
    for block in builtin_block_catalog() {
        let _ = writeln!(
            &mut out,
            "  - {}@{}  [adapters: {}]\n      {}",
            block.name,
            block.version,
            block.supported_adapters.join(", "),
            block.description
        );
    }
    out
}

/// `blokctl add block <@blok/name> [--db memory|sql|drizzle] [--force]` — Layer 2 modular block eject.
pub fn cmd_add_block(
    project_dir: &Path,
    block_name: &str,
    adapter: &str,
    force: bool,
) -> Result<String, BlokError> {
    let template = find_builtin_block(block_name).ok_or_else(|| {
        let available: Vec<String> = builtin_block_catalog()
            .into_iter()
            .map(|b| b.name)
            .collect();
        BlokError::new(
            "block_not_found",
            format!(
                "Block \"{block_name}\" not found. Available blocks: {}.",
                available.join(", ")
            ),
            "cli.block",
            ErrorCategory::NotFound,
        )
    })?;
    let report = add_block(project_dir, &template, adapter, force)?;
    let loaded = load_project_units(project_dir)?;
    let _ = write_dynamic_workflow_schema(project_dir, &loaded.contracts);
    Ok(format!(
        "Ejected {}@{} (adapter: {adapter}) -> {} file(s) written, manifest at {}.\n",
        report.manifest.name,
        report.manifest.version,
        report.written_files.len(),
        report.manifest_path.display()
    ))
}

/// `blokctl upgrade block <@blok/name>` — Layer 2 3-way merge upgrade.
pub fn cmd_upgrade_block(project_dir: &Path, block_name: &str) -> Result<String, BlokError> {
    let template = find_builtin_block(block_name).ok_or_else(|| {
        BlokError::new(
            "block_not_found",
            format!("Block \"{block_name}\" not found in catalog."),
            "cli.block",
            ErrorCategory::NotFound,
        )
    })?;
    let report = upgrade_block(project_dir, &template.slug, &template)?;
    Ok(format!(
        "Upgraded {} ({} -> {}): {} clean, {} auto-merged, {} conflict(s), {} added.\n",
        template.name,
        report.from_version,
        report.to_version,
        report.updated_clean.len(),
        report.merged_auto.len(),
        report.conflicts.len(),
        report.added.len()
    ))
}

/// `blokctl remove block <@blok/name> [--force]` — safe removal protecting edited files.
pub fn cmd_remove_block(
    project_dir: &Path,
    block_name: &str,
    force: bool,
) -> Result<String, BlokError> {
    let slug = block_name
        .strip_prefix("@blok/")
        .unwrap_or(block_name)
        .to_owned();
    let report = remove_block(project_dir, &slug, force)?;
    Ok(format!(
        "Removed {} file(s); kept {} user-modified file(s).\n",
        report.removed_files.len(),
        report.kept_modified.len()
    ))
}

/// `blokctl connection add` — records managed S10 secrets outside `process.env`.
pub fn cmd_connection_add(
    project_dir: &Path,
    provider: &str,
    name: &str,
    pairs: &[String],
) -> Result<String, BlokError> {
    let mut fields = BTreeMap::new();
    for pair in pairs {
        let Some((k, v)) = pair.split_once('=') else {
            return Err(BlokError::invalid_input(
                format!("Invalid --field \"{pair}\": expected KEY=VALUE."),
                "cli.conn",
            ));
        };
        fields.insert(k.to_owned(), v.to_owned());
    }
    let mut file = ConnectionSecretsFile::load_or_default(project_dir)?;
    file.connections.insert(
        name.to_owned(),
        StoredConnection {
            provider: provider.to_owned(),
            fields,
        },
    );
    let path = file.save(project_dir)?;
    Ok(format!(
        "Saved connection \"{name}\" (provider: {provider}) in {}.\n",
        path.display()
    ))
}

/// `blokctl connection list` — lists saved connection aliases (never prints secret values!).
pub fn cmd_connection_list(project_dir: &Path) -> Result<String, BlokError> {
    let file = ConnectionSecretsFile::load_or_default(project_dir)?;
    if file.connections.is_empty() {
        return Ok("No managed connections configured.\n".to_owned());
    }
    let mut out = String::from("Managed connections (values hidden):\n");
    for (alias, conn) in &file.connections {
        use std::fmt::Write as _;
        let keys: Vec<&str> = conn.fields.keys().map(String::as_str).collect();
        let _ = writeln!(
            &mut out,
            "  - {alias} (provider: {}, fields: {})",
            conn.provider,
            keys.join(", ")
        );
    }
    Ok(out)
}

/// `blokctl connection remove <name>` — removes a saved connection alias.
pub fn cmd_connection_remove(project_dir: &Path, name: &str) -> Result<String, BlokError> {
    let mut file = ConnectionSecretsFile::load_or_default(project_dir)?;
    let removed = file.connections.remove(name).is_some();
    file.save(project_dir)?;
    if removed {
        Ok(format!("Removed connection \"{name}\".\n"))
    } else {
        Ok(format!("Connection \"{name}\" not found.\n"))
    }
}

/// `blokctl migrate v2 <input> [--out <output>]` — migrates legacy Blok 2.x JSON workflow.
pub fn cmd_migrate_v2(input: &Path, out_file: Option<&Path>) -> Result<String, BlokError> {
    let raw = std::fs::read_to_string(input).map_err(|e| cli_io("read legacy workflow", &e))?;
    let (workflow, notes) = migrate_v2_workflow_json(&raw)?;
    let pretty = serde_json::to_string_pretty(&workflow)
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.migrate"))?;
    if let Some(dest) = out_file {
        std::fs::write(dest, format!("{pretty}\n")).map_err(|e| cli_io("write migrated", &e))?;
        return Ok(format!(
            "Migrated {} -> {} ({} note(s)).\n",
            input.display(),
            dest.display(),
            notes.len()
        ));
    }
    Ok(format!("{pretty}\n"))
}

struct ContractStubNode(NodeContract);

#[async_trait]
impl NodeHandler for ContractStubNode {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Err(BlokError::not_implemented(&self.0.id))
    }
}

/// Assembled project engine, workflows, contracts, and inferred shapes shared by `run` and `dev`.
pub(crate) struct AssembledProjectEngine {
    pub engine: Engine,
    pub workflows: Vec<(String, Workflow)>,
    pub contracts: Vec<NodeContract>,
    pub shapes: BTreeMap<String, WorkflowShape>,
}

/// Shared DRY builder uniting S10 secrets, locked WASI 0.2 nodes, gRPC sidecars (all 10 Blok 2
/// languages), persistent local workers (Node/Bun/Python), and workflows.
pub(crate) async fn build_project_engine(
    project_dir: &Path,
    project: &BlokProjectConfig,
    journal: Option<Arc<dyn RunJournal>>,
    trace_store: Option<Arc<dyn TraceStore>>,
    span_sink: Option<Arc<dyn SpanSink>>,
    logger: Option<Arc<dyn Logger>>,
) -> Result<AssembledProjectEngine, BlokError> {
    let loaded = load_project_units(project_dir)?;
    let secret_store = load_secret_store(project_dir)?;
    let mut builder = EngineBuilder::new().secrets(Arc::new(secret_store) as Arc<dyn SecretStore>);
    if let Some(j) = journal {
        builder = builder.journal(j);
    }
    if let Some(t) = trace_store {
        builder = builder.trace_store(t);
    }
    if let Some(sink) = span_sink {
        builder = builder.span_sink(sink);
    }
    if let Some(log) = logger {
        builder = builder.logger(log);
    }

    let mut registered_ids = register_locked_wasi_nodes(project_dir, &mut builder)?;
    let grpc_contracts =
        register_grpc_sidecar_nodes(project, &mut builder, &mut registered_ids).await?;
    let prefer_bun = project.runtimes.enabled.contains_key(RUNTIME_BUN);
    let worker_pool = Arc::new(LocalWorkerPool::new());
    let mut contracts: Vec<NodeContract> = loaded.contracts.values().cloned().collect();
    for c in grpc_contracts {
        if !contracts.iter().any(|existing| existing.id == c.id) {
            contracts.push(c);
        }
    }

    for (id, contract) in loaded.contracts {
        if registered_ids.contains(&id) {
            continue;
        }
        if let Some(contract_path) = loaded.contract_paths.get(&id)
            && let Some((kind, handler_path)) = discover_local_handler(contract_path, prefer_bun)
        {
            builder = builder.node(Arc::new(LocalScriptNodeHandler::new(
                contract,
                kind,
                handler_path,
                Arc::clone(&worker_pool),
            )));
        } else {
            builder = builder.node(Arc::new(ContractStubNode(contract)));
        }
    }
    for (wf_id, wf) in &loaded.workflows {
        builder = builder.workflow(wf_id.clone(), wf.clone());
    }

    let (engine, shapes) = builder.build().map_err(|problems| {
        BlokError::new(
            "workflow_check_failed",
            problems.join("\n"),
            "cli.engine",
            ErrorCategory::Configuration,
        )
    })?;
    Ok(AssembledProjectEngine {
        engine,
        workflows: loaded.workflows,
        contracts,
        shapes,
    })
}

async fn register_grpc_sidecar_nodes(
    project: &BlokProjectConfig,
    builder: &mut EngineBuilder,
    registered: &mut std::collections::BTreeSet<String>,
) -> Result<Vec<NodeContract>, BlokError> {
    let mgr = RuntimeManager::with_builtin_catalog();
    let mut discovered_contracts = Vec::new();
    for (rt_id, cfg) in &project.runtimes.enabled {
        // Local script workers run via PersistentLocalWorker unless explicitly given a gRPC endpoint.
        let is_local_worker = matches!(
            rt_id.as_str(),
            RUNTIME_NODEJS | RUNTIME_BUN | RUNTIME_PYTHON3
        );
        let has_explicit_target =
            cfg.endpoint.is_some() || (!is_local_worker && cfg.port.is_some());
        if !has_explicit_target {
            continue;
        }
        let Some(spec) = mgr.spec(rt_id) else {
            continue;
        };
        if !matches!(spec.transport, RuntimeTransport::GrpcSidecar { .. }) {
            continue;
        }
        let plugin = GrpcSidecarPlugin::new(spec.clone());
        let handlers = plugin.load_handlers(cfg).await?;
        for handler in handlers {
            let contract = handler.contract().clone();
            registered.insert(contract.id.clone());
            discovered_contracts.push(contract);
            let next = std::mem::take(builder).node(handler);
            *builder = next;
        }
    }
    Ok(discovered_contracts)
}

/// `blokctl run <workflow-id> --input '{}'` — verifies host runtimes first, loads WASI + gRPC + local nodes, and runs.
pub async fn cmd_run(
    project_dir: &Path,
    target_id: &str,
    input_json: &str,
    run_id: Option<String>,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    RuntimeManager::with_builtin_catalog().assert_project_ready(&project.runtimes, probe)?;

    let assembled = build_project_engine(project_dir, &project, None, None, None, None).await?;
    let input: Value = serde_json::from_str(input_json)
        .map_err(|e| BlokError::invalid_input(format!("Invalid --input JSON: {e}"), "cli.run"))?;
    let out = assembled
        .engine
        .call_with_options(
            target_id,
            input,
            CallOptions {
                run_id,
                ..CallOptions::default()
            },
        )
        .await?;
    let pretty = serde_json::to_string_pretty(&json!(out))
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.run"))?;
    Ok(format!("{pretty}\n"))
}

fn load_secret_store(project_dir: &Path) -> Result<MemorySecretStore, BlokError> {
    let secrets_file = ConnectionSecretsFile::load_or_default(project_dir)?;
    let mut store = MemorySecretStore::new();
    for (alias, conn) in secrets_file.connections {
        store.insert(alias, conn.fields);
    }
    if let Ok(raw_json) = std::env::var("BLOK_CONNECTIONS_JSON")
        && !raw_json.trim().is_empty()
    {
        merge_connections_from_json(&mut store, &raw_json)?;
    }
    merge_connections_from_env(&mut store, std::env::vars());
    Ok(store)
}

/// Merges S10 managed connections from a JSON secret payload (e.g. `BLOK_CONNECTIONS_JSON` from
/// Kubernetes Secrets, AWS Secrets Manager, or Fly Secrets) into `store`.
pub fn merge_connections_from_json(
    store: &mut MemorySecretStore,
    raw_json: &str,
) -> Result<usize, BlokError> {
    let parsed: Value = serde_json::from_str(raw_json).map_err(|e| {
        BlokError::new(
            "invalid_connections_env",
            format!("Invalid BLOK_CONNECTIONS_JSON: {e}"),
            "cli.conn",
            ErrorCategory::Configuration,
        )
    })?;
    let Some(root) = parsed.as_object() else {
        return Err(BlokError::new(
            "invalid_connections_env",
            "BLOK_CONNECTIONS_JSON must be a JSON object mapping connection aliases to field maps.",
            "cli.conn",
            ErrorCategory::Configuration,
        ));
    };
    let map = root
        .get("connections")
        .and_then(Value::as_object)
        .unwrap_or(root);
    let mut count = 0;
    for (alias, entry) in map {
        let fields_obj = entry
            .get("fields")
            .and_then(Value::as_object)
            .or_else(|| entry.as_object());
        let Some(obj) = fields_obj else {
            continue;
        };
        let mut fields = BTreeMap::new();
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                fields.insert(k.clone(), s.to_owned());
            }
        }
        if !fields.is_empty() {
            store.insert(alias.clone(), fields);
            count += 1;
        }
    }
    Ok(count)
}

/// Merges `BLOK_CONN_<ALIAS>__<FIELD>=value` environment variables into `store`.
pub fn merge_connections_from_env<I>(store: &mut MemorySecretStore, vars: I) -> usize
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut grouped: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (key, val) in vars {
        if let Some(rest) = key.strip_prefix("BLOK_CONN_")
            && let Some((alias, field)) = rest.split_once("__")
            && !alias.is_empty()
            && !field.is_empty()
        {
            grouped
                .entry(alias.to_owned())
                .or_default()
                .insert(field.to_owned(), val);
        }
    }
    let count = grouped.len();
    for (alias, fields) in grouped {
        store.insert(alias, fields);
    }
    count
}

fn register_locked_wasi_nodes(
    project_dir: &Path,
    builder: &mut EngineBuilder,
) -> Result<std::collections::BTreeSet<String>, BlokError> {
    let lockfile = BlokLockfile::load_or_default(&project_dir.join("blok.lock"))?;
    let wasm_host = Arc::new(WasmHost::new(WasmHostConfig::default())?);
    let mut registered = std::collections::BTreeSet::new();
    for pkg in lockfile.packages.values() {
        if pkg.kind != PackageKind::WasiComponent {
            continue;
        }
        let contract_raw = std::fs::read_to_string(project_dir.join(&pkg.contract_path))
            .map_err(|e| cli_io("read locked contract", &e))?;
        let contract: NodeContract = serde_json::from_str(&contract_raw)
            .map_err(|e| BlokError::invalid_input(e.to_string(), "cli.run"))?;
        let manifest_path = project_dir
            .join(&pkg.artifact_path)
            .with_file_name("wasi-manifest.json");
        let manifest_raw = std::fs::read_to_string(&manifest_path)
            .map_err(|e| cli_io("read wasi-manifest.json", &e))?;
        let manifest: WasiComponentManifestV1 = serde_json::from_str(&manifest_raw)
            .map_err(|e| BlokError::invalid_input(e.to_string(), "cli.run"))?;
        let wasm_bytes = std::fs::read(project_dir.join(&pkg.artifact_path))
            .map_err(|e| cli_io("read component.wasm", &e))?;
        registered.insert(contract.id.clone());
        let next = std::mem::take(builder).node(Arc::new(WasiNodeHandler::new(
            contract,
            manifest,
            wasm_bytes,
            Arc::clone(&wasm_host),
        )));
        *builder = next;
    }
    Ok(registered)
}
