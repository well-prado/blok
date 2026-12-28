//! `blokctl studio serve --tickets <panel>` (BLOK-547): one Studio for every project of a panel. It
//! has no project's folder. What a project is, it reads from the project's own database, where the
//! app wrote its last release (BLOK-449), and it changes nothing there but what a person does.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use blok_domain::{BlokError, ErrorCategory, parse_rfc3339_ms};
use blok_engine::releases::{Releases, TOO_LARGE};
use blok_engine::{Clock, EngineBuilder, SqlGateway, StudioMetadataStore, SystemClock};
use blok_logs::parse_ndjson_line;
use blok_server::BlokServerBuilder;
use blok_server::studio_api::apart::Apart;
use blok_server::studio_api::fleet::Fleet;
use blok_server::studio_api::gate::{
    Gate, GitToken, Grant, Held, NOT_PUBLISHED, OpensProjects, Panel, PanelLine, ProjectStudio,
    Room,
};
use blok_server::studio_api::observability::Backends;
use blok_server::studio_api::run_numbers::RunNumbers;
use blok_server::studio_api::v1::streams::Streams;
use blok_store_sql::{JournalSeal, SqlStore};
use serde_json::Value;

use super::dev::shutdown_signal;
use super::obs::backend::line_row;
use super::studio_published::Published;
use super::studio_serve::reaches_private;
use crate::assistant::{OwnModel, Served};
use crate::connection_store::looked::LookedAt;
use crate::project::ConnectionStoreKind;
use crate::studio_git::{self, Disk, Git, GitFiles, GitShelf};

/// What this service and the panel both know.
const SECRET: &str = "BLOK_STUDIO_TICKETS_SECRET";
/// Connections to one project's database for BLOK's tables, and as many for the rest.
const CONNECTIONS: u32 = 2;

/// What an open project takes besides its release, and for each byte of the release's text: 400
/// workflows in 1.6 MB of text took 75 MB (CLOUD-580).
const EMPTY: u64 = 5 * 1024 * 1024;
const EACH_BYTE: u64 = 45;
/// What each workflow, node and file adds to its text.
const EACH_THING: u64 = 1024;
/// The memory this process has, in MB, where its container does not say.
const MEMORY: &str = "BLOK_STUDIO_MEMORY_MB";

/// The memory this process has, in bytes.
fn memory() -> Option<u64> {
    let told = std::env::var(MEMORY).ok();
    let told = told.and_then(|mb| mb.trim().parse::<u64>().ok());
    let told = told.map(|mb| mb.saturating_mul(1024 * 1024));
    let files = [
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
    ];
    let mut kept = files.iter().filter_map(|file| {
        let text = std::fs::read_to_string(file).ok()?;
        text.trim().parse::<u64>().ok()
    });
    told.or_else(|| kept.next())
}

/// The disk this process has, in MB, where it is not what BLOK Cloud gives it.
const DISK: &str = "BLOK_STUDIO_DISK_MB";
const DISK_MB: u64 = 2048;

/// The disk this process has, in bytes. No container says how much that is.
fn disk() -> u64 {
    let told = std::env::var(DISK).ok();
    let told = told.and_then(|mb| mb.trim().parse::<u64>().ok());
    told.unwrap_or(DISK_MB).saturating_mul(1024 * 1024)
}

/// Opens each project with what its ticket gave.
struct Projects {
    panel: String,
    /// The panel is on this machine: a SQLite file is then a database too.
    trying: bool,
    room: Arc<Room>,
    /// For the copies of the repositories.
    disk: Arc<Disk>,
    /// Asking in words, each person with their own AI account.
    served: Arc<Served>,
}

impl Projects {
    /// The last release of the project of `grant`, and about what it takes while it is open; an error
    /// where there is none. What it gives last is the memory its opening works in.
    async fn published(
        &self,
        releases: &Releases,
        grant: &Grant,
    ) -> Result<(Published, u64, Held), BlokError> {
        // Nobody closes the room.
        let busy = || BlokError::unexpected("The Studio is closing.", "studio");
        let opening = self.room.opening(&grant.person).await.ok_or_else(busy)?;
        let asks = opening.to_ask().await.ok_or_else(busy)?;
        let Some(number) = releases.newest().await? else {
            return Err(not_published());
        };
        let size = releases.size(number).await?;
        let texts = size.text.saturating_mul(EACH_BYTE);
        let things = size.things.saturating_mul(EACH_THING);
        let takes = EMPTY.saturating_add(texts).saturating_add(things);
        let repository = grant.git.as_ref().map_or(0, |_| studio_git::TAKES);
        let weight = takes.saturating_add(repository);
        if self.room.projects().is_some_and(|all| weight > all) {
            let message = "The last release is more than this Studio has memory for.".to_owned();
            return Err(refused(TOO_LARGE, message));
        }
        let most = usize::try_from(takes).unwrap_or(usize::MAX);
        let whole = releases.whole(number, size, most).await?;
        // The database told how much this is: it is not waited for from here on.
        drop(asks);
        let work = opening.to_work(weight).await.ok_or_else(busy)?;
        Ok((Published::read(number, whole), weight, work))
    }
}

/// `blokctl studio serve --tickets <panel>`, listening at `address`.
pub(super) async fn serve(
    address: &str,
    panel: &str,
    studio_dir: Option<&Path>,
) -> Result<String, BlokError> {
    let secret = std::env::var(SECRET).unwrap_or_default();
    if secret.trim().is_empty() {
        let message = format!("Set {SECRET} to the secret the panel knows this Studio by.");
        return Err(refused("missing_secret", message));
    }
    let served = Served::new(Some(secret.trim().as_bytes()), reaches_private())?;
    let panel = Panel::new(panel, secret.trim())?;
    let from = panel.origin().to_owned();
    let room = Arc::new(Room::new(memory()));
    let opener = Arc::new(Projects {
        room: Arc::clone(&room),
        disk: Arc::new(Disk::new(Some(disk()))),
        served: Arc::new(served),
        trying: panel.is_here(),
        panel: from.clone(),
    });
    let screens = super::studio::screens(studio_dir);
    let gate = Gate::new(panel, screens, opener, Arc::new(SystemClock), room)?;
    let listener = tokio::net::TcpListener::bind(address).await;
    let listener = listener.map_err(|e| {
        let message = format!("Failed to bind {address}: {e}");
        refused("server_bind_failed", message)
    })?;
    let at = listener
        .local_addr()
        .map_or_else(|_| address.to_owned(), |at| at.to_string());
    eprintln!("Studio of the projects of {from}, on http://{at}/<project id>/");
    let service = gate
        .router()
        .into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, service)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            gate.close();
        })
        .await
        .map_err(|e| BlokError::unexpected(format!("Studio exited: {e}"), "studio.serve"))?;
    Ok("Studio stopped.\n".to_owned())
}

fn refused(code: &str, message: String) -> BlokError {
    BlokError::new(code, message, "studio.serve", ErrorCategory::Configuration)
}

/// The database is new enough and yet no `serve` wrote in it what the app is: an older BLOK runs the
/// app on a database a newer one prepared, or the app is starting for the first time (BLOK-637).
fn not_published() -> BlokError {
    let message = "The app did not write its workflows for Studio yet. Publish it again.";
    BlokError::new(NOT_PUBLISHED, message, "studio", ErrorCategory::Conflict)
}

/// The app's key and its older ones. A key that is none leaves the values of the runs closed, and
/// the rest of the Studio open.
fn seal_of(keys: &[String]) -> Option<JournalSeal> {
    let (current, older) = keys.split_first()?;
    let seal = JournalSeal::new(current, older.iter().map(String::as_str));
    if seal.is_err() {
        eprintln!("[blok-studio] the panel gave a journal key that is not one");
    }
    seal.ok()
}

/// The app's numbers, counted from the runs in its database.
fn numbers(published: &Published, grant: &Grant, sql: &Arc<dyn SqlGateway>) -> RunNumbers {
    let name = published.name().unwrap_or(&grant.name);
    RunNumbers::new(Arc::clone(sql), name, published.every_run_for_ms())
}

fn backends(published: &Published, grant: &Grant, store: &Arc<SqlStore>) -> Backends {
    let sql = Arc::clone(store) as Arc<dyn SqlGateway>;
    Backends {
        runs: Some(Arc::new(numbers(published, grant, &sql))),
        alerts: published.alerts().then(|| Arc::clone(store) as _),
        ..Backends::default()
    }
}

/// Its connections, when both the panel and the release say theirs: with one alone, some that are
/// there would look missing.
fn connections(
    published: &Published,
    grant: &Grant,
    sql: &Arc<dyn SqlGateway>,
) -> Option<LookedAt> {
    let config = published.connections()?;
    // Those of another server are neither in the environment nor in the database.
    if config.store == Some(ConnectionStoreKind::Cloud) {
        return None;
    }
    let given = grant.connections.clone()?;
    let sql = Arc::clone(sql);
    Some(LookedAt::new(config, given, &published.lock, sql))
}

impl Projects {
    /// Lets who may edit write the project's repository, when it has one, with the newest token in what
    /// comes back.
    fn edits(
        &self,
        server: BlokServerBuilder,
        grant: &Grant,
        kept: Arc<dyn StudioMetadataStore>,
    ) -> Result<(BlokServerBuilder, Option<Arc<GitToken>>), BlokError> {
        let Some(git) = &grant.git else {
            return Ok((server, None));
        };
        let token = Arc::new(GitToken::default());
        token.set(&git.token);
        let git = Arc::new(Git::granted(
            git,
            Arc::clone(&token),
            kept,
            Arc::clone(&self.disk),
            self.trying,
        )?);
        let files = Arc::new(GitFiles::new(Arc::clone(&git)));
        let model = OwnModel::published(
            Arc::clone(&self.served),
            &grant.project,
            Arc::clone(&files) as _,
        );
        let server = server
            .files(files)
            .assistant(Arc::new(model))
            .shelf(Arc::new(GitShelf(Arc::clone(&git))))
            .publisher(git);
        Ok((server, Some(token)))
    }
}

#[async_trait::async_trait]
impl OpensProjects for Projects {
    async fn open(&self, grant: &Grant) -> Result<ProjectStudio, BlokError> {
        let url = grant.database_url.as_str();
        let postgres = ["postgres://", "postgresql://"];
        // A file of this machine is nobody's project.
        if !postgres.iter().any(|scheme| url.starts_with(scheme)) && !self.trying {
            let message = "The panel gave a database that is not Postgres.";
            return Err(refused("database_unsupported", message.to_owned()));
        }
        let store = SqlStore::connect_to_look(url, CONNECTIONS).await?;
        let store = Arc::new(store.with_seal_to_look(seal_of(&grant.journal_keys)));
        let sql = Arc::clone(&store) as Arc<dyn SqlGateway>;
        let releases = Arc::new(Releases::new(Arc::clone(&sql)));
        let (published, weight, _work) = self.published(&releases, grant).await?;
        let mut engine = EngineBuilder::new()
            .only_to_show(published.contracts.clone())
            .redact_keys(published.hidden())
            .budgets(published.budgets())
            .ai(published.ai())
            .sql(Arc::clone(&sql))
            .journal(Arc::clone(&store) as _)
            .trace_store(Arc::clone(&store) as _)
            .pauses(Arc::clone(&store) as _);
        for (id, workflow) in &published.workflows {
            engine = engine.workflow(id, workflow.clone());
        }
        let (engine, shapes) = engine.build().map_err(|problems| {
            let count = problems.len();
            BlokError::unexpected(format!("{count} problems in the last release"), "studio")
        })?;
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let asks = Arc::clone(&store) as _;
        let fleet = Fleet::new(asks, Arc::clone(&clock), None, published.keeps());
        let apart = Apart::new(Arc::clone(&store) as _, clock, grant.url.clone(), false);
        let own = backends(&published, grant, &store);
        let connections = connections(&published, grant, &sql);
        let mut server = BlokServerBuilder::new(Arc::new(engine), published.workflows, shapes)
            .app_name(&grant.name)
            .contracts(published.contracts)
            .workflow_sources(published.sources)
            .journal(Arc::clone(&store) as _)
            .trace_store(Arc::clone(&store) as _)
            .metadata_store(Arc::clone(&store) as _)
            .dispatch_store(Arc::clone(&store) as _)
            .streams(Streams {
                db: sql,
                tier: Arc::new(|| None),
            })
            .studio_access(Arc::clone(&store) as _)
            .releases(Arc::clone(&releases))
            .dashboards(published.dashboards)
            .observability(own)
            .fleet(fleet);
        if let Some(connections) = connections {
            server = server.connections(Arc::new(connections));
        }
        let (server, token) = self.edits(server, grant, Arc::clone(&store) as _)?;
        let server = server.build_studio_behind(&self.panel, apart)?;
        Ok(ProjectStudio {
            server,
            record: store,
            releases,
            release: published.release,
            weight,
            token,
        })
    }

    fn line(&self, line: &PanelLine) -> Value {
        let at = parse_rfc3339_ms(&line.at).ok();
        let at = at.and_then(|at| i64::try_from(at).ok()).unwrap_or_default();
        let mut read = parse_ndjson_line(&line.text, at.saturating_mul(1_000_000));
        if read.replica.is_empty() {
            read.replica.clone_from(&line.replica);
        }
        if read.level.is_empty() {
            "info".clone_into(&mut read.level);
        }
        line_row(read)
    }
}
