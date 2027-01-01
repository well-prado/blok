//! `blokctl dev` and `blokctl serve` (production serverless mode with HS256 JWT,
//! durable background wakeups/queue workers, and `SIGTERM` graceful drain).

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use blok_domain::{
    BlokError, ErrorCategory, Principal, ProjectRuntimeConfig, RUNTIME_BUN, RUNTIME_NODEJS,
    RUNTIME_PYTHON3, Workflow,
};
use blok_engine::{
    Clock, ConcurrencyLeaseStore, DispatchItem, DispatchStore, Engine, HostBinaryProbe, RunJournal,
    RuntimeManager, SqlGateway, StudioMetadataStore, TraceStore, Work, freeze, rest,
};
use blok_http::{Authenticator, HttpRequest};
use blok_server::studio_api::fleet::{Fleet, Keeps};
use blok_server::{BlokServer, BlokServerBuilder, Readiness, RealtimeHub, ServerConfig};
use blok_store_memory::MemoryStore;
use blok_store_sql::{SqlKv, SqlStore};
use blok_triggers::{
    CronJob, CronScheduler, CronTickOutcome, PolyglotWorkers, QueueJobOutcome, QueueWorker,
    SystemBinaryProbe,
};
use tokio::sync::watch;

use crate::commands::dev_generation::{Generation, Settings};
use crate::commands::dev_reload::{self, DevReloader};
use crate::commands::dev_vm;
use crate::commands::engine_loader::{
    check_own_sessions, is_local_polyglot, require_polyglot_workers, runtimes_probed_at_boot,
    warm_polyglot_workers,
};
use crate::commands::obs::backend::{AlertLoop, AlertLoopParts, MetricStore};
use crate::commands::obs::wire::{Observability, Stores};
use crate::commands::query_types::visit;
use crate::commands::realtime_backplane;
use crate::commands::workflow::{SharedWorkers, build_project_engine, project_connections};
use crate::commands::{migrate, retention, wake_listen};
use crate::project::{BlokProjectConfig, cli_io, load_project_units};

/// Fail-closed local dev authenticator, never used in `serve`: `Authorization: Bearer dev:<subject>`,
/// or `dev:<subject>` in the session cookie a page app's login sets (`blok_session` or
/// `session-id`), and, when `BLOK_JWT_SECRET` is set, the real tokens `serve` takes.
pub(crate) struct DevBearerAuthenticator {
    jwt: Option<Arc<dyn Authenticator>>,
}

impl DevBearerAuthenticator {
    pub(crate) fn new() -> Self {
        let secret = std::env::var("BLOK_JWT_SECRET").ok();
        let jwt = super::auth_config::production_authenticator(secret.as_deref(), &|name| {
            std::env::var(name).ok()
        })
        .ok()
        .flatten();
        Self { jwt }
    }
}

/// The dev principal for a `dev:<subject>` token.
fn dev_principal(token: &str) -> Option<Principal> {
    let subject = token.trim().strip_prefix("dev:")?.trim();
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

#[async_trait]
impl Authenticator for DevBearerAuthenticator {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal> {
        let header = |name: &str| req.headers.get(name).and_then(|v| v.first());
        let bearer = header("authorization")
            .or_else(|| header("Authorization"))
            .and_then(|h| h.strip_prefix("Bearer "));
        if let Some(principal) = bearer.and_then(dev_principal) {
            return Some(principal);
        }
        let cookies = header("cookie").map(blok_http::parse_cookie_header);
        let from_cookie = cookies.as_ref().and_then(|jar| {
            ["blok_session", "session-id"]
                .iter()
                .find_map(|name| jar.get(*name).and_then(|t| dev_principal(t)))
        });
        if from_cookie.is_some() {
            return from_cookie;
        }
        match &self.jwt {
            Some(jwt) => jwt.authenticate(req).await,
            None => None,
        }
    }

    async fn refusal(&self, req: &HttpRequest) -> Option<&'static str> {
        if let Some(jwt) = &self.jwt {
            return jwt.refusal(req).await;
        }
        let cookies = blok_http::parse_cookie_header(req.headers.get("cookie")?.first()?);
        let sent = req.headers.contains_key("authorization")
            || ["blok_session", "session-id"]
                .iter()
                .any(|name| cookies.contains_key(*name));
        sent.then_some(
            "`blokctl dev` takes `dev:<subject>` sessions, or real ones when BLOK_JWT_SECRET is set to the secret they are signed with",
        )
    }
}

pub(super) struct ServerStores {
    journal: Arc<dyn RunJournal>,
    trace: Arc<dyn TraceStore>,
    metadata: Arc<dyn StudioMetadataStore>,
    dispatch: Arc<dyn DispatchStore>,
    leases: Arc<dyn ConcurrencyLeaseStore>,
    /// The project database lent to nodes that declare `effects: ["db"]` (`ctx.sql`, ADR 0020),
    /// with the app migrations applied (ADR 0029).
    pub sql: Arc<SqlStore>,
    /// The project database's URL when it is Postgres (the realtime backplane listens on it).
    /// Where to `LISTEN` when the project database is Postgres.
    pub listen_dsn: Option<String>,
    /// The project database's URL; `None` when it is in memory.
    dsn: Option<String>,
    label: String,
}

/// One assembled server generation: the HTTP surface, its engine and its polyglot workers.
pub(crate) struct BuiltServerBundle {
    pub server: BlokServer,
    pub generation: Generation,
    pub dispatch: Arc<dyn DispatchStore>,
    pub leases: Arc<dyn ConcurrencyLeaseStore>,
    pub marks: Arc<dyn StudioMetadataStore>,
    /// The host database, where streams live (CLOUD-8).
    pub streams: Arc<dyn SqlGateway>,
    pub polyglot: Option<Arc<PolyglotWorkers>>,
}

/// The engine served now and its workflows.
#[derive(Clone)]
pub struct Loaded {
    pub engine: Arc<Engine>,
    pub workflows: Arc<Vec<(String, Workflow)>>,
}

impl std::fmt::Debug for Loaded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loaded")
            .field("workflows", &self.workflows.len())
            .finish_non_exhaustive()
    }
}

impl From<&Generation> for Loaded {
    fn from(generation: &Generation) -> Self {
        Self {
            engine: Arc::clone(&generation.engine),
            workflows: Arc::new(generation.workflows.clone()),
        }
    }
}

/// What [`run_http_server`] serves: the router, plus what the background workers run on.
pub(crate) struct ServeApp {
    pub router: Router,
    /// What the background workers run; `dev` sends the next one on each engine reload.
    pub loaded: watch::Receiver<Loaded>,
    pub dispatch: Arc<dyn DispatchStore>,
    pub leases: Arc<dyn ConcurrencyLeaseStore>,
    /// Where each cron keeps the last tick it handled.
    pub marks: Arc<dyn StudioMetadataStore>,
    /// The host database, where streams live (CLOUD-8).
    pub streams: Arc<dyn SqlGateway>,
    /// The rules BLOK evaluates (`obs add alerting --backend blok`).
    pub alerting: Option<Alerting>,
    /// Turns true once the edge in front has drained: the app takes its requests until then.
    pub front_drained: Option<watch::Receiver<bool>>,
    /// The realtime rooms, closed when the server stops: it would wait for their streams.
    pub realtime: Arc<RealtimeHub>,
    /// Whether `POST /mcp` answers.
    pub mcp_paths: Vec<String>,
    /// Studio with its key, under `dev`.
    pub studio: Option<super::studio::Door>,
}

impl From<BuiltServerBundle> for ServeApp {
    fn from(bundle: BuiltServerBundle) -> Self {
        Self {
            realtime: Arc::clone(bundle.server.realtime_hub()),
            mcp_paths: bundle.server.mcp_paths().to_vec(),
            router: bundle.server.into_router(),
            loaded: watch::channel(Loaded::from(&bundle.generation)).1,
            dispatch: bundle.dispatch,
            leases: bundle.leases,
            marks: bundle.marks,
            streams: bundle.streams,
            alerting: None,
            front_drained: None,
            studio: None,
        }
    }
}

/// `blokctl studio serve` (BLOK-453).
#[derive(Clone)]
pub(super) struct StudioAlone {
    /// The app's address, if known.
    pub app_url: Option<String>,
}

/// How a server exposes itself over HTTP.
pub(super) struct Surface {
    authenticator: Option<Arc<dyn Authenticator>>,
    enable_studio: bool,
    studio_require_auth: bool,
    /// `--memory`: no durable store, so run history is kept only when Studio needs it.
    is_memory: bool,
    /// Only Studio, in a process that is not the app's.
    pub alone: Option<StudioAlone>,
    /// Where the app answers.
    pub port: Option<u16>,
    /// The HS256 secret production tokens are verified with. Steps that bind the `jwt`
    /// connection (the `@blok/auth` login) sign with it, unless the project binds its own.
    jwt_secret: Option<String>,
}

impl Surface {
    /// Whether a Studio in another process finds this one through the database (BLOK-453).
    fn takes_asks(&self) -> bool {
        self.studio_require_auth && !self.is_memory && self.alone.is_none()
    }

    /// `blokctl dev`: whoever reaches it is the developer.
    fn dev(port: Option<u16>, is_memory: bool) -> Self {
        Self {
            alone: None,
            port,
            authenticator: Some(Arc::new(DevBearerAuthenticator::new())),
            enable_studio: true,
            studio_require_auth: false,
            is_memory,
            jwt_secret: None,
        }
    }

    /// The production surface: HS256 JWT auth with `jwt_secret` (none: auth routes refuse).
    pub(super) fn production(
        jwt_secret: Option<String>,
        enable_studio: bool,
        is_memory: bool,
    ) -> Result<Self, BlokError> {
        let jwt_secret = jwt_secret.filter(|s| !s.is_empty());
        let authenticator =
            super::auth_config::production_authenticator(jwt_secret.as_deref(), &|name| {
                std::env::var(name).ok()
            })?;
        Ok(Self {
            authenticator,
            enable_studio,
            studio_require_auth: true,
            is_memory,
            alone: None,
            port: None,
            jwt_secret,
        })
    }
}

/// Everything a server generation is assembled from that outlives one generation: stores,
/// observability sinks, the realtime hub and the HTTP surface. `blokctl dev` assembles a new
/// generation from it on every engine reload.
pub(crate) struct ServerParts {
    pub project_dir: PathBuf,
    studio_dir: Option<PathBuf>,
    probe: Arc<dyn HostBinaryProbe>,
    pub(super) stores: ServerStores,
    surface: Surface,
    pub(super) obs: Observability,
    realtime_hub: Arc<RealtimeHub>,
    /// `ctx.kv` on the project database (ADR 0050), publishing to `realtime_hub`.
    kv: Arc<SqlKv>,
    /// Studio's catalog of blocks (BLOK-438).
    shelf: Arc<super::studio_shelf::ProjectShelf>,
    /// The workflow files Studio may edit (BLOK-442): under `dev` only.
    pub(crate) files: Option<Arc<super::studio_files::Files>>,
    /// The tests Studio runs, where it may edit.
    tests: Option<Arc<super::studio_tests::Tests>>,
    app_name: String,
    settings: Arc<super::studio_settings::Settings>,
    /// What Studio brings into the project, where it may edit (BLOK-446).
    plans: Option<Arc<super::studio_plans::Plans>>,
    /// Who writes a workflow asked for in words, where Studio may edit (BLOK-451).
    assistant: Option<Arc<crate::assistant::OwnModel>>,
    /// The edge `serve` runs in front of the app (`blok.json` `"edge"`), for Studio's panel.
    edge: Option<Arc<super::edge::Edge>>,
    /// BLOK evaluates `alerts/rules.json` over the metrics the app keeps (CLOUD-16).
    evaluates_alerts: bool,
}

/// What the alert loop needs beside the workers' engine and leases.
pub(crate) struct Alerting {
    project_dir: PathBuf,
    metrics: Arc<MetricStore>,
    store: Arc<dyn blok_alerting::AlertStore>,
    journal: Arc<dyn RunJournal>,
    fleet: Option<Arc<Fleet>>,
}

fn evaluates_alerts(project_dir: &Path, project: &BlokProjectConfig) -> bool {
    let obs = &project.observability;
    obs.has("alerting")
        && obs.keeps_metrics()
        && project_dir.join(blok_alerting::RULES_FILE).is_file()
}

impl ServerParts {
    pub(super) fn new(
        project_dir: &Path,
        project: &BlokProjectConfig,
        studio_dir: Option<&Path>,
        probe: Arc<dyn HostBinaryProbe>,
        stores: ServerStores,
        surface: Surface,
    ) -> Result<Self, BlokError> {
        let is_dev = !surface.studio_require_auth;
        let obs = Observability::from_project(project, project_dir, surface.port, is_dev);
        if surface.alone.is_none() {
            obs.start_stores();
        }
        // `--memory` keeps runs in memory: the SQLite beside them holds no journal to watch.
        if !surface.is_memory {
            obs.watch_database(&stores.sql);
        }
        obs.watch_app_metrics(project_dir, project, &stores.sql)?;
        let stores = ServerStores {
            trace: obs.trace_store(stores.trace),
            ..stores
        };
        let realtime_hub = Arc::new(RealtimeHub::new());
        realtime_backplane::connect(
            &realtime_hub,
            project,
            &stores.sql,
            stores.listen_dsn.as_deref(),
        );
        let kv = Arc::new(SqlKv::new(
            Arc::clone(&stores.sql),
            Some(Arc::clone(&realtime_hub) as Arc<dyn blok_engine::KvDeliver>),
            SqlKv::cache_entries_from(std::env::var("BLOK_KV_CACHE_ENTRIES").ok().as_deref()),
        ));
        kv.start(stores.listen_dsn.as_deref());
        if stores.sql.is_postgres() {
            blok_engine::live().connect(Arc::clone(&kv) as Arc<dyn blok_engine::KvStore>);
        }
        // `serve` runs what was deployed: nodes are added where the project is written.
        let secret = surface.jwt_secret.clone();
        let shelf = super::studio_shelf::ProjectShelf::new(project_dir, is_dev, secret);
        // What runs in production got there through Git, and so does its next version.
        let edits = surface.enable_studio && is_dev;
        let files = edits.then(|| super::studio_files::Files::start(project_dir));
        let files = files.transpose()?.map(Arc::new);
        let tests = edits.then(|| Arc::new(super::studio_tests::Tests::new(project_dir)));
        let database = match () {
            () if surface.is_memory => "memory",
            () if stores.sql.is_postgres() => "postgres",
            () => "sqlite",
        };
        let settings = super::studio_settings::Settings::new(project_dir, database, edits);
        let plans = edits.then(|| Arc::new(super::studio_plans::Plans::new(project_dir)));
        let assistant = edits.then(|| crate::assistant::OwnModel::new(project_dir));
        let assistant = assistant.transpose()?.map(Arc::new);
        Ok(Self {
            app_name: project.name.clone(),
            settings: Arc::new(settings),
            plans,
            assistant,
            shelf: Arc::new(shelf),
            files,
            tests,
            project_dir: project_dir.to_path_buf(),
            studio_dir: studio_dir.map(Path::to_path_buf),
            probe,
            stores,
            surface,
            obs,
            realtime_hub,
            kv,
            edge: None,
            evaluates_alerts: evaluates_alerts(project_dir, project),
        })
    }

    /// What Studio reads metrics, logs and alerts from. The app's own process keeps the first two.
    fn observability(&self) -> blok_server::studio_api::observability::Backends {
        let stores = match self.surface.alone {
            Some(_) => Stores::default(),
            None => self.obs.stores(),
        };
        stores.backends(self.alert_store())
    }

    /// The app, as a Studio in a process of its own reaches it; `None` in the app's own.
    fn alone(&self) -> Option<blok_server::studio_api::apart::Apart> {
        let StudioAlone { app_url } = self.surface.alone.clone()?;
        let asks = Arc::clone(&self.stores.sql) as _;
        let hears = self.stores.listen_dsn.is_some();
        let clock = Arc::new(blok_engine::SystemClock);
        Some(blok_server::studio_api::apart::Apart::new(
            asks, clock, app_url, hears,
        ))
    }

    /// The app's processes, `me` when this is one of them.
    fn fleet(&self, me: Option<String>) -> Fleet {
        let stores = self.obs.stores();
        let keeps = Keeps {
            metrics: stores.metrics.is_some(),
            logs: stores.logs.is_some(),
        };
        let clock = Arc::new(blok_engine::SystemClock);
        Fleet::new(Arc::clone(&self.stores.sql) as _, clock, me, keeps)
    }

    /// Where the alerts BLOK evaluates live, when it does.
    fn alert_store(&self) -> Option<Arc<dyn blok_alerting::AlertStore>> {
        self.evaluates_alerts
            .then(|| Arc::clone(&self.stores.sql) as Arc<dyn blok_alerting::AlertStore>)
    }

    /// What the alert loop runs on, given to it with the workers' engine.
    fn alerting(&self) -> Option<Alerting> {
        Some(Alerting {
            project_dir: self.project_dir.clone(),
            metrics: self.obs.stores().metrics?,
            store: self.alert_store()?,
            journal: Arc::clone(&self.stores.journal),
            fleet: self.surface.takes_asks().then(|| {
                let me = Some(super::studio_asks::me());
                Arc::new(self.fleet(me).for_alerts())
            }),
        })
    }

    /// Stores, observability, auth, Studio and web options, the same for every generation.
    /// Whether these parts run on the folder's own `.blok/dev.sqlite` (or in memory) outside
    /// `serve`: only there may the folder's key file seal what the connection store keeps.
    fn on_dev_database(&self, workers: &SharedWorkers) -> Result<bool, BlokError> {
        if workers.mode == Some("serve") {
            return Ok(false);
        }
        let Some(dsn) = &self.stores.dsn else {
            return Ok(true);
        };
        Ok(*dsn == resolve_db_dsn(&self.project_dir, None)?.0)
    }

    fn finish(&self, mut builder: BlokServerBuilder) -> BlokServerBuilder {
        builder = builder
            .trace_store(Arc::clone(&self.stores.trace))
            .metadata_store(Arc::clone(&self.stores.metadata))
            .journal(Arc::clone(&self.stores.journal))
            .dispatch_store(Arc::clone(&self.stores.dispatch))
            .streams(blok_server::studio_api::v1::streams::Streams {
                db: Arc::clone(&self.stores.sql) as Arc<dyn SqlGateway>,
                tier: Arc::new(|| super::stream::segments().map(|t| Arc::new(t) as _)),
            })
            .http_idempotency(Arc::clone(&self.stores.sql) as Arc<dyn blok_http::IdempotencyKeys>)
            .realtime_hub(Arc::clone(&self.realtime_hub));
        builder = builder
            .logger(Arc::clone(&self.obs.logger))
            .log_refusals(self.obs.log_refusals)
            .app_name(&self.app_name);
        if let Some(reg) = &self.obs.metrics {
            builder = builder.metrics_registry(Arc::clone(reg));
        }
        if let Some(auth) = &self.surface.authenticator {
            builder = builder.authenticator(Arc::clone(auth));
        }
        if let Some(edge) = &self.edge {
            builder = builder.edge_status(Arc::clone(edge) as _);
        }
        // Also without Studio here: one in another process asks for them.
        builder = builder.observability(self.observability());
        if self.surface.enable_studio {
            builder = builder
                .studio_screens(super::studio::screens(self.studio_dir.as_deref()))
                .studio_access(Arc::clone(&self.stores.sql) as _)
                .dashboards_dir(self.project_dir.join("dashboards"))
                .shelf(Arc::clone(&self.shelf) as _)
                .tables(Arc::clone(&self.stores.sql) as _);
        }
        if let Some(files) = &self.files {
            builder = builder.files(Arc::clone(files) as _);
            if let Some(git) = super::studio_history::GitHistory::open(self.project_dir.clone()) {
                builder = builder.history(Arc::new(git));
            }
        } else if self.surface.enable_studio && !self.surface.is_memory {
            let sql = Arc::clone(&self.stores.sql) as Arc<dyn SqlGateway>;
            builder = builder.releases(Arc::new(blok_engine::releases::Releases::new(sql)));
        }
        if let Some(tests) = &self.tests {
            builder = builder.tests(Arc::clone(tests) as _);
        }
        if self.surface.takes_asks() {
            let sql = &self.stores.sql;
            builder = builder
                .studio_asks(Arc::clone(sql) as _, Arc::clone(sql) as _)
                .fleet(self.fleet(Some(super::studio_asks::me())));
        } else if self.surface.alone.is_some() {
            builder = builder.fleet(self.fleet(None));
        }
        if let Some(plans) = &self.plans {
            builder = builder.plans(Arc::clone(plans) as _);
        }
        if let Some(assistant) = &self.assistant {
            builder = builder.assistant(Arc::clone(assistant) as _);
        }
        builder = builder.settings(Arc::clone(&self.settings) as _);
        configure_web_options(builder, &self.project_dir)
    }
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
    pub max_runs: usize,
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
    let surface = Surface::dev(None, true);
    let parts = ServerParts::new(
        project_dir,
        &project,
        studio_dir,
        probe,
        memory_stores(project_dir).await?,
        surface,
    )?;
    Ok(first_generation(&parts, &SharedWorkers::default())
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
        .assert_project_ready(&runtimes_probed_at_boot(&project.runtimes), probe.as_ref())?;
    let surface = Surface::production(jwt_secret.map(str::to_owned), enable_studio, true)?;
    let parts = ServerParts::new(
        project_dir,
        &project,
        studio_dir,
        probe,
        memory_stores(project_dir).await?,
        surface,
    )?;
    Ok(serving_generation(&parts).await?.server)
}

/// Options of `blokctl dev`.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct DevOptions {
    pub host: String,
    pub port: u16,
    pub db: Option<String>,
    pub memory: bool,
    pub studio_dir: Option<PathBuf>,
    /// Node.js, Bun and Python workers in a microVM (ADR 0026).
    pub vm: bool,
    /// Queue, cron and durable-retry workers, as `serve --workers`.
    pub workers: bool,
    /// Open Studio in the browser once the app listens.
    pub open: bool,
}

/// The VM `dev --vm` runs workers in, and the runtimes the host itself must have.
async fn dev_runtimes(
    project_dir: &Path,
    project: &BlokProjectConfig,
    in_vm: bool,
) -> Result<(Option<Arc<dev_vm::DevVm>>, ProjectRuntimeConfig), BlokError> {
    let mut probed = project.runtimes.clone();
    let vm = if in_vm {
        // Every local runtime and compiler comes with the VM's images, not from the host.
        probed.enabled.retain(|id, cfg| {
            ![RUNTIME_NODEJS, RUNTIME_BUN, RUNTIME_PYTHON3].contains(&id.as_str())
                && !is_local_polyglot(id, cfg)
        });
        Some(Arc::new(
            dev_vm::prepare(project_dir, &project.runtimes).await?,
        ))
    } else {
        None
    };
    Ok((vm, probed))
}

/// `blokctl dev [--host 127.0.0.1] [--port 3000] [--db <url-or-path>] [--memory] [--studio-dir <path>] [--vm]`.
pub async fn cmd_dev(
    project_dir: &Path,
    opts: &DevOptions,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    super::local_env::load(project_dir);
    // The edit loop: a contract whose packages changed relocks its language (ADR 0042).
    blok_triggers::polyglot::deps::set_auto_lock(true);
    let (vm, probed) = dev_runtimes(project_dir, &project, opts.vm).await?;
    RuntimeManager::with_builtin_catalog().assert_project_ready(&probed, probe)?;
    let stores = open_stores(project_dir, opts.db.as_deref(), opts.memory, opts.workers).await?;
    let store_label = stores.label.clone();
    if dev_reload::enabled() {
        migrate::watch(Arc::clone(&stores.sql), project_dir.to_path_buf());
    }
    let surface = Surface::dev(Some(opts.port), opts.memory);
    let parts = ServerParts::new(
        project_dir,
        &project,
        opts.studio_dir.as_deref(),
        Arc::new(SystemBinaryProbe::new()),
        stores,
        surface,
    )?;
    parts.settings.runs_workers(opts.workers);
    // The OTLP-wrapped store, so a shutdown flush also sends what the exporter holds.
    let trace = Arc::clone(&parts.stores.trace);
    let readiness = parts.obs.readiness();
    let (files, pages) = (parts.files.clone(), parts.files.clone());
    let dsn = parts.stores.listen_dsn.clone();
    let (alerting, stores) = (parts.alerting(), parts.obs.stores());
    let workers = SharedWorkers {
        vm,
        ..SharedWorkers::default()
    };
    let bundle = first_generation(&parts, &workers).await?;
    let mut app = if dev_reload::enabled() {
        DevReloader::start(parts, workers, bundle)
    } else {
        ServeApp::from(bundle)
    };
    app.router = named_deploy(Observability::mount(app.router, readiness));
    app.alerting = alerting;
    let open = opts.open;
    app.studio = files.map(|files| super::studio::Door { files, open });
    // Jobs another process puts on the same Postgres wake these workers too (BLOK-368).
    let _listen = wake_listen::start(dsn.as_deref(), opts.workers);
    let client = super::client::start_dev(project_dir, opts.port, pages.as_deref());
    let out = run_http_server(
        &opts.host,
        opts.port,
        "dev",
        &store_label,
        true,
        opts.workers,
        (1_000, 32),
        app,
    )
    .await;
    super::client::stop_dev(client, project_dir).await;
    flush_traces(trace.as_ref()).await;
    Observability::close_stores(stores).await;
    out
}

/// `x-blok-deploy` on what the process answers around the app too: `/ready`, `/__blok/freeze`.
pub(super) fn named_deploy(router: axum::Router) -> axum::Router {
    let id = std::env::var("BLOK_DEPLOY_ID").ok();
    blok_server::operator::with_deploy_name(router, id.as_deref())
}

/// Where the app listens: behind the edge when it is in front, else on `--host` and `--port`.
fn app_address(opts: &ServeOptions, behind: Option<std::net::SocketAddr>) -> (String, u16) {
    behind.map_or_else(
        || (opts.host.clone(), opts.port),
        |app| (app.ip().to_string(), app.port()),
    )
}

/// The project, once its runtimes are here and nothing it runs can read this process.
fn ready_to_serve(
    project_dir: &Path,
    probe: &dyn HostBinaryProbe,
) -> Result<BlokProjectConfig, BlokError> {
    if let Err(e) = blok_triggers::hide_from_own_user() {
        eprintln!("blok: handlers may read this process's environment: {e}");
    }
    let project = BlokProjectConfig::load(project_dir)?;
    RuntimeManager::with_builtin_catalog()
        .assert_project_ready(&runtimes_probed_at_boot(&project.runtimes), probe)?;
    Ok(project)
}

const STUDIO_MOVES: &str = "blok: --studio puts Studio in the app's own process and at its address. `blokctl studio serve` runs it apart, and will replace this option.";

fn given_or_env(given: Option<&String>, name: &str) -> Option<String> {
    given.cloned().or_else(|| std::env::var(name).ok())
}

/// `blokctl serve` — production serverless server (`PORT`, `DATABASE_URL`, `BLOK_JWT_SECRET`, `--workers`, `SIGTERM` drain).
pub async fn cmd_serve(
    project_dir: &Path,
    opts: &ServeOptions,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let project = ready_to_serve(project_dir, probe)?;
    // Started first, so the SSR server boots while the rest of the server does.
    let ssr = super::client::start_ssr(project_dir)?;
    let retention_ages = retention::ages(project_dir)?;
    let db = given_or_env(opts.db.as_ref(), "DATABASE_URL");
    let jwt_secret = given_or_env(opts.jwt_secret.as_ref(), "BLOK_JWT_SECRET");
    if opts.enable_studio {
        eprintln!("{STUDIO_MOVES}");
    }
    super::workers_notice::share_the_database(opts.enable_workers);
    let stores = open_stores(project_dir, db.as_deref(), opts.memory, opts.enable_workers).await?;
    let store_label = serve_store_label(&stores, opts.memory);
    let surface = Surface::production(jwt_secret, opts.enable_studio, opts.memory)?;
    let (parts, edge) = serve_parts(project_dir, &project, opts, stores, surface)?;
    let trace = Arc::clone(&parts.stores.trace);
    let bundle = serving_generation(&parts).await?;
    let connections = bundle.generation.connections.clone();
    let desk = bundle.server.ask_desk().cloned();
    keep_release(&parts, &project, opts, &bundle.generation);
    let mut app = ServeApp::from(bundle);
    let readiness = parts.obs.readiness();
    app.router = Observability::mount(app.router, readiness.clone());
    app.alerting = parts.alerting();
    let crons = served_crons(opts, &app.loaded.borrow().workflows);
    let _rest = rest_task(&parts, opts, &app.loaded, crons.clone()).await?;
    let _releases = release_task(project_dir, opts, &app)?;
    app.router = super::workers_notice::mount(app.router, opts.enable_workers);
    app.router = super::frozen::mount(app.router, &parts.stores.sql, &trace, crons);
    let (ended, draining) = drain_on_signal(readiness);
    let asks = super::studio_asks::start(desk, opts, &parts, draining.clone());
    let wake = spawn_wake_hints(&parts.stores.sql, opts.memory, draining)?;
    let _listen = connection_tasks(&parts, &project, opts, connections.as_ref());
    let retention = retention_task(&parts, opts, retention_ages);
    if ssr.is_some() {
        super::client::wait_ssr(&project_dir.join("public")).await;
    }
    let (host, port) = app_address(opts, edge.as_ref().and_then(|e| e.app));
    app.front_drained = edge.as_ref().map(|e| e.drained.clone());
    let out = run_http_server(
        &host,
        port,
        "production",
        &store_label,
        opts.enable_studio,
        opts.enable_workers,
        (opts.poll_ms, opts.max_runs),
        app,
    )
    .await;
    let _ = ended.send(true);
    if let Some(task) = retention {
        task.abort();
    }
    if let Some(task) = asks {
        let _ = task.await;
    }
    finish_edge(edge, out.is_ok()).await;
    if let Some(ssr) = ssr {
        ssr.stop().await;
    }
    flush_traces(trace.as_ref()).await;
    Observability::close_stores(parts.obs.stores()).await;
    say_last_wake(wake).await;
    out
}

/// Tells the platform when to wake the app that is about to stop.
async fn say_last_wake(wake: Option<WakeTask>) {
    if let Some((task, store)) = wake
        && let Ok(mut reporter) = task.await
    {
        reporter.report_idle(&store).await;
    }
}

/// Writes this project into its history, when it is not what ran before.
fn keep_release(
    parts: &ServerParts,
    project: &BlokProjectConfig,
    opts: &ServeOptions,
    generation: &Generation,
) {
    if !opts.memory {
        let sql = Arc::clone(&parts.stores.sql) as Arc<dyn SqlGateway>;
        super::releases::Project::of(&parts.project_dir, project, generation)
            .record(sql, chrono::Utc::now().timestamp_millis());
    }
}

/// Deletes what the project no longer keeps, beside the workers.
fn retention_task(
    parts: &ServerParts,
    opts: &ServeOptions,
    ages: blok_store_sql::RetentionAges,
) -> Option<tokio::task::JoinHandle<()>> {
    if !opts.enable_workers || opts.memory {
        return None;
    }
    eprintln!("blok: {}", retention::describe(ages));
    parts.stores.sql.spawn_retention(ages)
}

/// Starts what runs once for each published version.
fn release_task(
    project_dir: &Path,
    opts: &ServeOptions,
    app: &ServeApp,
) -> Result<Option<super::release_trigger::ReleaseTask>, BlokError> {
    if !opts.enable_workers || !background_starts() {
        return Ok(None);
    }
    let Loaded { engine, workflows } = app.loaded.borrow().clone();
    super::release_trigger::spawn(project_dir, &engine, &app.marks, &workflows)
}

/// Leaves a Postgres nobody uses alone, until work comes or falls due.
async fn rest_task(
    parts: &ServerParts,
    opts: &ServeOptions,
    loaded: &watch::Receiver<Loaded>,
    crons: Vec<CronJob>,
) -> Result<super::db_rest::RestTasks, BlokError> {
    let workflows = loaded.borrow().workflows.clone();
    let listens = parts.stores.listen_dsn.is_some();
    let sql = &parts.stores.sql;
    super::db_rest::start(sql, listens, &workflows, opts.enable_workers, crons).await
}

/// The server parts of `serve`, and the edge in front of it when `blok.json` has `"edge"`
/// (started here, so a port it cannot bind fails the start).
fn serve_parts(
    project_dir: &Path,
    project: &BlokProjectConfig,
    opts: &ServeOptions,
    stores: ServerStores,
    mut surface: Surface,
) -> Result<(ServerParts, Option<Front>), BlokError> {
    surface.port = Some(opts.port);
    let edge =
        super::edge::start_for_serve(project_dir, project.edge.as_ref(), &opts.host, opts.port)?;
    let mut parts = ServerParts::new(
        project_dir,
        project,
        opts.studio_dir.as_deref(),
        Arc::new(SystemBinaryProbe::new()),
        stores,
        surface,
    )?;
    parts.settings.runs_workers(opts.enable_workers);
    parts.edge = edge.as_ref().map(|e| Arc::clone(&e.edge));
    Ok((parts, edge.map(stop_edge_on_signal)))
}

/// The edge running in front of `serve`.
struct Front {
    /// Where the app listens instead of `--host` and `--port`, which the edge took.
    app: Option<std::net::SocketAddr>,
    drained: watch::Receiver<bool>,
    task: tokio::task::JoinHandle<()>,
}

/// On the stop signal the edge stops accepting and drains; the app serves until it has.
fn stop_edge_on_signal(edge: super::edge::ServeEdge) -> Front {
    let (tx, drained) = watch::channel(false);
    Front {
        app: edge.app,
        drained,
        task: tokio::spawn(async move {
            shutdown_signal().await;
            edge.stop().await;
            let _ = tx.send(true);
        }),
    }
}

/// Waits for the edge's drain after a clean stop; stops it at once when the app failed.
async fn finish_edge(edge: Option<Front>, clean: bool) {
    match edge.map(|e| e.task) {
        Some(task) if clean => {
            let _ = task.await;
        }
        Some(task) => task.abort(),
        None => {}
    }
}

/// `/ready` answers 503 from the first SIGTERM while in-flight requests finish; the receiver
/// turns true then too, and when the caller sends it: a server that could not take its port ends
/// without a signal (BLOK-758).
fn drain_on_signal(readiness: Readiness) -> (Arc<watch::Sender<bool>>, watch::Receiver<bool>) {
    let (tx, rx) = watch::channel(false);
    let ended = Arc::new(tx);
    let told = Arc::clone(&ended);
    tokio::spawn(async move {
        shutdown_signal().await;
        readiness.drain();
        let _ = told.send(true);
    });
    (ended, rx)
}

type WakeTask = (
    tokio::task::JoinHandle<super::wake::WakeReporter>,
    Arc<SqlStore>,
);

/// Wake hints (BLOK-136) when the platform set `BLOK_WAKE_URL` and `BLOK_WAKE_TOKEN`: checked
/// until `draining`, then sent once more after the drain. `--memory` keeps no work to wake for.
fn spawn_wake_hints(
    sql: &Arc<SqlStore>,
    memory: bool,
    draining: watch::Receiver<bool>,
) -> Result<Option<WakeTask>, BlokError> {
    let Some(target) = super::wake::WakeTarget::from_env().filter(|_| !memory) else {
        return Ok(None);
    };
    eprintln!("blok: wake hints go to {}", target.url);
    let reporter = super::wake::WakeReporter::new(target)?;
    let task = super::wake::spawn_wake_reporter(
        reporter,
        Arc::clone(sql),
        super::wake::WAKE_CHECK_EVERY,
        draining,
    );
    Ok(Some((task, Arc::clone(sql))))
}

/// Writes the traces a store still queues in memory before the process exits.
async fn flush_traces(trace: &dyn TraceStore) {
    if let Err(err) = trace.flush().await {
        eprintln!("[blok] trace flush failed: {}", err.message);
    }
}

/// A name for this process in a lease: container PIDs are commonly 1 across replicas, so a
/// per-process random salt keeps it unique.
pub(super) fn worker_id(prefix: &str) -> String {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    format!(
        "{prefix}-{:08x}-{}",
        hasher.finish() & 0xffff_ffff,
        std::process::id()
    )
}

/// Spawns the background workers, each in its own task so none waits for another: the durable
/// run claimer, one task per cron workflow (its last tick kept in `marks`), and one task per
/// queue running up to its trigger's `concurrency` jobs at once (1 when unset). The handle ends
/// once all of them drained.
pub fn spawn_background_workers(
    engine: Arc<Engine>,
    dispatch: &Arc<dyn DispatchStore>,
    leases: &Arc<dyn ConcurrencyLeaseStore>,
    marks: &Arc<dyn StudioMetadataStore>,
    workflows: &[(String, Workflow)],
    (poll_ms, max_runs): (u64, usize),
    shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    let clock = Arc::clone(engine.clock());
    let worker_id = worker_id("blok-worker");
    let period = Duration::from_millis(poll_ms.max(50));
    let mut tasks: Vec<_> = build_queue_workers(&engine, dispatch, &clock, workflows, &worker_id)
        .into_iter()
        .map(|(worker, limit)| spawn_queue(worker, limit, period, shutdown.clone()))
        .collect();
    if background_starts() {
        for cron in build_cron_schedulers(&engine, (leases, marks), &clock, workflows, &worker_id) {
            tasks.push(spawn_cron(cron, &clock, period, shutdown.clone()));
        }
    } else {
        eprintln!(
            "blok: BLOK_CRONS=off, so this process fires no cron, no channel trigger and no release trigger"
        );
    }
    tasks.push(spawn_run_claimer(engine, max_runs, period, shutdown));
    tokio::spawn(async move {
        for task in tasks {
            let _ = task.await;
        }
    })
}

/// `BLOK_CRONS=off` keeps the workers but fires no cron here: a test that runs a sweep itself, or a
/// replica that only takes jobs. Ticks nobody fired are caught up later as after a downtime.
fn crons_on(raw: Option<&str>) -> bool {
    !matches!(raw.map(str::trim), Some("off" | "0" | "false"))
}

/// Whether crons and channel triggers start runs in this process.
fn background_starts() -> bool {
    crons_on(std::env::var("BLOK_CRONS").ok().as_deref())
}

/// Ticks one cron every `period` in its own task, so no queue job nor other cron delays it.
fn spawn_cron(
    cron: CronScheduler,
    clock: &Arc<dyn Clock>,
    period: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    let clock = Arc::clone(clock);
    tokio::spawn(async move {
        loop {
            let work = freeze().background().await;
            match cron.tick(clock.now_ms()).await {
                Ok(outcomes) => outcomes.iter().for_each(log_cron_failure),
                Err(err) => eprintln!("[blok-worker] cron tick error: {}", err.told()),
            }
            drop(work);
            tokio::select! {
                () = tokio::time::sleep(period) => {},
                _ = shutdown.changed() => break,
            }
        }
    })
}

/// Without `--workers` no cron fires and no queued job runs: the banner names the ones that wait.
fn idle_workers_line(workflows: &[(String, Workflow)]) -> String {
    let idle: Vec<&str> = workflows
        .iter()
        .filter(|(_, wf)| {
            wf.trigger.as_ref().is_some_and(|t| {
                t.cron.is_some()
                    || t.queue.is_some()
                    || t.stream.is_some()
                    || t.channel.is_some()
                    || t.runs.is_some()
            })
        })
        .map(|(id, _)| id.as_str())
        .collect();
    if idle.is_empty() {
        return String::new();
    }
    format!(
        "\n  Workers: OFF, so these never run: {} (dev --workers or serve --workers runs them)",
        idle.join(", ")
    )
}

/// A cron run that failed is logged; one that waits or retries later is not a failure.
fn log_cron_failure(outcome: &CronTickOutcome) {
    if let CronTickOutcome::Executed {
        workflow_id,
        fire_at_ms,
        result: Err(err),
    } = outcome
        && err.code != blok_domain::CODE_WORKFLOW_SUSPENDED
        && err.code != blok_engine::CODE_RUN_RETRYING
        && !err.cancels_run()
    {
        eprintln!(
            "[blok-worker] cron {workflow_id} (tick {fire_at_ms}) failed with \"{}\": {}",
            err.code,
            err.told()
        );
    }
}

/// The log line of a job that ended without success; one that is tried again has none.
fn job_failure(queue: &str, outcome: &QueueJobOutcome) -> Option<String> {
    let (job_id, error, end) = match outcome {
        QueueJobOutcome::FailedPermanent { job_id, error } => (job_id, error, "failed"),
        QueueJobOutcome::DeadLettered { job_id, error, .. } => {
            (job_id, error, "went to the dead letters")
        }
        QueueJobOutcome::Completed { .. }
        | QueueJobOutcome::Retried { .. }
        | QueueJobOutcome::Cancelled { .. }
        | QueueJobOutcome::Waiting { .. } => return None,
    };
    Some(format!(
        "[blok-worker] queue {queue}: job {job_id} {end} with \"{}\": {}",
        error.code,
        error.told()
    ))
}

/// Serves one queue: claims for its free slots (up to `limit` jobs run here at once), then waits
/// for a wake-up, for a job to end or for `period`. A claim that found the queue empty is not
/// repeated when a job ends, only at the next wake-up or poll. While there is a backlog, each slot
/// that ends a job claims its own next one, so the slots claim side by side instead of queuing
/// behind this loop (CLOUD-221). On shutdown it claims no more and lets the jobs in flight finish.
fn spawn_queue(
    worker: QueueWorker,
    limit: usize,
    period: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    // Subscribed before the first claim, so a job queued from then on is never slept through.
    let mut wake = blok_engine::wakeups().queue(worker.queue());
    let slot = QueueSlot {
        worker: Arc::new(worker),
        backlog: Arc::new(AtomicBool::new(true)),
        shutdown: shutdown.clone(),
    };
    tokio::spawn(async move {
        let mut running = tokio::task::JoinSet::new();
        let mut more = true;
        // From the last claim, not from the last job that ended: a delayed job falls due silently.
        let mut next_poll = tokio::time::Instant::now() + period;
        loop {
            while more && running.len() < limit && !*shutdown.borrow() {
                next_poll = tokio::time::Instant::now() + period;
                more = slot.fill(limit, &mut running).await;
            }
            slot.backlog.store(more, Ordering::Relaxed);
            let polls = async {
                tokio::time::sleep_until(next_poll).await;
                rest().over().await;
            };
            tokio::select! {
                () = polls => {
                    more = true;
                    next_poll = tokio::time::Instant::now() + period;
                },
                // A job that went back to its queue may be due at once.
                Some(back) = running.join_next(), if !running.is_empty() => {
                    more |= back.unwrap_or(true);
                },
                Ok(()) = wake.changed() => more = true,
                _ = shutdown.changed() => break,
            }
        }
        while running.join_next().await.is_some() {}
    })
}

/// What each slot of a queue runs jobs with.
#[derive(Clone)]
struct QueueSlot {
    worker: Arc<QueueWorker>,
    /// Jobs may be waiting, so a slot that ends one claims the next. Only a hint: the queue's loop
    /// claims again after a slot stops.
    backlog: Arc<AtomicBool>,
    shutdown: watch::Receiver<bool>,
}

impl QueueSlot {
    /// Claims once for the slots `running` leaves free and starts what it got (each task ends with
    /// whether a job of its went back to the queue); whether claiming again now may find more.
    async fn fill(&self, limit: usize, running: &mut tokio::task::JoinSet<bool>) -> bool {
        let work = freeze().background().await;
        let claim = rest().looking(self.worker.claim_many(limit - running.len()));
        let Some(claimed) = freeze().unless_lost(claim).await else {
            return true;
        };
        let claimed = match claimed {
            Ok(claimed) => claimed,
            Err(err) => {
                eprintln!("[blok-worker] queue poll error: {}", err.message);
                return false;
            }
        };
        for job in claimed.jobs {
            running.spawn(self.clone().run(job, freeze().work()));
        }
        drop(work);
        claimed.more
    }

    /// Runs `job`, then the next ones while the queue has a backlog; whether one went back to it.
    /// `work` keeps the process from being frozen meanwhile.
    async fn run(self, job: DispatchItem, work: Work<'static>) -> bool {
        let _work = work;
        let mut back = false;
        let mut next = Some(job);
        while let Some(job) = next.take() {
            let queue = job.queue.clone();
            back |= match self.worker.run(job).await {
                Ok(outcome) => {
                    if let Some(line) = job_failure(&queue, &outcome) {
                        eprintln!("{line}");
                    }
                    matches!(outcome, QueueJobOutcome::Retried { .. })
                }
                Err(err) => {
                    eprintln!("[blok-worker] queue job error: {}", err.told());
                    true
                }
            };
            if !self.backlog.load(Ordering::Relaxed) || *self.shutdown.borrow() {
                break;
            }
            // An error here is the queue loop's to report: it claims as soon as this slot stops.
            let claim = freeze().unless_lost(self.worker.claim()).await;
            next = claim.and_then(Result::ok).flatten();
        }
        back
    }
}

/// Executes durable runs this process claims, up to `max_runs` at once: due wake-ups and runs
/// whose holder stopped renewing its lease (ADR 0022). On shutdown, the runs in flight finish.
fn spawn_run_claimer(
    engine: Arc<Engine>,
    max_runs: usize,
    period: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    let mut wake = blok_engine::wakeups().runs();
    tokio::spawn(async move {
        let mut running = tokio::task::JoinSet::new();
        loop {
            let free = u32::try_from(max_runs.saturating_sub(running.len())).unwrap_or(u32::MAX);
            let work = freeze().background().await;
            let scan = rest().looking(claim_and_scan(&engine, free, &mut running));
            // Given up after a thaw: the next round starts on connections of its own.
            let _ = freeze().unless_lost(scan).await;
            drop(work);
            tokio::select! {
                () = rest().pause(period) => {},
                Some(_) = running.join_next(), if !running.is_empty() => {},
                Ok(()) = wake.changed() => {},
                _ = shutdown.changed() => break,
            }
        }
        while running.join_next().await.is_some() {}
    })
}

/// Claims up to `free` runs into `running`, then alerts of the steps past their `deadline` (once,
/// whichever replica sees them; CLOUD-34).
async fn claim_and_scan(engine: &Arc<Engine>, free: u32, running: &mut tokio::task::JoinSet<()>) {
    if free > 0 {
        match engine.claim_runs(free).await {
            Ok(claimed) => {
                for run in claimed {
                    let (engine, work) = (Arc::clone(engine), freeze().work());
                    // A failed or suspended run is recorded in the journal.
                    running.spawn(async move {
                        drop(engine.run_claimed(run).await);
                        drop(work);
                    });
                }
            }
            Err(err) => eprintln!("[blok-worker] claim error: {}", err.message),
        }
    }
    if let Err(err) = engine.alert_deadlines(100).await {
        eprintln!("[blok-worker] deadline scan error: {}", err.message);
    }
    if let Err(err) = engine.tell_failures(200).await {
        eprintln!("[blok-worker] failure scan error: {}", err.message);
    }
}

fn build_queue_workers(
    engine: &Arc<Engine>,
    dispatch: &Arc<dyn DispatchStore>,
    clock: &Arc<dyn Clock>,
    workflows: &[(String, Workflow)],
    worker_id: &str,
) -> Vec<(QueueWorker, usize)> {
    workflows
        .iter()
        .filter_map(|(wf_id, wf)| {
            let q = wf.trigger.as_ref()?.queue.as_ref()?;
            let slots = q.concurrency.unwrap_or(1).max(1);
            let worker = QueueWorker::new(
                Arc::clone(engine),
                Arc::clone(dispatch),
                Arc::clone(clock),
                q.name.clone(),
                wf_id.clone(),
                worker_id.to_owned(),
            )
            .with_dead_letter(q.dead_letter)
            .with_fair(q.fair)
            .with_in_order(slots == 1);
            let worker = match q.max_attempts {
                Some(max) => worker.with_max_attempts(max),
                None => worker,
            };
            Some((worker, slots))
        })
        .collect()
}

/// One scheduler per cron workflow, each ticked in its own task: a cron whose run hangs (a
/// reconciliation waiting on a PSP) holds no other cron of this replica.
fn build_cron_schedulers(
    engine: &Arc<Engine>,
    (leases, marks): (
        &Arc<dyn ConcurrencyLeaseStore>,
        &Arc<dyn StudioMetadataStore>,
    ),
    clock: &Arc<dyn Clock>,
    workflows: &[(String, Workflow)],
    worker_id: &str,
) -> Vec<CronScheduler> {
    cron_jobs(workflows)
        .into_iter()
        .map(|job| {
            CronScheduler::new(
                Arc::clone(engine),
                Arc::clone(leases),
                Arc::clone(clock),
                worker_id.to_owned(),
                vec![job],
            )
            .with_marks(Arc::clone(marks))
        })
        .collect()
}

/// The crons this process fires itself.
fn served_crons(opts: &ServeOptions, workflows: &[(String, Workflow)]) -> Vec<CronJob> {
    if opts.enable_workers && background_starts() {
        cron_jobs(workflows)
    } else {
        Vec::new()
    }
}

/// The cron of each workflow that has one; an invalid one is logged and left out.
fn cron_jobs(workflows: &[(String, Workflow)]) -> Vec<CronJob> {
    let mut jobs = Vec::new();
    for (wf_id, wf) in workflows {
        let Some(c) = wf.trigger.as_ref().and_then(|t| t.cron.as_ref()) else {
            continue;
        };
        match CronJob::parse(
            wf_id,
            &c.schedule,
            c.timezone.as_deref(),
            c.body.clone(),
            // A tick's lease outlives any replica that could still reach it (a paused one).
            86_400_000,
        ) {
            Ok(job) => jobs.push(job),
            Err(err) => eprintln!("[blok-worker] invalid cron \"{wf_id}\": {}", err.message),
        }
    }
    jobs
}

fn studio_line(
    host: &str,
    port: u16,
    enabled: bool,
    door: Option<&super::studio::Door>,
) -> Result<String, BlokError> {
    let base = super::studio::browser_base(host, port);
    let link = match door {
        Some(door) => door.opened(&base)?,
        None if enabled => base + "/__blok/studio",
        None => return Ok(String::new()),
    };
    Ok(format!("\n  Studio:  {link}"))
}

#[allow(clippy::too_many_arguments)]
async fn run_http_server(
    host: &str,
    port: u16,
    mode: &str,
    store_label: &str,
    studio_enabled: bool,
    workers_enabled: bool,
    (poll_ms, max_runs): (u64, usize),
    mut app: ServeApp,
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
    let linger = super::linger::from_env(mode == "dev")?;
    let loaded = app.loaded.clone();
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let first = loaded.borrow().clone();
    let (alerts_line, alerts) = start_alerts(&mut app, workers_enabled, &shutdown_rx)?;
    let workers = workers_enabled.then(|| {
        let host = WorkerHost {
            dispatch: app.dispatch,
            leases: app.leases,
            marks: app.marks,
            streams: app.streams,
            live: app.realtime.live_host(),
            poll: (poll_ms, max_runs),
        };
        tokio::spawn(host.run(app.loaded, shutdown_rx))
    });

    let studio_line = studio_line(host, port, studio_enabled, app.studio.as_ref())?;
    let mcp_line = app.mcp_paths.iter().fold(String::new(), |lines, path| {
        lines + "\n  MCP:     http://" + &addr + path
    });
    let workers_line = if workers_enabled {
        format!("\n  Workers: enabled (poll every {poll_ms}ms, up to {max_runs} runs at once)")
    } else {
        idle_workers_line(&first.workflows)
    };
    eprintln!(
        "Blok 3 server ({mode}) listening on http://{addr}\n  Store:   {store_label}{studio_line}{workers_line}{alerts_line}\n  Health:  http://{addr}/health\n  OpenAPI: http://{addr}/openapi.json{mcp_line}\n  Live:    ws://{addr}/__blok/realtime/ws/:channel (SSE: /__blok/realtime/sse/:channel)"
    );

    axum::serve(
        listener,
        app.router
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let signal = shutdown_signal().await;
        loaded.borrow().engine.stopping();
        let _ = shutdown_tx.send(true);
        // The edge in front is the one the network reaches, and it has closed its port already.
        if app.front_drained.is_none() {
            super::linger::hold(signal, linger).await;
        }
        app.realtime.close();
        wait_drained(app.front_drained).await;
    })
    .await
    .map_err(|e| BlokError::unexpected(format!("server exited: {e}"), "cli.serve"))?;

    for handle in workers.into_iter().chain(alerts) {
        let _ = handle.await;
    }
    Ok(format!("Blok 3 server ({mode}) stopped gracefully.\n"))
}

/// What `--workers` runs beside the engine: queues, crons and durable runs, streams, and channel
/// triggers.
struct WorkerHost {
    dispatch: Arc<dyn DispatchStore>,
    leases: Arc<dyn ConcurrencyLeaseStore>,
    marks: Arc<dyn StudioMetadataStore>,
    streams: Arc<dyn SqlGateway>,
    live: Arc<dyn blok_http::live::LiveHost>,
    poll: (u64, usize),
}

/// The workers of one engine. Each task ends once its work in flight did, after `stop`.
struct WorkerSet {
    stop: watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl WorkerHost {
    fn start(&self, loaded: &Loaded) -> WorkerSet {
        let (engine, workflows) = (&loaded.engine, &loaded.workflows);
        let (stop, stopped) = watch::channel(false);
        let mut tasks = vec![super::stream_workers::spawn_stream_workers(
            engine,
            Arc::clone(&self.streams),
            workflows,
            self.poll.0,
            stopped.clone(),
        )];
        if background_starts() {
            tasks.push(super::channel_workers::spawn_channel_workers(
                engine,
                &self.leases,
                &self.live,
                workflows,
                &worker_id("blok-channel"),
                &stopped,
            ));
        }
        tasks.push(spawn_background_workers(
            Arc::clone(engine),
            &self.dispatch,
            &self.leases,
            &self.marks,
            workflows,
            self.poll,
            stopped,
        ));
        WorkerSet { stop, tasks }
    }

    /// Keeps the workers on the engine served now, until `shutdown`: a reload starts new ones and
    /// stops the old, which take nothing more and finish what they run on the version it started
    /// with. Ends once every one of them did.
    async fn run(self, mut loaded: watch::Receiver<Loaded>, mut shutdown: watch::Receiver<bool>) {
        let first = loaded.borrow_and_update().clone();
        let mut current = self.start(&first);
        let mut ending = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                Ok(()) = loaded.changed() => {},
                Some(_) = ending.join_next(), if !ending.is_empty() => continue,
                _ = shutdown.changed() => break,
            }
            let next = loaded.borrow_and_update().clone();
            current.stop.send_replace(true);
            ending.spawn(current.end());
            current = self.start(&next);
        }
        ending.spawn(current.end());
        while ending.join_next().await.is_some() {}
    }
}

impl WorkerSet {
    async fn end(self) {
        self.stop.send_replace(true);
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

/// Starts the alert loop with the workers, and the banner's line about it.
#[allow(clippy::type_complexity)]
fn start_alerts(
    app: &mut ServeApp,
    workers_enabled: bool,
    shutdown: &watch::Receiver<bool>,
) -> Result<(&'static str, Option<tokio::task::JoinHandle<()>>), BlokError> {
    match app.alerting.take() {
        Some(alerting) if workers_enabled => {
            let handle = alert_loop(alerting, app)?.spawn(shutdown.clone());
            Ok(("\n  Alerts:  alerts/rules.json", Some(handle)))
        }
        Some(_) => Ok((
            "\n  Alerts:  OFF, dev --workers or serve --workers evaluates alerts/rules.json",
            None,
        )),
        None => Ok(("", None)),
    }
}

/// The loop that evaluates `alerting` beside the workers of `app`.
fn alert_loop(alerting: Alerting, app: &ServeApp) -> Result<AlertLoop, BlokError> {
    AlertLoop::new(AlertLoopParts {
        project_dir: alerting.project_dir,
        metrics: alerting.metrics,
        alerts: alerting.store,
        leases: Arc::clone(&app.leases),
        journal: alerting.journal,
        loaded: app.loaded.clone(),
        fleet: alerting.fleet,
        owner: worker_id("blok-alerts"),
    })
}

/// Waits until the edge in front has drained, when there is one.
async fn wait_drained(front: Option<watch::Receiver<bool>>) {
    if let Some(mut drained) = front {
        let _ = drained.wait_for(|done| *done).await;
    }
}

/// What asked the process to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopSignal {
    Interrupt,
    Terminate,
}

pub(crate) async fn shutdown_signal() -> StopSignal {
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
        () = ctrl_c => StopSignal::Interrupt,
        () = terminate => StopSignal::Terminate,
    }
}

/// What `serve` prints as its store; on SQLite, also when to move to Postgres (BLOK-54).
fn serve_store_label(stores: &ServerStores, memory: bool) -> String {
    if memory || stores.sql.pool_stats().is_some() {
        return stores.label.clone();
    }
    format!(
        "{} (SQLite: one connection, about 850 durable runs/s and 2,500 reads/s, and a step that writes \
         holds it until it ends; use Postgres for more than one replica or slow steps that write: \
         https://github.com/well-prado/blok/blob/main/docs/performance/hardening-2026-12.md)",
        stores.label
    )
}

/// `--memory`: nothing outlives the process. Blocks still get a database, an in-memory SQLite,
/// with the app migrations applied.
async fn memory_stores(project_dir: &Path) -> Result<ServerStores, BlokError> {
    let sql = Arc::new(SqlStore::in_memory_sqlite().await?);
    migrate::apply_at_boot(&sql, project_dir).await?;
    let mem = Arc::new(MemoryStore::new());
    Ok(ServerStores {
        journal: Arc::clone(&mem) as Arc<dyn RunJournal>,
        trace: Arc::clone(&mem) as Arc<dyn TraceStore>,
        metadata: Arc::clone(&mem) as Arc<dyn StudioMetadataStore>,
        dispatch: Arc::clone(&mem) as Arc<dyn DispatchStore>,
        leases: mem as Arc<dyn ConcurrencyLeaseStore>,
        sql,
        listen_dsn: None,
        dsn: None,
        label: "memory (ephemeral)".to_owned(),
    })
}

/// Connections per Postgres pool of the nodes (`BLOK_DB_POOL_MAX`, default 10), read-write and
/// read-only, plus half of it (at least one) for BLOK's own journal, leases and queues, or one
/// per worker slot ([`worker_slots`]) up to this number when that is more: a replica opens up to
/// 2.5 times this, 3 times with busy queues; small servers (Azure B1ms: 35) need it lower.
fn db_pool_max() -> Result<u32, BlokError> {
    let Ok(raw) = std::env::var("BLOK_DB_POOL_MAX") else {
        return Ok(10);
    };
    raw.trim()
        .parse::<u32>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| {
            BlokError::invalid_input(
                format!("BLOK_DB_POOL_MAX must be a whole number above 0, not \"{raw}\""),
                "cli.serve",
            )
        })
}

/// Traces kept per second of runs that succeeded, changed nothing the journal follows and took under
/// a second (`BLOK_TRACE_RUNS_PER_SECOND`, default 200; 0 or `all` keeps every one). At thousands
/// of requests a second, their history cost as much as answering them.
fn plain_runs_kept() -> Result<u32, BlokError> {
    let Ok(raw) = std::env::var("BLOK_TRACE_RUNS_PER_SECOND") else {
        return Ok(200);
    };
    if raw.trim() == "all" {
        return Ok(0);
    }
    raw.trim().parse::<u32>().map_err(|_| {
        BlokError::invalid_input(
            format!("BLOK_TRACE_RUNS_PER_SECOND must be a whole number or \"all\", not \"{raw}\""),
            "cli.serve",
        )
    })
}

/// How long boot waits for a database that is still starting (`BLOK_DB_WAIT_SECONDS`): for a server
/// that sleeps with its app. Unset or 0: boot fails as soon as the database does.
fn db_wait() -> Result<Option<Duration>, BlokError> {
    let Ok(raw) = std::env::var("BLOK_DB_WAIT_SECONDS") else {
        return Ok(None);
    };
    parse_db_wait(&raw)
}

fn parse_db_wait(raw: &str) -> Result<Option<Duration>, BlokError> {
    let seconds = raw.trim().parse::<u32>().map_err(|_| {
        BlokError::invalid_input(
            format!("BLOK_DB_WAIT_SECONDS must be a whole number of seconds, not \"{raw}\""),
            "cli.serve",
        )
    })?;
    Ok((seconds > 0).then(|| Duration::from_secs(seconds.into())))
}

/// How many of BLOK's own statements `--workers` may run at once: one per job a queue runs at a
/// time, per stream partition and per stream source, and one for the run claimer.
fn worker_slots(workflows: &[(String, Workflow)]) -> u32 {
    let slots = workflows.iter().filter_map(|(_, wf)| wf.trigger.as_ref());
    slots.fold(1, |sum: u32, t| {
        let queue = t.queue.as_ref().map_or(0, |q| {
            u32::try_from(q.concurrency.unwrap_or(1).max(1)).unwrap_or(u32::MAX)
        });
        let stream = t
            .stream
            .as_ref()
            .map_or(0, |s| s.partition_count() + u32::from(s.source.is_some()));
        sum.saturating_add(queue).saturating_add(stream)
    })
}

async fn open_stores(
    project_dir: &Path,
    db: Option<&str>,
    memory: bool,
    workers: bool,
) -> Result<ServerStores, BlokError> {
    if memory {
        return memory_stores(project_dir).await;
    }
    let stores = connect_stores(project_dir, db, workers).await?;
    migrate::apply_at_boot(&stores.sql, project_dir).await?;
    Ok(stores)
}

/// The stores of a database, with the tables of BLOK and none of the app's.
pub(super) async fn connect_stores(
    project_dir: &Path,
    db: Option<&str>,
    workers: bool,
) -> Result<ServerStores, BlokError> {
    let (dsn, label) = resolve_db_dsn(project_dir, db)?;
    let slots = if workers && dsn.starts_with("postgres") {
        worker_slots(&load_project_units(project_dir)?.workflows)
    } else {
        0
    };
    if let Some(patience) = db_wait()? {
        eprintln!(
            "blok: waiting up to {} s for the database",
            patience.as_secs()
        );
        SqlStore::wait_until_reachable(&dsn, patience).await?;
    }
    let store = SqlStore::connect_for_workers(&dsn, db_pool_max()?, slots).await?;
    store.keep_plain_runs(plain_runs_kept()?);
    let sql = Arc::new(crate::journal_key::sealed(store).await?);
    let listen_at = sql
        .is_postgres()
        .then(|| super::listen_dsn::listen_dsn(&dsn))
        .transpose()?;
    super::listen_dsn::check(&sql, listen_at.as_deref());
    Ok(ServerStores {
        journal: Arc::clone(&sql) as Arc<dyn RunJournal>,
        trace: Arc::clone(&sql) as Arc<dyn TraceStore>,
        metadata: Arc::clone(&sql) as Arc<dyn StudioMetadataStore>,
        dispatch: Arc::clone(&sql) as Arc<dyn DispatchStore>,
        leases: Arc::clone(&sql) as Arc<dyn ConcurrencyLeaseStore>,
        listen_dsn: listen_at,
        dsn: Some(dsn),
        sql,
        label,
    })
}

pub(crate) fn resolve_db_dsn(
    project_dir: &Path,
    explicit: Option<&str>,
) -> Result<(String, String), BlokError> {
    if let Some(raw) = explicit {
        if raw.starts_with("postgres://") || raw.starts_with("postgresql://") {
            return Ok((raw.to_owned(), "configured database".to_owned()));
        }
        if raw.starts_with("sqlite:") {
            return Ok((sqlite_creating(raw)?, "configured database".to_owned()));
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

/// A `sqlite:` URL that creates its file (and folder) when missing, as a bare path does
/// (BLOK-202): `mode=rwc` unless the URL sets a mode, or is in memory.
fn sqlite_creating(raw: &str) -> Result<String, BlokError> {
    let rest = raw
        .strip_prefix("sqlite://")
        .or_else(|| raw.strip_prefix("sqlite:"))
        .unwrap_or(raw);
    let (file, query) = rest.split_once('?').unwrap_or((rest, ""));
    if file.is_empty() || file.contains(":memory:") || query.contains("mode=") {
        return Ok(raw.to_owned());
    }
    if let Some(parent) = Path::new(file).parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| cli_io("mkdir db parent", &e))?;
    }
    let query = if query.is_empty() {
        "mode=rwc".to_owned()
    } else {
        format!("{query}&mode=rwc")
    };
    Ok(format!("sqlite://{file}?{query}"))
}

/// The listeners under `serve`: `blok_wake` for the workers (CLOUD-36) and what a Studio elsewhere
/// asks of the numbers and lines this process keeps (BLOK-456), and the `db` connection
/// store's (CLOUD-21) `LISTEN blok_secrets` on Postgres plus, with `--workers`, the hourly sweep of
/// retiring versions and of the read log.
fn connection_tasks(
    parts: &ServerParts,
    project: &BlokProjectConfig,
    opts: &ServeOptions,
    connections: Option<&Arc<crate::connection_store::Connections>>,
) -> (
    Option<wake_listen::WakeListener>,
    [Option<crate::connection_store::SecretsListener>; 2],
) {
    let listens = opts.enable_workers || parts.obs.stores().any();
    let wake = wake_listen::start(parts.stores.listen_dsn.as_deref(), listens);
    let listen =
        crate::connection_store::listen(parts.stores.listen_dsn.as_deref(), &project.connections);
    let upkeep = connections
        .filter(|_| opts.enable_workers && !opts.memory)
        .and_then(|held| crate::connection_store::housekeeping(held, &project.connections));
    (wake, [listen, upkeep])
}

/// Assembles the first server generation and starts warming its polyglot workers.
async fn first_generation(
    parts: &ServerParts,
    workers: &SharedWorkers,
) -> Result<BuiltServerBundle, BlokError> {
    let bundle = assemble_server(parts, workers).await?;
    if let Some(polyglot) = &bundle.polyglot {
        warm_polyglot_workers(polyglot);
    }
    Ok(bundle)
}

/// Assembles the production server and starts every polyglot worker before it may bind: `serve`
/// probes no compilers (a deploy image has none), so a worker that cannot run fails the boot here.
async fn serving_generation(parts: &ServerParts) -> Result<BuiltServerBundle, BlokError> {
    let workers = SharedWorkers {
        mode: Some("serve"),
        ..SharedWorkers::default()
    };
    let bundle = assemble_server(parts, &workers).await?;
    if let Some(polyglot) = &bundle.polyglot {
        require_polyglot_workers(polyglot).await?;
    }
    if let (Some(auth), Some(secret)) = (&parts.surface.authenticator, &parts.surface.jwt_secret) {
        let workflows = &bundle.generation.workflows;
        check_own_sessions(&parts.project_dir, workflows, secret, auth.as_ref()).await?;
    }
    Ok(bundle)
}

/// Assembles one server generation from `parts`: reads `blok.json`, the contracts and the
/// workflows, builds the engine on `workers` and the HTTP surface around it.
pub(crate) async fn assemble_server(
    parts: &ServerParts,
    workers: &SharedWorkers,
) -> Result<BuiltServerBundle, BlokError> {
    let settings = Settings::read(&parts.project_dir);
    let project = BlokProjectConfig::load(&parts.project_dir)?;
    // Avoid unbounded in-memory run/step/trace accumulation in stateless production `--memory` mode.
    let attach_stateful = !parts.surface.is_memory || parts.surface.enable_studio;
    let sql = parts
        .obs
        .sql_gateway(Arc::clone(&parts.stores.sql) as Arc<dyn SqlGateway>);
    let connections = project_connections(
        &parts.project_dir,
        &project,
        parts.surface.jwt_secret.as_deref(),
        Some(Arc::clone(&sql)),
        parts.on_dev_database(workers)?,
        workers.mode != Some("serve"),
    )
    .await?;
    let assembled = build_project_engine(
        &parts.project_dir,
        &project,
        attach_stateful.then(|| Arc::clone(&parts.stores.journal)),
        attach_stateful.then(|| Arc::clone(&parts.stores.trace)),
        Some(sql),
        Some(Arc::clone(&parts.kv) as Arc<dyn blok_engine::KvStore>),
        Some(Arc::clone(&parts.stores.metadata)),
        parts.obs.span_sink.clone(),
        Some(Arc::clone(&parts.obs.logger)),
        workers,
        Arc::clone(&connections.store),
        crate::commands::engine_loader::Outbound::for_server(
            parts.surface.studio_require_auth,
            std::env::var("BLOK_HTTP_ALLOW_PRIVATE").ok().as_deref(),
        ),
    )
    .await?;
    if workers.mode == Some("serve") {
        for note in super::workflow::outside_writes_note(&assembled.workflows).lines() {
            eprintln!("blok: {note}");
        }
    }
    if let Some(polyglot) = &assembled.polyglot {
        parts.obs.watch_workers(polyglot);
    }
    if !assembled.interpreters.is_empty() {
        parts
            .obs
            .watch_interpreters(&workers.pool, assembled.interpreters);
    }
    parts.obs.declare_errors(&assembled.contracts);
    let generation = Generation {
        engine: Arc::new(assembled.engine),
        workflows: assembled.workflows,
        shapes: assembled.shapes,
        contracts: Arc::new(assembled.contracts),
        files: assembled.workflow_files,
        reader: assembled.workflow_reader,
        settings,
        connections: Some(connections),
    };
    serve_generation(parts, &project, generation, assembled.polyglot).await
}

/// Whether a workflow revokes tokens (`jwt/revoke@1`): only then does each signed-in request look
/// its token up.
fn revokes_tokens(workflows: &[(String, Workflow)]) -> bool {
    let mut found = false;
    for (_, workflow) in workflows {
        visit(&workflow.steps, &mut |step| {
            found |= step.node == blok_engine::nodes::jwt_revoke::ID;
        });
    }
    found
}

/// The HTTP surface around `generation`'s engine. `blokctl dev` also builds it around a
/// generation whose edited workflows alone were reloaded.
pub(crate) async fn serve_generation(
    parts: &ServerParts,
    project: &BlokProjectConfig,
    generation: Generation,
    polyglot: Option<Arc<PolyglotWorkers>>,
) -> Result<BuiltServerBundle, BlokError> {
    if parts.surface.enable_studio {
        // dev: the page components' props follow each edit of a workflow.
        super::query_types::write_dev_page_types(
            &parts.project_dir,
            parts.stores.dsn.as_deref(),
            &generation,
        )
        .await;
    }
    let builder = BlokServerBuilder::new(
        Arc::clone(&generation.engine),
        generation.workflows.clone(),
        generation.shapes.clone(),
    )
    .config(server_config(project, &parts.surface))
    .env(std::env::vars().collect())
    .contracts(Arc::clone(&generation.contracts))
    .project_runtimes(project.runtimes.clone())
    .binary_probe(Arc::clone(&parts.probe))
    .workflow_sources(generation.reader.sources().clone());
    let secret = parts.surface.jwt_secret.clone();
    let mut builder = parts.finish(builder);
    if let Some(connections) = &generation.connections {
        if let (Some(git), Some(_)) = (&project.studio.git, &parts.surface.alone) {
            let (secrets, kept) = (&connections.store, &parts.stores.metadata);
            let git = crate::studio_git::Git::open(git, Arc::clone(secrets), Arc::clone(kept))?;
            let git = Arc::new(git);
            let files = Arc::new(crate::studio_git::GitFiles::new(Arc::clone(&git)));
            let secret = parts.surface.jwt_secret.as_deref();
            let model =
                super::studio_serve::assistant(&parts.project_dir, secret, Arc::clone(&files))?;
            builder = builder.files(files).publisher(git);
            builder = builder.assistant(Arc::new(model));
        }
        builder = builder.connections(Arc::clone(connections) as _);
    }
    if let Some(auth) = &parts.surface.authenticator
        && revokes_tokens(&generation.workflows)
    {
        let kv = Arc::clone(&parts.kv) as Arc<dyn blok_engine::KvStore>;
        let check = blok_http::RevocationCheck::new(Arc::clone(auth), kv);
        builder = builder.authenticator(Arc::new(check));
    }
    let builder = with_inertia(builder, &parts.project_dir, &generation.workflows, secret)?;
    let builder = with_limits(builder, project)?;
    let server = match parts.alone() {
        Some(apart) => builder.build_studio(apart)?,
        None => builder.build()?,
    };
    Ok(BuiltServerBundle {
        server,
        generation,
        dispatch: Arc::clone(&parts.stores.dispatch),
        leases: Arc::clone(&parts.stores.leases),
        marks: Arc::clone(&parts.stores.metadata),
        streams: Arc::clone(&parts.stores.sql) as Arc<dyn SqlGateway>,
        polyglot,
    })
}

/// The limits of blok.json `rateLimits` and, for a path no route has, the shape of errors.
pub(crate) fn with_limits(
    builder: BlokServerBuilder,
    project: &BlokProjectConfig,
) -> Result<BlokServerBuilder, BlokError> {
    if project.rate_limits.is_empty() && project.defaults.error_body.is_empty() {
        return Ok(builder);
    }
    let shapes = project.defaults.error_body.clone();
    blok_http::NamedLimits::new(project.rate_limits.clone(), shapes)
        .map(|limits| builder.limits(limits))
        .map_err(|why| {
            BlokError::new(
                "invalid_rate_limits",
                why,
                "blok.json",
                ErrorCategory::Configuration,
            )
        })
}

fn server_config(project: &BlokProjectConfig, surface: &Surface) -> ServerConfig {
    let realtime_auth = realtime_requires_auth(
        surface.studio_require_auth,
        std::env::var("BLOK_REALTIME_REQUIRE_AUTH").ok().as_deref(),
    );
    ServerConfig {
        title: project.name.clone(),
        version: project.version.clone(),
        enable_studio: surface.enable_studio,
        studio_require_auth: surface.studio_require_auth,
        enable_mcp: true,
        mcp: project
            .mcp
            .clone()
            .with_env(&project.workflow_env(super::local_env::vars())),
        // Production without a JWT secret has no way to check a token: realtime stays off
        // rather than open to everyone (or failing the whole server).
        enable_realtime: !realtime_auth || surface.authenticator.is_some(),
        realtime_require_auth: realtime_auth,
        realtime_authorize: project.realtime.authorize.clone(),
        realtime_socketio: project.realtime.socketio.clone(),
        enforce_runtime_readiness: false,
        // Production (`serve`): the operator endpoints and security headers follow Studio's auth.
        operator_endpoints_require_auth: surface.studio_require_auth,
        public_openapi: env_flag("BLOK_PUBLIC_OPENAPI"),
        metrics_token: env_secret("BLOK_METRICS_TOKEN"),
        otlp_ingest_token: env_secret("BLOK_OTLP_INGEST_TOKEN"),
        security_headers: surface.studio_require_auth,
        origin_secret: env_secret("BLOK_ORIGIN_SECRET"),
        origin_secret_next: env_secret("BLOK_ORIGIN_SECRET_NEXT"),
        deploy_id: std::env::var("BLOK_DEPLOY_ID").ok(),
        // `blokctl dev` (no production Studio auth) runs on plain http.
        plain_http_cookies: !surface.studio_require_auth,
        protection: blok_server::protection::Protection::from_values(
            std::env::var("BLOK_PROTECTED_HOSTS").ok(),
            std::env::var("BLOK_PROTECTION_SECRET").ok(),
        ),
        dev_allowed_hosts: blok_server::local_only::AllowedHosts::parse(
            &std::env::var("BLOK_DEV_ALLOWED_HOSTS").unwrap_or_default(),
        ),
    }
}

/// Whether `/__blok/realtime/*` needs a token: in production (`serve`) by default, since
/// anyone could otherwise read and write every channel; `BLOK_REALTIME_REQUIRE_AUTH` decides
/// either way (`1`/`true` or `0`/`false`).
fn realtime_requires_auth(production: bool, flag: Option<&str>) -> bool {
    match flag.map(str::trim) {
        Some(v) if v == "1" || v.eq_ignore_ascii_case("true") => true,
        Some(v) if v == "0" || v.eq_ignore_ascii_case("false") => false,
        _ => production,
    }
}

fn env_secret(name: &str) -> Option<blok_server::operator::Secret> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .map(blok_server::operator::Secret)
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// A project whose routes render Inertia pages gets its shell (`templates/app.html`, else the
/// default) and serves its client build from `public/`, where the BLOK Vite plugin writes it.
/// Its flash cookie is signed with the JWT secret, so every replica reads it (none: a key of
/// this process's own); blok.json `inertia.errorPage` renders its failed pages.
pub(crate) fn with_inertia(
    builder: BlokServerBuilder,
    project_dir: &Path,
    workflows: &[(String, Workflow)],
    secret: Option<String>,
) -> Result<BlokServerBuilder, BlokError> {
    let pages = workflows
        .iter()
        .any(|(_, wf)| wf.response.as_ref().is_some_and(|r| r.page.is_some()));
    if !pages {
        return Ok(builder);
    }
    let shell = std::fs::read_to_string(project_dir.join("templates/app.html")).ok();
    let public = project_dir.join("public");
    let project = BlokProjectConfig::load(project_dir).ok();
    let env: serde_json::Map<String, serde_json::Value> = project
        .as_ref()
        .map(|p| p.workflow_env(super::local_env::vars()))
        .unwrap_or_default()
        .into_iter()
        .map(|(k, v)| (k, serde_json::Value::String(v)))
        .collect();
    let config = project.map(|p| p.inertia).unwrap_or_default();
    let mut setup = blok_http::Inertia::new(shell, Some(public.clone()))
        .and_then(|s| s.with_error_page(config.error_page))
        .and_then(|s| s.with_login(config.login))
        .map_err(|msg| BlokError::invalid_input(msg, "cli.inertia"))?
        .with_share(config.share, env)
        .with_encrypt_history(config.encrypt_history);
    if let Some(secret) = secret {
        setup = setup.with_secret(secret.as_bytes());
    }
    let setup = setup.with_ssr(Arc::new(super::client::SsrServer::new(&public)));
    Ok(builder.inertia(setup).public_dir(public))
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

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{
        BlokError, QueueJobOutcome, Workflow, crons_on, idle_workers_line, job_failure,
        parse_db_wait, realtime_requires_auth, sqlite_creating, worker_slots,
    };

    #[test]
    fn the_database_wait_is_whole_seconds_and_off_at_zero() {
        let wait = |raw| parse_db_wait(raw).map(|w| w.map(|d| d.as_secs()));
        assert_eq!(wait("180").ok(), Some(Some(180)));
        assert_eq!(wait("0").ok(), Some(None));
        assert!(wait("3m").is_err());
    }

    #[test]
    fn crons_run_unless_turned_off() {
        assert!(crons_on(None) && crons_on(Some("")) && crons_on(Some("on")));
        assert!(!crons_on(Some("off")) && !crons_on(Some(" 0 ")));
    }

    #[test]
    fn a_job_that_ends_in_failure_is_logged() {
        let (job_id, error) = (
            "j1".to_owned(),
            BlokError::business("sku_gone", "Gone.", "n"),
        );
        let failed = QueueJobOutcome::FailedPermanent { job_id, error };
        let line = "[blok-worker] queue sync: job j1 failed with \"sku_gone\": Gone.";
        assert_eq!(job_failure("sync", &failed).as_deref(), Some(line));
        let (job_id, output) = ("j2".to_owned(), json!({}));
        let done = QueueJobOutcome::Completed { job_id, output };
        assert_eq!(job_failure("sync", &done), None);
    }

    #[test]
    fn every_queue_slot_and_stream_partition_is_a_worker_slot() {
        let wf = |trigger: Value| -> (String, Workflow) {
            let raw = json!({ "name": "w", "version": "1.0.0", "trigger": trigger, "steps": [] });
            ("w@1".to_owned(), serde_json::from_value(raw).unwrap())
        };
        assert_eq!(worker_slots(&[]), 1, "the run claimer");
        let workflows = [
            wf(json!({ "queue": { "name": "a", "concurrency": 8 } })),
            wf(json!({ "queue": { "name": "b" } })),
            wf(json!({ "stream": { "name": "s", "group": "g", "partitions": 3 } })),
            wf(json!({ "http": { "method": "GET", "path": "/" } })),
        ];
        assert_eq!(worker_slots(&workflows), 1 + 8 + 1 + 3);
    }

    #[test]
    fn a_sqlite_url_creates_its_file_and_folder() {
        let dir = std::env::temp_dir().join(format!("blok-202-{}", std::process::id()));
        let file = dir.join("deep/prod.sqlite");
        let url = sqlite_creating(&format!("sqlite://{}", file.display())).unwrap();
        assert_eq!(url, format!("sqlite://{}?mode=rwc", file.display()));
        assert!(dir.join("deep").is_dir());
        let url = sqlite_creating(&format!("sqlite:{}?cache=shared", file.display())).unwrap();
        assert_eq!(
            url,
            format!("sqlite://{}?cache=shared&mode=rwc", file.display())
        );
        assert_eq!(
            sqlite_creating("sqlite::memory:").unwrap(),
            "sqlite::memory:"
        );
        assert_eq!(
            sqlite_creating("sqlite://x.db?mode=ro").unwrap(),
            "sqlite://x.db?mode=ro"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn production_realtime_needs_a_token_unless_turned_off() {
        assert!(realtime_requires_auth(true, None));
        assert!(!realtime_requires_auth(true, Some("false")));
        assert!(!realtime_requires_auth(true, Some("0")));
        assert!(!realtime_requires_auth(false, None));
        assert!(realtime_requires_auth(false, Some("TRUE")));
        assert!(realtime_requires_auth(true, Some("maybe")));
    }

    fn workflow(trigger: &Value) -> Workflow {
        serde_json::from_value(json!({ "name": "w", "trigger": trigger, "steps": [] })).unwrap()
    }

    #[test]
    fn the_banner_names_the_crons_and_queues_that_wait_for_workers() {
        let line = idle_workers_line(&[
            (
                "workflows/nightly@1".to_owned(),
                workflow(&json!({ "cron": { "schedule": "0 2 * * *" } })),
            ),
            (
                "workflows/api@1".to_owned(),
                workflow(&json!({ "http": { "method": "GET", "path": "/x" } })),
            ),
        ]);
        assert!(
            line.contains("workflows/nightly@1") && !line.contains("api@1"),
            "{line}"
        );
        assert_eq!(idle_workers_line(&[]), "");
    }
}
