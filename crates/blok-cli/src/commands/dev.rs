//! `blokctl dev` and `blokctl serve` (production serverless mode with HS256 JWT,
//! durable background wakeups/queue workers, and `SIGTERM` graceful drain).

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, Principal, Workflow};
use blok_engine::{
    Clock, ConcurrencyLeaseStore, DispatchStore, Engine, HostBinaryProbe, Logger, RunJournal,
    RuntimeManager, SpanSink, StudioMetadataStore, SystemClock, TraceStore,
};
use blok_http::{Authenticator, HttpRequest, JwtHs256Authenticator};
use blok_server::{
    BlokServer, BlokServerBuilder, CompositeSpanSink, JsonLogger, OtlpSpanSink,
    PrometheusMetricsRegistry, ServerConfig,
};
use blok_store_memory::MemoryStore;
use blok_store_sql::SqlStore;
use blok_triggers::{CronJob, CronScheduler, QueueWorker, SystemBinaryProbe};

use crate::commands::engine_loader::warm_polyglot_workers;
use crate::commands::workflow::build_project_engine;
use crate::project::{BlokProjectConfig, cli_io};

/// Fail-closed local dev authenticator (`Authorization: Bearer dev:<subject>`); never used in `serve`.
struct DevBearerAuthenticator;

#[async_trait]
impl Authenticator for DevBearerAuthenticator {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let header = req
            .headers
            .get("authorization")
            .or_else(|| req.headers.get("Authorization"))?
            .first()?;
        let subject = header.strip_prefix("Bearer dev:")?.trim();
        if subject.is_empty() {
            return None;
        }
        Some(Principal {
            subject: subject.to_owned(),
            tenant_id: None,
            roles: vec!["user".to_owned(), "admin".to_owned()],
            scopes: Vec::new(),
            claims: BTreeMap::new(),
        })
    }
}

struct ServerStores {
    journal: Arc<dyn RunJournal>,
    trace: Arc<dyn TraceStore>,
    metadata: Arc<dyn StudioMetadataStore>,
    dispatch: Arc<dyn DispatchStore>,
    leases: Arc<dyn ConcurrencyLeaseStore>,
    label: String,
}

struct BuiltServerBundle {
    server: BlokServer,
    engine: Arc<Engine>,
    workflows: Vec<(String, Workflow)>,
    dispatch: Arc<dyn DispatchStore>,
    leases: Arc<dyn ConcurrencyLeaseStore>,
}

/// Options for running `blokctl serve` in production / serverless containers.
#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub host: String,
    pub port: u16,
    pub db: Option<String>,
    pub memory: bool,
    pub jwt_secret: Option<String>,
    pub enable_studio: bool,
    pub studio_dir: Option<PathBuf>,
    pub enable_workers: bool,
    pub poll_ms: u64,
}

/// Assembles a ready-to-serve in-memory dev `BlokServer` without binding a TCP socket (for tests).
pub async fn build_project_dev_server(
    project_dir: &Path,
    studio_dir: Option<&Path>,
    probe: Arc<dyn HostBinaryProbe>,
) -> Result<BlokServer, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    RuntimeManager::with_builtin_catalog()
        .assert_project_ready(&project.runtimes, probe.as_ref())?;
    Ok(assemble_server(
        project_dir,
        project,
        studio_dir,
        probe,
        memory_stores(),
        Some(Arc::new(DevBearerAuthenticator)),
        true,
        false,
        true,
    )
    .await?
    .server)
}

/// Assembles a production `BlokServer` without binding a TCP socket (fail-closed auth, no `dev:` tokens).
pub async fn build_project_prod_server(
    project_dir: &Path,
    jwt_secret: Option<&str>,
    enable_studio: bool,
    studio_dir: Option<&Path>,
    probe: Arc<dyn HostBinaryProbe>,
) -> Result<BlokServer, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    RuntimeManager::with_builtin_catalog()
        .assert_project_ready(&project.runtimes, probe.as_ref())?;
    let auth = jwt_secret.filter(|s| !s.is_empty()).map(|s| {
        Arc::new(JwtHs256Authenticator::new(s.as_bytes().to_vec())) as Arc<dyn Authenticator>
    });
    Ok(assemble_server(
        project_dir,
        project,
        studio_dir,
        probe,
        memory_stores(),
        auth,
        enable_studio,
        true,
        true,
    )
    .await?
    .server)
}

/// `blokctl dev [--host 127.0.0.1] [--port 3000] [--db <url-or-path>] [--memory] [--studio-dir <path>]`.
pub async fn cmd_dev(
    project_dir: &Path,
    host: &str,
    port: u16,
    db: Option<&str>,
    memory: bool,
    studio_dir: Option<&Path>,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    RuntimeManager::with_builtin_catalog().assert_project_ready(&project.runtimes, probe)?;
    let stores = open_stores(project_dir, db, memory).await?;
    let store_label = stores.label.clone();
    let bundle = assemble_server(
        project_dir,
        project,
        studio_dir,
        Arc::new(SystemBinaryProbe::new()),
        stores,
        Some(Arc::new(DevBearerAuthenticator)),
        true,
        false,
        memory,
    )
    .await?;
    run_http_server(host, port, "dev", &store_label, true, false, 1_000, bundle).await
}

/// `blokctl serve` — production serverless server (`PORT`, `DATABASE_URL`, `BLOK_JWT_SECRET`, `--workers`, `SIGTERM` drain).
pub async fn cmd_serve(
    project_dir: &Path,
    opts: &ServeOptions,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    RuntimeManager::with_builtin_catalog().assert_project_ready(&project.runtimes, probe)?;
    let db = opts
        .db
        .clone()
        .or_else(|| std::env::var("DATABASE_URL").ok());
    let jwt_secret = opts
        .jwt_secret
        .clone()
        .or_else(|| std::env::var("BLOK_JWT_SECRET").ok());
    let auth = jwt_secret.filter(|s| !s.is_empty()).map(|s| {
        Arc::new(JwtHs256Authenticator::new(s.as_bytes().to_vec())) as Arc<dyn Authenticator>
    });

    let stores = open_stores(project_dir, db.as_deref(), opts.memory).await?;
    let store_label = stores.label.clone();
    let bundle = assemble_server(
        project_dir,
        project,
        opts.studio_dir.as_deref(),
        Arc::new(SystemBinaryProbe::new()),
        stores,
        auth,
        opts.enable_studio,
        true,
        opts.memory,
    )
    .await?;
    run_http_server(
        &opts.host,
        opts.port,
        "production",
        &store_label,
        opts.enable_studio,
        opts.enable_workers,
        opts.poll_ms,
        bundle,
    )
    .await
}

/// Spawns the cooperative background worker loop processing due durable `wait` wakeups,
/// `DispatchStore` queue jobs, and distributed `CronScheduler` ticks.
pub fn spawn_background_workers(
    engine: Arc<Engine>,
    dispatch: &Arc<dyn DispatchStore>,
    leases: &Arc<dyn ConcurrencyLeaseStore>,
    workflows: &[(String, Workflow)],
    poll_ms: u64,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    // Container PIDs are commonly 1 across replicas; mix a per-process random salt to keep leases unique.
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    let worker_id = format!(
        "blok-worker-{:08x}-{}",
        hasher.finish() & 0xffff_ffff,
        std::process::id()
    );
    let queue_workers = build_queue_workers(&engine, dispatch, &clock, workflows, &worker_id);
    let cron_scheduler = build_cron_scheduler(&engine, leases, &clock, workflows, &worker_id);
    let period = Duration::from_millis(poll_ms.max(50));
    tokio::spawn(async move {
        let mut last_cron_ms = clock.now_ms();
        loop {
            if let Err(err) = engine.process_due_wakeups(32).await {
                eprintln!("[blok-worker] wakeup error: {}", err.message);
            }
            if let Some(cron) = &cron_scheduler {
                let now_ms = clock.now_ms();
                if let Err(err) = cron.tick_window(last_cron_ms, now_ms).await {
                    eprintln!("[blok-worker] cron tick error: {}", err.message);
                }
                last_cron_ms = now_ms;
            }
            poll_queue_batch(&queue_workers).await;
            tokio::select! {
                () = tokio::time::sleep(period) => {},
                _ = shutdown.changed() => break,
            }
        }
    })
}

fn build_queue_workers(
    engine: &Arc<Engine>,
    dispatch: &Arc<dyn DispatchStore>,
    clock: &Arc<dyn Clock>,
    workflows: &[(String, Workflow)],
    worker_id: &str,
) -> Vec<QueueWorker> {
    workflows
        .iter()
        .filter_map(|(wf_id, wf)| {
            let q = wf.trigger.as_ref()?.queue.as_ref()?;
            Some(QueueWorker::new(
                Arc::clone(engine),
                Arc::clone(dispatch),
                Arc::clone(clock),
                q.name.clone(),
                wf_id.clone(),
                worker_id.to_owned(),
            ))
        })
        .collect()
}

fn build_cron_scheduler(
    engine: &Arc<Engine>,
    leases: &Arc<dyn ConcurrencyLeaseStore>,
    clock: &Arc<dyn Clock>,
    workflows: &[(String, Workflow)],
    worker_id: &str,
) -> Option<CronScheduler> {
    let mut jobs = Vec::new();
    for (wf_id, wf) in workflows {
        if let Some(c) = wf.trigger.as_ref().and_then(|t| t.cron.as_ref()) {
            match CronJob::parse(
                wf_id,
                &c.schedule,
                c.timezone.as_deref(),
                c.body.clone(),
                60_000,
            ) {
                Ok(job) => jobs.push(job),
                Err(err) => eprintln!("[blok-worker] invalid cron \"{wf_id}\": {}", err.message),
            }
        }
    }
    (!jobs.is_empty()).then(|| {
        CronScheduler::new(
            Arc::clone(engine),
            Arc::clone(leases),
            Arc::clone(clock),
            worker_id.to_owned(),
            jobs,
        )
    })
}

async fn poll_queue_batch(workers: &[QueueWorker]) {
    for worker in workers {
        for _ in 0..32 {
            match worker.poll_once().await {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(err) => {
                    eprintln!("[blok-worker] queue poll error: {}", err.message);
                    break;
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_http_server(
    host: &str,
    port: u16,
    mode: &str,
    store_label: &str,
    studio_enabled: bool,
    workers_enabled: bool,
    poll_ms: u64,
    bundle: BuiltServerBundle,
) -> Result<String, BlokError> {
    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await.map_err(|e| {
        BlokError::new(
            "server_bind_failed",
            format!("Failed to bind {addr}: {e}"),
            "cli.serve",
            ErrorCategory::Configuration,
        )
    })?;
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let worker_handle = workers_enabled.then(|| {
        spawn_background_workers(
            Arc::clone(&bundle.engine),
            &bundle.dispatch,
            &bundle.leases,
            &bundle.workflows,
            poll_ms,
            shutdown_rx,
        )
    });

    let studio_line = if studio_enabled {
        format!("\n  Studio:  http://{addr}/__blok")
    } else {
        String::new()
    };
    let workers_line = if workers_enabled {
        format!("\n  Workers: enabled (poll every {poll_ms}ms)")
    } else {
        String::new()
    };
    eprintln!(
        "Blok 3 server ({mode}) listening on http://{addr}\n  Store:   {store_label}{studio_line}{workers_line}\n  Health:  http://{addr}/health\n  OpenAPI: http://{addr}/openapi.json\n  MCP:     http://{addr}/mcp\n  Live:    ws://{addr}/__blok/realtime/ws/:channel (SSE: /__blok/realtime/sse/:channel)"
    );

    axum::serve(listener, bundle.server.into_router())
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            let _ = shutdown_tx.send(true);
        })
        .await
        .map_err(|e| BlokError::unexpected(format!("server exited: {e}"), "cli.serve"))?;

    if let Some(handle) = worker_handle {
        let _ = handle.await;
    }
    Ok(format!("Blok 3 server ({mode}) stopped gracefully.\n"))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

fn memory_stores() -> ServerStores {
    let mem = Arc::new(MemoryStore::new());
    ServerStores {
        journal: Arc::clone(&mem) as Arc<dyn RunJournal>,
        trace: Arc::clone(&mem) as Arc<dyn TraceStore>,
        metadata: Arc::clone(&mem) as Arc<dyn StudioMetadataStore>,
        dispatch: Arc::clone(&mem) as Arc<dyn DispatchStore>,
        leases: mem as Arc<dyn ConcurrencyLeaseStore>,
        label: "memory (ephemeral)".to_owned(),
    }
}

async fn open_stores(
    project_dir: &Path,
    db: Option<&str>,
    memory: bool,
) -> Result<ServerStores, BlokError> {
    if memory {
        return Ok(memory_stores());
    }
    let (dsn, label) = resolve_db_dsn(project_dir, db)?;
    let sql = Arc::new(SqlStore::connect(&dsn).await?);
    Ok(ServerStores {
        journal: Arc::clone(&sql) as Arc<dyn RunJournal>,
        trace: Arc::clone(&sql) as Arc<dyn TraceStore>,
        metadata: Arc::clone(&sql) as Arc<dyn StudioMetadataStore>,
        dispatch: Arc::clone(&sql) as Arc<dyn DispatchStore>,
        leases: sql as Arc<dyn ConcurrencyLeaseStore>,
        label,
    })
}

fn resolve_db_dsn(
    project_dir: &Path,
    explicit: Option<&str>,
) -> Result<(String, String), BlokError> {
    if let Some(raw) = explicit {
        if raw.starts_with("postgres://")
            || raw.starts_with("postgresql://")
            || raw.starts_with("sqlite:")
        {
            return Ok((raw.to_owned(), "configured database".to_owned()));
        }
        let path = PathBuf::from(raw);
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| cli_io("mkdir db parent", &e))?;
        }
        return Ok((
            format!("sqlite://{}?mode=rwc", path.display()),
            path.display().to_string(),
        ));
    }
    let dir = project_dir.join(".blok");
    std::fs::create_dir_all(&dir).map_err(|e| cli_io("mkdir .blok", &e))?;
    let path = dir.join("dev.sqlite");
    Ok((
        format!("sqlite://{}?mode=rwc", path.display()),
        path.display().to_string(),
    ))
}

#[allow(clippy::too_many_arguments)]
async fn assemble_server(
    project_dir: &Path,
    project: BlokProjectConfig,
    studio_dir: Option<&Path>,
    probe: Arc<dyn HostBinaryProbe>,
    stores: ServerStores,
    authenticator: Option<Arc<dyn Authenticator>>,
    enable_studio: bool,
    studio_require_auth: bool,
    is_memory: bool,
) -> Result<BuiltServerBundle, BlokError> {
    let obs = build_opt_in_observability(&project);
    // Avoid unbounded in-memory run/step/trace accumulation in stateless production `--memory` mode.
    let attach_stateful = !is_memory || enable_studio;
    let assembled = build_project_engine(
        project_dir,
        &project,
        attach_stateful.then(|| Arc::clone(&stores.journal)),
        attach_stateful.then(|| Arc::clone(&stores.trace)),
        obs.span_sink,
        obs.logger.clone(),
    )
    .await?;
    if let Some(polyglot) = assembled.polyglot {
        warm_polyglot_workers(&polyglot);
    }
    let engine = Arc::new(assembled.engine);
    let workflows = assembled.workflows;
    let mut builder =
        BlokServerBuilder::new(Arc::clone(&engine), workflows.clone(), assembled.shapes)
            .config(ServerConfig {
                title: project.name,
                version: project.version,
                enable_studio,
                studio_require_auth,
                enable_mcp: true,
                enable_realtime: true,
                realtime_require_auth: std::env::var("BLOK_REALTIME_REQUIRE_AUTH")
                    .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
                enforce_runtime_readiness: false,
            })
            .env(std::env::vars().collect())
            .contracts(assembled.contracts)
            .project_runtimes(project.runtimes)
            .binary_probe(probe)
            .trace_store(stores.trace)
            .metadata_store(stores.metadata)
            .journal(stores.journal);

    if let Some(log) = obs.logger {
        builder = builder.logger(log);
    }
    if let Some(reg) = obs.metrics_registry {
        builder = builder.metrics_registry(reg);
    }
    if let Some(auth) = authenticator {
        builder = builder.authenticator(auth);
    }
    if enable_studio && let Some(dir) = resolve_studio_dist_dir(project_dir, studio_dir) {
        builder = builder.studio_dist_dir(dir);
    }
    let server = configure_web_options(builder, project_dir).build()?;
    Ok(BuiltServerBundle {
        server,
        engine,
        workflows,
        dispatch: stores.dispatch,
        leases: stores.leases,
    })
}

fn configure_web_options(mut builder: BlokServerBuilder, project_dir: &Path) -> BlokServerBuilder {
    let public_dir = project_dir.join("public");
    if public_dir.join("index.html").is_file() {
        builder = builder.public_dir(public_dir);
    }
    if let Ok(raw) = std::env::var("BLOK_CORS_ORIGINS") {
        let origins: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if !origins.is_empty() {
            builder = builder.cors_origins(origins);
        }
    }
    builder
}

struct OptInObservability {
    metrics_registry: Option<Arc<PrometheusMetricsRegistry>>,
    span_sink: Option<Arc<dyn SpanSink>>,
    logger: Option<Arc<dyn Logger>>,
}

fn build_opt_in_observability(project: &BlokProjectConfig) -> OptInObservability {
    let mut sinks: Vec<Arc<dyn SpanSink>> = Vec::new();
    let metrics_registry = if project.observability.has("metrics") {
        let reg = Arc::new(PrometheusMetricsRegistry::new(&project.name));
        sinks.push(Arc::clone(&reg) as Arc<dyn SpanSink>);
        Some(reg)
    } else {
        None
    };

    if project.observability.has("tracing") {
        let endpoint = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| project.observability.otlp_endpoint.clone());
        if let Some(ep) = endpoint
            && tokio::runtime::Handle::try_current().is_ok()
        {
            sinks.push(Arc::new(OtlpSpanSink::spawn(&project.name, ep)));
        }
    }

    let span_sink = match sinks.len() {
        0 => None,
        1 => sinks.pop(),
        _ => Some(Arc::new(CompositeSpanSink::new(sinks)) as Arc<dyn SpanSink>),
    };
    let logger = project
        .observability
        .has("logging")
        .then(|| Arc::new(JsonLogger::new(&project.name)) as Arc<dyn Logger>);

    OptInObservability {
        metrics_registry,
        span_sink,
        logger,
    }
}

fn resolve_studio_dist_dir(project_dir: &Path, explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        return Some(dir.to_path_buf());
    }
    let candidate = project_dir.join("apps/studio/dist");
    if candidate.join("index.html").is_file() {
        Some(candidate)
    } else {
        None
    }
}
