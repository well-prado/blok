//! Project engine bootstrap uniting S10 secrets, locked WASI 0.2 nodes, gRPC sidecars,
//! persistent local workers (`node`, `bun`, `python3`, and the polyglot languages), and `blokctl run`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{
    BlokError, EnabledRuntimeConfig, ErrorCategory, NodeContract, NodeTypes, ProjectRuntimeConfig,
    RUNTIME_BUN, RUNTIME_NODEJS, RUNTIME_PYTHON3, RuntimeTransport, WasiComponentManifestV1,
    Workflow, WorkflowShape,
};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, HostBinaryProbe, KeepValues, Logger,
    MemorySecretStore, NodeContext, NodeHandler, RUN_LEASE_MS, RunJournal, RuntimeManager,
    RuntimePlugin, SecretStore, SpanSink, SqlGateway, StudioMetadataStore, SystemClock, TraceStore,
    connection_key,
};
use blok_registry::{BlokLockfile, PackageKind, safe_rel_path, verify_sri};
use blok_runtime_grpc::GrpcSidecarPlugin;
use blok_runtime_wasm::{WasiNodeHandler, WasmHost, WasmHostConfig};
use blok_triggers::{
    LocalScriptNodeHandler, LocalWorkerKind, LocalWorkerPool, PolyHandler, PolyLang, PolyglotHost,
    PolyglotNodeHandler, PolyglotWorkers, WorkerLaunch, discover_local_handler,
    discover_poly_handler,
};
use serde_json::{Value, json};

use crate::commands::dev_vm::DevVm;
use crate::connection_store::env_file::EnvFile;
use crate::connection_store::{self, Connections};
use crate::project::{
    BlokProjectConfig, ConnectionSecretsFile, WorkflowReader, cli_io, connection_field,
    load_project_units, with_system_contracts,
};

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

/// Worker pools that outlive one engine. `dev` keeps them across hot reloads, so rebuilding the
/// engine never restarts a language whose handlers did not change.
#[derive(Debug, Clone, Default)]
pub(crate) struct SharedWorkers {
    /// Node.js, Bun and Python workers, keyed by runtime.
    pub pool: Arc<LocalWorkerPool>,
    /// The polyglot workers of the engine being replaced, if any.
    pub polyglot: Option<Arc<PolyglotWorkers>>,
    /// `dev --vm`: the VMs the workers run in (ADR 0026).
    pub vm: Option<Arc<DevVm>>,
    /// `BLOK_MODE` in the Node.js, Bun and Python workers' environment: `serve` (production) or
    /// `test` (`blokctl test`), so a block's dev fallback (the mail outbox) knows where it runs.
    pub mode: Option<&'static str>,
}

impl SharedWorkers {
    /// How `kind`'s workers start here: in the VM under `dev --vm`, with `BLOK_MODE` when set.
    fn launch(&self, kind: LocalWorkerKind) -> WorkerLaunch {
        let launch = match &self.vm {
            Some(vm) => vm.wrap(kind, kind.launch()),
            None => kind.launch(),
        };
        match self.mode {
            Some(mode) => launch.with_env("BLOK_MODE", mode),
            None => launch,
        }
    }
}

/// The builder with the local nodes on it, the polyglot workers and the interpreters' launches.
type LocalNodes = (
    EngineBuilder,
    Option<Arc<PolyglotWorkers>>,
    Vec<Arc<WorkerLaunch>>,
);

/// Assembled project engine, workflows, contracts, and inferred shapes shared by `run`, `dev`, and `serve`.
pub(crate) struct AssembledProjectEngine {
    pub engine: Engine,
    pub workflows: Vec<(String, Workflow)>,
    pub contracts: Vec<NodeContract>,
    pub shapes: BTreeMap<String, WorkflowShape>,
    /// Each workflow file with its workflow's id, and what read them.
    pub workflow_files: BTreeMap<PathBuf, String>,
    pub workflow_reader: WorkflowReader,
    /// Lazily built polyglot workers, if the project has any non-JS/Python handlers.
    pub polyglot: Option<Arc<PolyglotWorkers>>,
    /// The Node.js, Bun and Python workers its handlers run on, one launch per runtime.
    pub interpreters: Vec<Arc<WorkerLaunch>>,
}

/// Shared DRY builder uniting S10 secrets, SRI-verified WASI 0.2 nodes, gRPC sidecars (all 10 Blok 2
/// languages), persistent local workers (Node/Bun/Python), and workflows. `secrets` is where its
/// steps read their connections ([`project_connections`]); `sql` is the project database lent to nodes that declare `effects: ["db"]` (ADR 0020), `kv` the
/// key-value store lent to those that declare `effects: ["kv"]` (ADR 0050).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn build_project_engine(
    project_dir: &Path,
    project: &BlokProjectConfig,
    journal: Option<Arc<dyn RunJournal>>,
    trace_store: Option<Arc<dyn TraceStore>>,
    sql: Option<Arc<dyn SqlGateway>>,
    kv: Option<Arc<dyn blok_engine::KvStore>>,
    pauses: Option<Arc<dyn StudioMetadataStore>>,
    span_sink: Option<Arc<dyn SpanSink>>,
    logger: Option<Arc<dyn Logger>>,
    workers: &SharedWorkers,
    secrets: Arc<dyn SecretStore>,
    outbound: Outbound,
) -> Result<AssembledProjectEngine, BlokError> {
    let mut builder = EngineBuilder::new().run_lease_ms(run_lease_ms(
        std::env::var("BLOK_RUN_LEASE_MS").ok().as_deref(),
    )?);
    builder = builder.keep_values(keep_values(
        std::env::var("BLOK_KEEP_VALUES").ok().as_deref(),
        project.observability.keep_values,
        workers.mode == Some("serve"),
    )?);
    builder = builder.digest_secret(crate::journal_key::digest_secret(&|name| {
        std::env::var(name).ok()
    }));
    if let Some(j) = journal {
        let unsealed = workers.mode == Some("serve") && !crate::journal_key::is_set();
        builder = builder.journal(j).journal_unsealed(unsealed);
    }
    if let Some(t) = trace_store {
        builder = builder.trace_store(t);
    }
    if let Some(gateway) = sql {
        builder = builder.sql(gateway);
    }
    if let Some(store) = kv {
        builder = builder.kv(store);
    }
    if let Some(store) = pauses {
        builder = builder.pauses(store);
    }
    if let Some(sink) = span_sink {
        builder = builder.span_sink(sink);
    }
    if let Some(log) = logger {
        builder = builder.logger(log);
    }
    assemble_engine(project_dir, project, builder, secrets, workers, outbound).await
}

/// Which runs keep their steps' values: what `BLOK_KEEP_VALUES` says, then blok.json's
/// `observability.keepValues`; else every run on the developer's machine and none in production,
/// where they are customers' data.
fn keep_values(
    raw: Option<&str>,
    set: Option<KeepValues>,
    production: bool,
) -> Result<KeepValues, BlokError> {
    let default = if production {
        KeepValues::None
    } else {
        KeepValues::All
    };
    match raw.map(str::trim) {
        None | Some("") => Ok(set.unwrap_or(default)),
        Some("all") => Ok(KeepValues::All),
        Some("failures") => Ok(KeepValues::Failures),
        Some("none") => Ok(KeepValues::None),
        Some(raw) => Err(BlokError::invalid_input(
            format!("BLOK_KEEP_VALUES must be all, failures or none, not \"{raw}\""),
            "cli.serve",
        )),
    }
}

/// The lease a replica keeps on the durable runs it holds (`BLOK_RUN_LEASE_MS`, default 30 s,
/// renewed every third): once a replica dies, another resumes its runs after at most this long
/// (BLOK-177). Below 3 s a busy replica could miss a renewal and lose runs it still holds.
pub(crate) fn run_lease_ms(raw: Option<&str>) -> Result<u64, BlokError> {
    const RANGE: std::ops::RangeInclusive<u64> = 3_000..=3_600_000;
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(RUN_LEASE_MS);
    };
    raw.parse::<u64>()
        .ok()
        .filter(|ms| RANGE.contains(ms))
        .ok_or_else(|| {
            BlokError::invalid_input(
                format!(
                    "BLOK_RUN_LEASE_MS must be milliseconds from 3000 to 3600000, not \"{raw}\""
                ),
                "cli.serve",
            )
        })
}

/// Where `http/request@1` may send: anywhere (`dev`, `run`, `test`), or, under `serve`, nowhere
/// inside the server's own network but the project's services (`BLOK_HTTP_ALLOW_PRIVATE=1`
/// opens it again).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outbound {
    Open,
    Guarded,
    /// `Guarded`, and of this machine only the test file's fake service, when it has one
    /// (`blokctl mcp`).
    Fake(Option<String>),
}

impl Outbound {
    /// `Guarded` in production unless `allow_private` (`BLOK_HTTP_ALLOW_PRIVATE`) is 1 or true.
    pub(crate) fn for_server(production: bool, allow_private: Option<&str>) -> Self {
        let opened = allow_private.is_some_and(|v| matches!(v.trim(), "1" | "true"));
        if production && !opened {
            Self::Guarded
        } else {
            Self::Open
        }
    }

    fn client(&self, services: &BTreeMap<String, String>) -> blok_server::ReqwestHttpClient {
        match self {
            Self::Fake(base) => {
                let guard = blok_server::OutboundGuard::default();
                let guard = match base {
                    Some(base) => guard.and_only(base),
                    None => guard,
                };
                blok_server::ReqwestHttpClient::guarded(guard)
            }
            Self::Open => blok_server::ReqwestHttpClient::new(),
            Self::Guarded => blok_server::ReqwestHttpClient::guarded(
                blok_server::OutboundGuard::trusting(services.values()),
            ),
        }
    }
}

/// Registers the project's nodes and workflows on `builder`, with `secrets` as its connection
/// store, and builds the engine. `build_project_engine` lends it the project's connections;
/// `blokctl test` lends it only the ones a test file declares.
pub(crate) async fn assemble_engine(
    project_dir: &Path,
    project: &BlokProjectConfig,
    builder: EngineBuilder,
    secrets: Arc<dyn SecretStore>,
    workers: &SharedWorkers,
    outbound: Outbound,
) -> Result<AssembledProjectEngine, BlokError> {
    let loaded = load_project_units(project_dir)?;
    let services = project.service_urls(std::env::vars());
    let mut builder = builder
        .redact_keys(project.redact.iter().chain(&project.never_store))
        .never_store(&project.never_store)
        .env(project.workflow_env(super::local_env::vars()))
        .secrets(secrets)
        .queries(loaded.queries.clone())
        .templates(loaded.templates.clone())
        .http(Arc::new(outbound.client(&services)))
        .services(services)
        .budgets(project.budgets.clone())
        .ai(project.ai.clone())
        .external_sql(Arc::new(blok_store_sql::ExternalDatabases::default()));
    let mut registered_ids = register_locked_wasi_nodes(project_dir, &mut builder)?;
    let grpc_contracts =
        register_grpc_sidecar_nodes(project, &mut builder, &mut registered_ids).await?;
    let mut contracts: Vec<NodeContract> = loaded.contracts.values().cloned().collect();
    for c in grpc_contracts {
        if !contracts.iter().any(|existing| existing.id == c.id) {
            contracts.push(c);
        }
    }
    let prefer_bun = project.runtimes.enabled.contains_key(RUNTIME_BUN);
    let (mut builder, polyglot, interpreters) = register_local_nodes(
        project_dir,
        builder,
        loaded.contracts,
        &loaded.contract_paths,
        &registered_ids,
        prefer_bun,
        workers,
    );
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
        workflow_files: loaded.workflow_files,
        workflow_reader: loaded.workflow_reader,
        polyglot,
        interpreters,
    })
}

/// Registers every contract not already served by WASI or a gRPC sidecar on a local worker: the
/// Node/Bun/Python pools, then the polyglot languages; a contract without a handler is a stub.
fn register_local_nodes(
    project_dir: &Path,
    mut builder: EngineBuilder,
    contracts: BTreeMap<String, NodeContract>,
    contract_paths: &BTreeMap<String, PathBuf>,
    registered_ids: &BTreeSet<String>,
    prefer_bun: bool,
    workers: &SharedWorkers,
) -> LocalNodes {
    let mut polyglot = Vec::new();
    let mut launches: BTreeMap<String, Arc<WorkerLaunch>> = BTreeMap::new();
    let rows = crate::commands::query_types::query_rows(project_dir);
    for (id, contract) in contracts {
        if registered_ids.contains(&id) {
            continue;
        }
        let contract_path = contract_paths.get(&id);
        if let Some((kind, handler_path)) =
            contract_path.and_then(|p| discover_local_handler(p, prefer_bun))
        {
            let launch = launches
                .entry(kind.runtime_id().to_owned())
                .or_insert_with(|| Arc::new(workers.launch(kind)));
            builder = builder.node(Arc::new(LocalScriptNodeHandler::new(
                contract,
                Arc::clone(launch),
                handler_path,
                Arc::clone(&workers.pool),
            )));
        } else if let Some((lang, path)) = contract_path.and_then(|p| discover_poly_handler(p)) {
            let node_id = id;
            let types = Some(Arc::new(
                NodeTypes::of(&contract).with_rows(&contract, &rows),
            ));
            polyglot.push((
                contract,
                PolyHandler {
                    lang,
                    node_id,
                    path,
                    types,
                },
            ));
        } else {
            builder = builder.node(Arc::new(ContractStubNode(contract)));
        }
    }
    let (builder, polyglot) = register_polyglot_nodes(project_dir, builder, polyglot, workers);
    (builder, polyglot, launches.into_values().collect())
}

/// Registers every polyglot handler on its language's lazily built persistent worker. With the
/// previous engine's workers, unchanged languages keep their build (see `next_generation`); under
/// `dev --vm` they are built and run in its VM.
fn register_polyglot_nodes(
    project_dir: &Path,
    mut builder: EngineBuilder,
    pending: Vec<(NodeContract, PolyHandler)>,
    shared: &SharedWorkers,
) -> (EngineBuilder, Option<Arc<PolyglotWorkers>>) {
    if pending.is_empty() {
        return (builder, None);
    }
    let handlers = pending.iter().map(|(_, h)| h.clone()).collect();
    let workers = Arc::new(match (&shared.polyglot, &shared.vm) {
        (Some(prev), _) => prev.next_generation(handlers),
        (None, Some(vm)) => PolyglotWorkers::new(project_dir, handlers)
            .hosted_by(Arc::clone(vm) as Arc<dyn PolyglotHost>),
        (None, None) => PolyglotWorkers::new(project_dir, handlers),
    });
    for (contract, handler) in pending {
        builder = builder.node(Arc::new(PolyglotNodeHandler::new(
            contract,
            handler,
            Arc::clone(&workers),
        )));
    }
    (builder, Some(workers))
}

/// Builds every polyglot worker in the background, one task per language, so the first request
/// does not pay for it; a language that cannot build is reported here and its nodes answer with
/// that error.
pub(crate) fn warm_polyglot_workers(workers: &Arc<PolyglotWorkers>) {
    for lang in workers.languages() {
        let workers = Arc::clone(workers);
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            match workers.warm(lang).await {
                Ok(()) => eprintln!(
                    "blok: {} worker ready ({} ms)",
                    lang.runtime_id(),
                    started.elapsed().as_millis()
                ),
                Err(err) => eprintln!(
                    "warning: {} nodes are unavailable [{}]: {}",
                    lang.runtime_id(),
                    err.code,
                    err.message
                ),
            }
        });
    }
}

/// Builds (or reuses the prebuilt) and starts the worker of every polyglot language, all at once,
/// before `serve` accepts traffic. A language that cannot run fails the boot, naming it: in a
/// deploy image that is a worker missing from `.blok/build/` or a runtime missing from the image.
pub(crate) async fn require_polyglot_workers(
    workers: &Arc<PolyglotWorkers>,
) -> Result<(), BlokError> {
    let mut tasks = tokio::task::JoinSet::new();
    for lang in workers.languages() {
        let workers = Arc::clone(workers);
        tasks.spawn(async move { (lang, workers.warm(lang).await) });
    }
    let mut failures = Vec::new();
    while let Some(joined) = tasks.join_next().await {
        let (lang, outcome) =
            joined.map_err(|e| BlokError::unexpected(e.to_string(), "cli.serve"))?;
        match outcome {
            Ok(()) => eprintln!("blok: {} worker ready", lang.runtime_id()),
            Err(err) => failures.push((lang, err)),
        }
    }
    polyglot_failure(
        failures,
        "cli.serve",
        "Build the workers where their toolchain is installed (`blokctl build`, which the \
         `blokctl deploy init` Dockerfile runs in its build stages) and install the run-time \
         listed above.",
    )
    .map_or(Ok(()), Err)
}

/// One error naming every polyglot language that failed, in language order, with the code of the
/// first one. `None` when nothing failed.
pub(crate) fn polyglot_failure(
    mut failures: Vec<(PolyLang, BlokError)>,
    node: &str,
    remediation: &str,
) -> Option<BlokError> {
    failures.sort_by_key(|(lang, _)| *lang);
    let code = failures.first()?.1.code.clone();
    let message = failures
        .iter()
        .map(|(lang, err)| format!("{} [{}]: {}", lang.runtime_id(), err.code, err.message))
        .collect::<Vec<_>>()
        .join("\n");
    Some(
        BlokError::new(code, message, node, ErrorCategory::Configuration)
            .with_remediation(remediation),
    )
}

/// Every polyglot handler of the project: the contracts whose handler file is not JS/Python, as
/// `build_project_engine` discovers them. A node later claimed by a gRPC sidecar is included.
pub(crate) fn discover_polyglot_handlers(
    project_dir: &Path,
    project: &BlokProjectConfig,
) -> Result<Vec<PolyHandler>, BlokError> {
    let loaded = load_project_units(project_dir)?;
    let prefer_bun = project.runtimes.enabled.contains_key(RUNTIME_BUN);
    let rows = crate::commands::query_types::query_rows(project_dir);
    Ok(loaded
        .contract_paths
        .iter()
        .filter(|(_, path)| discover_local_handler(path, prefer_bun).is_none())
        .filter_map(|(node_id, path)| {
            discover_poly_handler(path).map(|(lang, path)| PolyHandler {
                lang,
                node_id: node_id.clone(),
                path,
                types: loaded
                    .contracts
                    .get(node_id)
                    .map(|c| Arc::new(NodeTypes::of(c).with_rows(c, &rows))),
            })
        })
        .collect())
}

/// A polyglot language (`runtime.go`, ...) run by a local worker, not a gRPC sidecar (no
/// `endpoint` or `port` in `blok.json`).
pub(crate) fn is_local_polyglot(runtime_id: &str, cfg: &EnabledRuntimeConfig) -> bool {
    PolyLang::parse(runtime_id).is_some() && cfg.endpoint.is_none() && cfg.port.is_none()
}

/// The runtimes `serve` checks against the host catalog before it boots: all but the local
/// polyglot languages, whose catalog binary is the compiler (`go`, `kotlinc`, the .NET SDK). A
/// deploy image ships those workers prebuilt without it; [`require_polyglot_workers`] proves them
/// ready by starting them instead.
pub(crate) fn runtimes_probed_at_boot(runtimes: &ProjectRuntimeConfig) -> ProjectRuntimeConfig {
    let mut probed = runtimes.clone();
    probed.enabled.retain(|id, cfg| !is_local_polyglot(id, cfg));
    probed
}

async fn register_grpc_sidecar_nodes(
    project: &BlokProjectConfig,
    builder: &mut EngineBuilder,
    registered: &mut BTreeSet<String>,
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

/// The connections a node run on its own gets (BLOK-309), as a step's `connect` would name them:
/// each handle the one of its own name, or what `--connect handle=name` says. An optional `sql`
/// handle is left to `--connect`: it would move the node off the project's database.
fn run_connections(
    contract: Option<&NodeContract>,
    given: &[String],
) -> Result<BTreeMap<String, String>, BlokError> {
    let refuse = |why: String| BlokError::invalid_input(why, "cli.run");
    let Some(contract) = contract else {
        return match given {
            [] => Ok(BTreeMap::new()),
            _ => Err(refuse(
                "--connect is for a node run on its own; a workflow's steps name their connections in `connect`."
                    .to_owned(),
            )),
        };
    };
    let handles = &contract.connections;
    let mut connect: BTreeMap<String, String> = handles
        .iter()
        .filter(|(_, needs)| !(needs.optional && needs.provider == "sql"))
        .map(|(handle, _)| (handle.clone(), handle.clone()))
        .collect();
    for pair in given {
        let Some((handle, name)) = pair.split_once('=').filter(|(_, name)| !name.is_empty()) else {
            return Err(refuse(format!(
                "--connect takes handle=name, not \"{pair}\"."
            )));
        };
        if !handles.contains_key(handle) {
            let has: Vec<&str> = handles.keys().map(String::as_str).collect();
            return Err(refuse(format!(
                "{} has no connection \"{handle}\". It has: {}.",
                contract.id,
                if has.is_empty() {
                    "none".to_owned()
                } else {
                    has.join(", ")
                }
            )));
        }
        connect.insert(handle.to_owned(), name.to_owned());
    }
    Ok(connect)
}

/// The database a command works on when it is the served one: `--db`, else `DATABASE_URL`.
pub(crate) fn served_database(db: Option<&str>) -> Option<String> {
    match db {
        Some(given) => Some(given.to_owned()),
        None => std::env::var("DATABASE_URL")
            .ok()
            .filter(|url| !url.trim().is_empty()),
    }
}

/// The project's engine on `db` (`.blok/dev.sqlite` without one), migrated; `journaled` keeps its
/// runs there, as `serve` does.
pub(crate) async fn engine_on(
    project_dir: &Path,
    project: &BlokProjectConfig,
    db: Option<&str>,
    journaled: bool,
) -> Result<AssembledProjectEngine, BlokError> {
    let (dsn, _) = crate::commands::dev::resolve_db_dsn(project_dir, db)?;
    let store = blok_store_sql::SqlStore::connect(&dsn).await?;
    let database = Arc::new(crate::journal_key::sealed(store).await?);
    // Like `dev`/`serve`: the app's tables, and the ones its blocks eject, exist before a step runs.
    crate::commands::migrate::apply_at_boot(&database, project_dir).await?;
    let kv = Arc::new(blok_store_sql::SqlKv::new(
        Arc::clone(&database),
        None,
        blok_store_sql::KV_CACHE_ENTRIES,
    ));
    let sql = Arc::clone(&database) as Arc<dyn SqlGateway>;
    let connections =
        project_connections(project_dir, project, None, Some(sql), db.is_none(), false);
    let connections = connections.await?;
    build_project_engine(
        project_dir,
        project,
        journaled.then(|| Arc::clone(&database) as Arc<dyn RunJournal>),
        journaled.then(|| Arc::clone(&database) as Arc<dyn TraceStore>),
        Some(database as Arc<dyn SqlGateway>),
        Some(kv as Arc<dyn blok_engine::KvStore>),
        None,
        None,
        None,
        &SharedWorkers::default(),
        Arc::clone(&connections.store),
        Outbound::Open,
    )
    .await
}

/// `blokctl run <workflow-id> --input '{}'` — verifies host runtimes first, loads WASI + gRPC + local nodes, and runs.
pub async fn cmd_run(
    project_dir: &Path,
    target_id: &str,
    input_json: &str,
    run_id: Option<String>,
    db: Option<&str>,
    connect: &[String],
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    RuntimeManager::with_builtin_catalog().assert_project_ready(&project.runtimes, probe)?;

    let served = served_database(db);
    let assembled = engine_on(project_dir, &project, served.as_deref(), served.is_some()).await?;
    let input: Value = serde_json::from_str(input_json)
        .map_err(|e| BlokError::invalid_input(format!("Invalid --input JSON: {e}"), "cli.run"))?;
    let workflow = assembled.workflows.iter().find(|(id, _)| id == target_id);
    let input = match workflow {
        Some((_, wf)) => checked_request(wf, workflow_request(input))?,
        None => input,
    };
    let own: BTreeMap<String, NodeContract> = (assembled.contracts.iter())
        .map(|contract| (contract.id.clone(), contract.clone()))
        .collect();
    let contracts = with_system_contracts(&own);
    if workflow.is_none() && !contracts.contains_key(target_id) {
        let known = (contracts.keys()).chain(assembled.workflows.iter().map(|(id, _)| id));
        return Err(nothing_called(target_id, known));
    }
    let connect = run_connections(contracts.get(target_id), connect)?;
    let out = assembled
        .engine
        .call_with_options(
            target_id,
            input,
            CallOptions {
                run_id,
                connect,
                started_by: Some("cli"),
                ..CallOptions::default()
            },
        )
        .await?;
    let pretty = serde_json::to_string_pretty(&json!(out))
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.run"))?;
    Ok(format!("{pretty}\n"))
}

/// The refusal of `blokctl run nightly`, naming the ids that end as it was asked for.
fn nothing_called<'a>(target: &str, known: impl Iterator<Item = &'a String>) -> BlokError {
    let bare = |id: &str| id.split('@').next().unwrap_or_default().to_owned();
    let asked = bare(target);
    let near: Vec<&str> = known
        .filter(|id| {
            let id = bare(id);
            id == asked || id.ends_with(&format!("/{asked}"))
        })
        .map(String::as_str)
        .collect();
    let hint = if near.is_empty() {
        "A node is `domain/name@1`, and a workflow is its folder with its version: `workflows/orders/list@1` for workflows/v1/orders/list/list.json.".to_owned()
    } else {
        format!(
            "Did you mean `blokctl run {}`?",
            near.join("` or `blokctl run ")
        )
    };
    BlokError::workflow_node(format!("Nothing is called \"{target}\"."), target)
        .with_remediation(hint)
}

/// What `blokctl run <workflow> --input` hands a workflow as its request (BLOK-203): an object
/// whose keys are all request parts (`body`, `query`, `params`, `headers`, `cookies`) as it is,
/// anything else as `request.body`, the way an HTTP call would send it.
pub(crate) fn workflow_request(input: Value) -> Value {
    const PARTS: [&str; 5] = ["body", "query", "params", "headers", "cookies"];
    match &input {
        Value::Object(map)
            if !map.is_empty() && map.keys().all(|k| PARTS.contains(&k.as_str())) =>
        {
            input
        }
        _ => json!({ "body": input }),
    }
}

/// The request as its http route would hand it to the run (BLOK-194): the query string and the
/// body typed and checked by the trigger's `query` and `body` schemas, their defaults filled in.
pub(crate) fn checked_request(wf: &Workflow, mut request: Value) -> Result<Value, BlokError> {
    let Some(http) = wf.trigger.as_ref().and_then(|t| t.http.as_ref()) else {
        return Ok(request);
    };
    let parts = [("query", http.query.as_ref()), ("body", http.body.as_ref())];
    for (part, schema) in parts {
        let Some(schema) = schema else { continue };
        let mut value = match request.get(part) {
            None | Some(Value::Null) => json!({}),
            Some(v) => v.clone(),
        };
        if part == "query" {
            blok_domain::coerce_text_fields(&mut value, schema);
        }
        let value = blok_domain::validate_and_apply_defaults(schema, value).map_err(|why| {
            BlokError::invalid_input(format!("The request {part} {why}"), "cli.run")
        })?;
        request[part] = value;
    }
    Ok(request)
}

/// The project's connections, read from the store blok.json chose. `jwt_secret` is the server's
/// token secret, bound as the `jwt` connection when the project binds none; `dev` says that `sql`
/// is the folder's own dev database, whose key may be the folder's key file; `edited`, that the
/// project's connections file may change while the app runs.
pub(crate) async fn project_connections(
    project_dir: &Path,
    project: &BlokProjectConfig,
    jwt_secret: Option<&str>,
    sql: Option<Arc<dyn SqlGateway>>,
    dev: bool,
    edited: bool,
) -> Result<Arc<Connections>, BlokError> {
    let env_store = load_secret_store(project_dir, jwt_secret)?;
    let file = edited.then(|| EnvFile::new(project_dir, jwt_secret, env_store.clone()));
    let sources = connection_store::Sources {
        project_dir,
        config: &project.connections,
        env_store,
        sql,
        dev,
        file: file.map(Arc::new),
    };
    connection_store::build(sources).await.map(Arc::new)
}

pub(crate) fn load_secret_store(
    project_dir: &Path,
    jwt_secret: Option<&str>,
) -> Result<MemorySecretStore, BlokError> {
    let secrets_file = ConnectionSecretsFile::load_or_default(project_dir)?;
    let mut store = MemorySecretStore::new();
    // Bound first so the project's own `jwt` connection (file, JSON or env below) replaces it.
    if let Some(secret) = jwt_secret.filter(|s| !s.is_empty()) {
        store.insert(
            "jwt",
            crate::commands::auth_config::jwt_connection(secret, &|name| std::env::var(name).ok()),
        );
    }
    for (alias, conn) in secrets_file.connections {
        store.insert(alias, conn.fields);
    }
    merge_connection_env(&mut store)?;
    Ok(store)
}

/// Adds the connections the environment sets (`BLOK_CONNECTIONS_JSON`, then `BLOK_CONN_*`).
pub(crate) fn merge_connection_env(store: &mut MemorySecretStore) -> Result<(), BlokError> {
    if let Ok(raw_json) = std::env::var("BLOK_CONNECTIONS_JSON")
        && !raw_json.trim().is_empty()
    {
        merge_connections_from_json(store, &raw_json)?;
    }
    merge_connections_from_env(store, std::env::vars());
    Ok(())
}

/// Refuses an app whose sign-in steps (`auth/*`) sign sessions this server then refuses
/// (BLOK-248): a `jwt` connection of the project's own replaces the one made from
/// `BLOK_JWT_SECRET`, so every sign-in works and every page after it asks to sign in again.
pub(crate) async fn check_own_sessions(
    project_dir: &Path,
    workflows: &[(String, Workflow)],
    jwt_secret: &str,
    auth: &dyn blok_http::Authenticator,
) -> Result<(), BlokError> {
    let mut signers = BTreeSet::new();
    for (_, workflow) in workflows {
        if let Ok(doc) = serde_json::to_value(workflow) {
            collect_session_signers(&doc, &mut signers);
        }
    }
    let store = load_secret_store(project_dir, Some(jwt_secret))?;
    for alias in signers {
        let Some(fields) = store.resolve_connection(&alias) else {
            continue;
        };
        let Some(why) = own_session_problem(&fields, auth).await else {
            continue;
        };
        let spelled = connection_key(&alias).to_ascii_uppercase();
        return Err(BlokError::new(
            "session_keys_differ",
            format!(
                "Connection \"{alias}\" signs the app's sessions, and this server refuses them: {why}. \
                 Everyone who signs in would be asked to sign in again, without end. `blokctl serve` makes \
                 connection \"jwt\" from BLOK_JWT_SECRET by itself, so remove the project's own \
                 (BLOK_CONN_{spelled}__SECRET, BLOK_CONNECTIONS_JSON or .blok/connections.secret.json); \
                 to keep accepting an old key, put it in BLOK_JWT_PREVIOUS_SECRETS."
            ),
            "cli.serve",
            ErrorCategory::Configuration,
        ));
    }
    Ok(())
}

/// The `blokctl doctor` warning for what [`check_own_sessions`] refuses at boot, when the
/// environment has the server's secret; empty when there is nothing to say.
pub(crate) async fn session_key_warning(project_dir: &Path) -> Result<String, BlokError> {
    let env = |name: &str| std::env::var(name).ok();
    let Some(secret) = env("BLOK_JWT_SECRET").filter(|s| !s.is_empty()) else {
        return Ok(String::new());
    };
    let Some(auth) = crate::commands::auth_config::production_authenticator(Some(&secret), &env)?
    else {
        return Ok(String::new());
    };
    let loaded = load_project_units(project_dir)?;
    let checked = check_own_sessions(project_dir, &loaded.workflows, &secret, auth.as_ref());
    Ok(match checked.await {
        Ok(()) => String::new(),
        Err(err) => format!("Warning: {}\n", err.message),
    })
}

/// Why `auth` refuses a session signed with the `jwt` connection `fields`, as `@blok/auth` signs.
async fn own_session_problem(
    fields: &BTreeMap<String, String>,
    auth: &dyn blok_http::Authenticator,
) -> Option<&'static str> {
    let secret = fields.get("secret").filter(|s| !s.is_empty())?;
    let now = SystemClock.now_ms() / 1_000;
    let mut claims = json!({ "sub": "blok-self-check", "iat": now, "exp": now + 60 });
    for (field, claim) in [("issuer", "iss"), ("audience", "aud")] {
        if let Some(value) = fields.get(field).filter(|v| !v.is_empty()) {
            claims[claim] = json!(value);
        }
    }
    let token = blok_http::sign_jwt_hs256(secret.as_bytes(), &claims);
    let mut request = blok_http::HttpRequest::default();
    request.headers.insert(
        "authorization".to_owned(),
        blok_http::HeaderValue::Single(format!("Bearer {token}")),
    );
    auth.refusal(&request).await
}

/// The alias each `auth/*` step binds its `jwt` handle to.
fn collect_session_signers(doc: &Value, out: &mut BTreeSet<String>) {
    match doc {
        Value::Object(map) => {
            let node = map.get("node").and_then(Value::as_str);
            if node.is_some_and(|id| id.starts_with("auth/"))
                && let Some(alias) = map.get("connect").and_then(|c| c["jwt"].as_str())
            {
                out.insert(alias.to_owned());
            }
            map.values().for_each(|v| collect_session_signers(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| collect_session_signers(v, out)),
        _ => {}
    }
}

/// Merges S10 managed connections from a JSON secret payload (`BLOK_CONNECTIONS_JSON`).
pub fn merge_connections_from_json(
    store: &mut MemorySecretStore,
    raw_json: &str,
) -> Result<usize, BlokError> {
    let connections = connections_from_json("BLOK_CONNECTIONS_JSON", raw_json)?;
    let count = connections.len();
    for (alias, fields) in connections {
        store.insert(alias, fields);
    }
    Ok(count)
}

/// The connections of a JSON object, alias to fields: under a `connections` key or at its root,
/// each one's values in its `fields` or beside its name. `source` is what an error calls it.
pub(crate) fn connections_from_json(
    source: &str,
    raw_json: &str,
) -> Result<BTreeMap<String, BTreeMap<String, String>>, BlokError> {
    let refuse = |why: String| {
        BlokError::new(
            "invalid_connections_env",
            format!("{source} {why}"),
            "cli.conn",
            ErrorCategory::Configuration,
        )
    };
    let parsed: Value =
        serde_json::from_str(raw_json).map_err(|e| refuse(format!("is not JSON: {e}")))?;
    let Some(root) = parsed.as_object() else {
        return Err(refuse(
            "must be a JSON object mapping connection aliases to field maps.".to_owned(),
        ));
    };
    let map = root
        .get("connections")
        .and_then(Value::as_object)
        .unwrap_or(root);
    let mut connections = BTreeMap::new();
    for (alias, entry) in map {
        let given = entry
            .get("fields")
            .and_then(Value::as_object)
            .or_else(|| entry.as_object());
        let Some(given) = given else {
            if entry.is_null() || alias.starts_with('$') {
                continue;
            }
            return Err(refuse(format!(
                "gives connection \"{alias}\" a value that is not an object of fields, like {{ \"url\": \"..\" }}."
            )));
        };
        let mut fields = BTreeMap::new();
        for (field, value) in given {
            if let Some(text) = connection_field(source, alias, field, value)? {
                fields.insert(field.clone(), text);
            }
        }
        if !fields.is_empty() {
            connections.insert(alias.clone(), fields);
        }
    }
    Ok(connections)
}

/// Merges `BLOK_CONN_<ALIAS>__<FIELD>=value` environment variables into `store` (BLOK-59): the
/// alias fills the connection of that name in any case, `-` written `_` (`BLOK_CONN_MY_DB__URL`
/// fills `my-db`), next to the fields it already holds; a field written all in upper case is read
/// in lower camel case (`ADMIN__API_KEY` is `admin.apiKey`), any other exactly.
pub fn merge_connections_from_env<I>(store: &mut MemorySecretStore, vars: I) -> usize
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut grouped: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (key, val) in vars {
        if let Some((alias, field)) = env_connection_name(&key) {
            grouped
                .entry(screaming_to_lower(alias))
                .or_default()
                .insert(screaming_to_camel(field), val);
        }
    }
    let count = grouped.len();
    for (alias, fields) in grouped {
        store.merge(&alias, fields);
    }
    count
}

/// `(alias, field)` of a `BLOK_CONN_<ALIAS>__<FIELD>` variable.
fn env_connection_name(key: &str) -> Option<(&str, &str)> {
    let (alias, field) = key.strip_prefix("BLOK_CONN_")?.split_once("__")?;
    (!alias.is_empty() && !field.is_empty()).then_some((alias, field))
}

/// `MY_DB` → `my_db`; a name with a lower-case letter stays as written.
fn screaming_to_lower(name: &str) -> String {
    if name.chars().any(|c| c.is_ascii_lowercase()) {
        return name.to_owned();
    }
    name.to_ascii_lowercase()
}

/// `API_KEY` → `apiKey`, `EMAIL` → `email`; a name with a lower-case letter stays as written.
fn screaming_to_camel(name: &str) -> String {
    if name.chars().any(|c| c.is_ascii_lowercase()) {
        return name.to_owned();
    }
    let mut out = String::with_capacity(name.len());
    for (at, word) in name.split('_').filter(|w| !w.is_empty()).enumerate() {
        let lower = word.to_ascii_lowercase();
        let mut chars = lower.chars();
        match chars.next() {
            Some(first) if at > 0 => {
                out.push(first.to_ascii_uppercase());
                out.extend(chars);
            }
            _ => out.push_str(&lower),
        }
    }
    out
}

/// `blokctl doctor` warnings: each `BLOK_CONN_*` variable whose alias no workflow binds with
/// `connect` and no connections file holds (a typo fills a connection nothing reads).
pub fn stray_connection_env<I>(project_dir: &Path, vars: I) -> Vec<String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut known: BTreeSet<String> = BTreeSet::from([connection_key("jwt")]);
    if let Ok(file) = ConnectionSecretsFile::load_or_default(project_dir) {
        known.extend(file.connections.keys().map(|k| connection_key(k)));
    }
    if let Ok(loaded) = load_project_units(project_dir) {
        for (_, workflow) in &loaded.workflows {
            if let Ok(doc) = serde_json::to_value(workflow) {
                collect_bound_aliases(&doc, &mut known);
            }
        }
    }
    let mut warnings = Vec::new();
    for (key, _) in vars {
        let Some((alias, _)) = env_connection_name(&key) else {
            continue;
        };
        if !known.contains(&connection_key(alias)) {
            warnings.push(format!(
                "Warning: {key} fills connection \"{}\", which no workflow binds with `connect` \
                 and no connections file holds.",
                screaming_to_lower(alias)
            ));
        }
    }
    warnings
}

/// Every alias a `"connect": { "<handle>": "<alias>" }` in `doc` names.
fn collect_bound_aliases(doc: &Value, out: &mut BTreeSet<String>) {
    match doc {
        Value::Object(map) => {
            for (key, value) in map {
                if key == "connect"
                    && let Some(bound) = value.as_object()
                {
                    out.extend(bound.values().filter_map(Value::as_str).map(connection_key));
                }
                if key == "sealed"
                    && let Some(bound) = value.as_object()
                {
                    let keys = bound.values().filter_map(|sealed| sealed["key"].as_str());
                    out.extend(keys.map(connection_key));
                }
                collect_bound_aliases(value, out);
            }
        }
        Value::Array(items) => items.iter().for_each(|v| collect_bound_aliases(v, out)),
        _ => {}
    }
}

fn register_locked_wasi_nodes(
    project_dir: &Path,
    builder: &mut EngineBuilder,
) -> Result<BTreeSet<String>, BlokError> {
    let lockfile = BlokLockfile::load_or_default(&project_dir.join("blok.lock"))?;
    let wasm_host = Arc::new(WasmHost::new(WasmHostConfig::default())?);
    let mut registered = BTreeSet::new();
    for pkg in lockfile.packages.values() {
        if pkg.kind != PackageKind::WasiComponent {
            continue;
        }
        let safe_contract = safe_rel_path(&pkg.contract_path, "cli.run")?;
        let safe_artifact = safe_rel_path(&pkg.artifact_path, "cli.run")?;
        let contract_raw = std::fs::read_to_string(project_dir.join(&safe_contract))
            .map_err(|e| cli_io("read locked contract", &e))?;
        let contract: NodeContract = serde_json::from_str(&contract_raw)
            .map_err(|e| BlokError::invalid_input(e.to_string(), "cli.run"))?;
        let artifact_abs = project_dir.join(&safe_artifact);
        let manifest_path = artifact_abs.with_file_name("wasi-manifest.json");
        let manifest_raw = std::fs::read_to_string(&manifest_path)
            .map_err(|e| cli_io("read wasi-manifest.json", &e))?;
        let manifest: WasiComponentManifestV1 = serde_json::from_str(&manifest_raw)
            .map_err(|e| BlokError::invalid_input(e.to_string(), "cli.run"))?;
        let wasm_bytes =
            std::fs::read(&artifact_abs).map_err(|e| cli_io("read component.wasm", &e))?;
        verify_sri(&wasm_bytes, &pkg.integrity, &pkg.name)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_run_lease_comes_from_blok_run_lease_ms_within_its_range() {
        assert_eq!(run_lease_ms(None).unwrap(), RUN_LEASE_MS);
        assert_eq!(run_lease_ms(Some(" ")).unwrap(), RUN_LEASE_MS);
        assert_eq!(run_lease_ms(Some("5000")).unwrap(), 5_000);
        for bad in ["2999", "3600001", "-1", "5s"] {
            let err = run_lease_ms(Some(bad)).unwrap_err();
            assert!(err.message.contains("BLOK_RUN_LEASE_MS"), "{bad}: {err:?}");
        }
    }

    #[test]
    fn run_fills_the_query_and_body_defaults_like_the_route() {
        let wf: Workflow = serde_json::from_value(json!({
            "name": "List", "version": "1.0.0",
            "trigger": { "http": { "method": "GET", "path": "/items",
                "query": { "type": "object", "properties": {
                    "page": { "type": "integer", "default": 1 },
                    "size": { "type": "integer", "default": 50 } } },
                "body": { "type": "object", "properties": { "sort": { "type": "string", "default": "new" } } } } },
            "steps": []
        }))
        .unwrap();
        let out = checked_request(&wf, json!({ "query": { "size": "10" } })).unwrap();
        assert_eq!(out["query"], json!({ "page": 1, "size": 10 }));
        assert_eq!(out["body"], json!({ "sort": "new" }));
        let bad = checked_request(&wf, json!({ "query": { "page": "x" } })).unwrap_err();
        assert_eq!(bad.code, "invalid_input");
    }

    #[test]
    fn run_hands_a_workflow_its_input_as_the_request_body() {
        let body = json!({ "name": "x" });
        assert_eq!(workflow_request(body.clone()), json!({ "body": body }));
        let whole = json!({ "body": { "name": "x" }, "query": { "page": 2 } });
        assert_eq!(workflow_request(whole.clone()), whole);
        let search = json!({ "query": "shoes", "limit": 5 });
        assert_eq!(workflow_request(search.clone()), json!({ "body": search }));
        assert_eq!(workflow_request(json!({})), json!({ "body": {} }));
    }

    #[test]
    fn serve_guards_outbound_requests_unless_told_otherwise() {
        assert_eq!(Outbound::for_server(true, None), Outbound::Guarded);
        assert_eq!(Outbound::for_server(true, Some("0")), Outbound::Guarded);
        assert_eq!(Outbound::for_server(true, Some("1")), Outbound::Open);
        assert_eq!(Outbound::for_server(true, Some(" true ")), Outbound::Open);
        assert_eq!(Outbound::for_server(false, None), Outbound::Open);
    }

    #[tokio::test]
    async fn project_engine_exposes_only_public_and_declared_env_to_workflows() {
        let dir = std::env::temp_dir().join(format!("blok-env-allowlist-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("blok.json"),
            r#"{"name":"demo","version":"0.1.0","env":["HOME"]}"#,
        )
        .unwrap();
        let project = BlokProjectConfig::load(&dir).unwrap();
        let assembled = build_project_engine(
            &dir,
            &project,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &SharedWorkers::default(),
            Arc::new(MemorySecretStore::new()),
            Outbound::Open,
        )
        .await
        .unwrap();
        let env = assembled.engine.env();
        // `cargo test` always runs with PATH and HOME set: only the declared one gets through.
        assert!(env.contains_key("HOME"), "declared HOME missing: {env:?}");
        assert!(!env.contains_key("PATH"), "undeclared PATH leaked: {env:?}");
        assert!(
            env.keys()
                .all(|k| k == "HOME" || k.starts_with(crate::project::PUBLIC_ENV_PREFIX)),
            "unexpected env keys: {:?}",
            env.keys().collect::<Vec<_>>()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
