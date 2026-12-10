//! `blokctl dev` and `blokctl serve` (production serverless mode with HS256 JWT & `SIGTERM` shutdown).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, Principal};
use blok_engine::{HostBinaryProbe, RunJournal, RuntimeManager, StudioMetadataStore, TraceStore};
use blok_http::{Authenticator, HttpRequest, JwtHs256Authenticator};
use blok_server::{BlokServer, BlokServerBuilder, ServerConfig};
use blok_store_memory::MemoryStore;
use blok_store_sql::SqlStore;
use blok_triggers::SystemBinaryProbe;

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
    label: String,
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
}

/// Assembles a ready-to-serve in-memory dev `BlokServer` without binding a TCP socket (for tests).
pub fn build_project_dev_server(
    project_dir: &Path,
    studio_dir: Option<&Path>,
    probe: Arc<dyn HostBinaryProbe>,
) -> Result<BlokServer, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    RuntimeManager::with_builtin_catalog()
        .assert_project_ready(&project.runtimes, probe.as_ref())?;
    assemble_server(
        project_dir,
        project,
        studio_dir,
        probe,
        memory_stores(),
        Some(Arc::new(DevBearerAuthenticator)),
        true,
    )
}

/// Assembles a production `BlokServer` without binding a TCP socket (fail-closed auth, no `dev:` tokens).
pub fn build_project_prod_server(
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
    assemble_server(
        project_dir,
        project,
        studio_dir,
        probe,
        memory_stores(),
        auth,
        enable_studio,
    )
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
    let server = assemble_server(
        project_dir,
        project,
        studio_dir,
        Arc::new(SystemBinaryProbe::new()),
        stores,
        Some(Arc::new(DevBearerAuthenticator)),
        true,
    )?;
    run_http_server(host, port, "dev", &store_label, true, server).await
}

/// `blokctl serve` — production serverless server (`PORT`, `DATABASE_URL`, `BLOK_JWT_SECRET`, `SIGTERM` drain).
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
    let server = assemble_server(
        project_dir,
        project,
        opts.studio_dir.as_deref(),
        Arc::new(SystemBinaryProbe::new()),
        stores,
        auth,
        opts.enable_studio,
    )?;
    run_http_server(
        &opts.host,
        opts.port,
        "production",
        &store_label,
        opts.enable_studio,
        server,
    )
    .await
}

async fn run_http_server(
    host: &str,
    port: u16,
    mode: &str,
    store_label: &str,
    studio_enabled: bool,
    server: BlokServer,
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
    let studio_line = if studio_enabled {
        format!("\n  Studio:  http://{addr}/__blok")
    } else {
        String::new()
    };
    eprintln!(
        "Blok 3 server ({mode}) listening on http://{addr}\n  Store:   {store_label}{studio_line}\n  Health:  http://{addr}/health\n  OpenAPI: http://{addr}/openapi.json\n  MCP:     http://{addr}/mcp"
    );
    axum::serve(listener, server.into_router())
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|e| BlokError::unexpected(format!("server exited: {e}"), "cli.serve"))?;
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
        metadata: mem as Arc<dyn StudioMetadataStore>,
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
        metadata: sql as Arc<dyn StudioMetadataStore>,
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

fn assemble_server(
    project_dir: &Path,
    project: BlokProjectConfig,
    studio_dir: Option<&Path>,
    probe: Arc<dyn HostBinaryProbe>,
    stores: ServerStores,
    authenticator: Option<Arc<dyn Authenticator>>,
    enable_studio: bool,
) -> Result<BlokServer, BlokError> {
    let assembled = build_project_engine(
        project_dir,
        &project,
        Some(Arc::clone(&stores.journal)),
        Some(Arc::clone(&stores.trace)),
    )?;
    let mut builder = BlokServerBuilder::new(
        Arc::new(assembled.engine),
        assembled.workflows,
        assembled.shapes,
    )
    .config(ServerConfig {
        title: project.name,
        version: project.version,
        enable_studio,
        enable_mcp: true,
        enforce_runtime_readiness: false,
    })
    .contracts(assembled.contracts)
    .project_runtimes(project.runtimes)
    .binary_probe(probe)
    .trace_store(stores.trace)
    .metadata_store(stores.metadata)
    .journal(stores.journal);

    if let Some(auth) = authenticator {
        builder = builder.authenticator(auth);
    }
    if enable_studio && let Some(dir) = resolve_studio_dist_dir(project_dir, studio_dir) {
        builder = builder.studio_dist_dir(dir);
    }
    builder.build()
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
