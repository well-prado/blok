//! `blokctl dev` — local development server uniting HTTP triggers, `OpenAPI`, MCP, Studio UI,
//! persistent multi-runtime workers, and durable SQLite/PostgreSQL persistence.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, Principal};
use blok_engine::{HostBinaryProbe, RunJournal, RuntimeManager, StudioMetadataStore, TraceStore};
use blok_http::{Authenticator, HttpRequest};
use blok_server::{BlokServer, BlokServerBuilder, ServerConfig};
use blok_store_memory::MemoryStore;
use blok_store_sql::SqlStore;
use blok_triggers::SystemBinaryProbe;

use crate::commands::workflow::build_project_engine;
use crate::project::{BlokProjectConfig, cli_io};

/// Fail-closed local dev authenticator (`Authorization: Bearer dev:<subject>`); returns `None` otherwise.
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

struct DevStores {
    journal: Arc<dyn RunJournal>,
    trace: Arc<dyn TraceStore>,
    metadata: Arc<dyn StudioMetadataStore>,
    label: String,
}

/// Assembles a ready-to-serve in-memory `BlokServer` for a project directory without binding a TCP socket.
///
/// Always verifies host runtime readiness fail-closed first using `probe`.
pub fn build_project_dev_server(
    project_dir: &Path,
    studio_dir: Option<&Path>,
    probe: Arc<dyn HostBinaryProbe>,
) -> Result<BlokServer, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    RuntimeManager::with_builtin_catalog()
        .assert_project_ready(&project.runtimes, probe.as_ref())?;
    let mem = Arc::new(MemoryStore::new());
    let stores = DevStores {
        journal: Arc::clone(&mem) as Arc<dyn RunJournal>,
        trace: Arc::clone(&mem) as Arc<dyn TraceStore>,
        metadata: mem as Arc<dyn StudioMetadataStore>,
        label: "memory".to_owned(),
    };
    assemble_dev_server(project_dir, project, studio_dir, probe, stores)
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
    let stores = open_dev_stores(project_dir, db, memory).await?;
    let store_label = stores.label.clone();
    let server = assemble_dev_server(
        project_dir,
        project,
        studio_dir,
        Arc::new(SystemBinaryProbe::new()),
        stores,
    )?;

    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr).await.map_err(|e| {
        BlokError::new(
            "dev_bind_failed",
            format!("Failed to bind {addr}: {e}"),
            "cli.dev",
            ErrorCategory::Configuration,
        )
    })?;
    eprintln!(
        "Blok 3 dev server listening on http://{addr}\n  Store:   {store_label}\n  Studio:  http://{addr}/__blok\n  OpenAPI: http://{addr}/openapi.json\n  MCP:     http://{addr}/mcp"
    );
    axum::serve(listener, server.into_router())
        .await
        .map_err(|e| BlokError::unexpected(format!("dev server exited: {e}"), "cli.dev"))?;
    Ok("Dev server stopped.\n".to_owned())
}

async fn open_dev_stores(
    project_dir: &Path,
    db: Option<&str>,
    memory: bool,
) -> Result<DevStores, BlokError> {
    if memory {
        let mem = Arc::new(MemoryStore::new());
        return Ok(DevStores {
            journal: Arc::clone(&mem) as Arc<dyn RunJournal>,
            trace: Arc::clone(&mem) as Arc<dyn TraceStore>,
            metadata: mem as Arc<dyn StudioMetadataStore>,
            label: "memory (ephemeral)".to_owned(),
        });
    }
    let (dsn, label) = resolve_db_dsn(project_dir, db)?;
    let sql = Arc::new(SqlStore::connect(&dsn).await?);
    Ok(DevStores {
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
            return Ok((raw.to_owned(), raw.to_owned()));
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

fn assemble_dev_server(
    project_dir: &Path,
    project: BlokProjectConfig,
    studio_dir: Option<&Path>,
    probe: Arc<dyn HostBinaryProbe>,
    stores: DevStores,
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
        enable_studio: true,
        enable_mcp: true,
        enforce_runtime_readiness: false,
    })
    .contracts(assembled.contracts)
    .authenticator(Arc::new(DevBearerAuthenticator))
    .project_runtimes(project.runtimes)
    .binary_probe(probe)
    .trace_store(stores.trace)
    .metadata_store(stores.metadata)
    .journal(stores.journal);

    if let Some(dir) = resolve_studio_dist_dir(project_dir, studio_dir) {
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
