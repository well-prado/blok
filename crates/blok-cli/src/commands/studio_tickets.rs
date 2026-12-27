//! `blokctl studio serve --tickets <panel>` (BLOK-547): one Studio for every project of a panel. It
//! has no project's folder. What a project is, it reads from the project's own database, where the
//! app wrote its last release (BLOK-449), and it changes nothing there but what a person does.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use blok_domain::{BlokError, ErrorCategory, NodeContract, Workflow};
use blok_engine::releases::{Kept, PartKind, Releases};
use blok_engine::{Clock, EngineBuilder, SqlGateway, StudioMetadataStore, SystemClock};
use blok_server::BlokServerBuilder;
use blok_server::studio_api::apart::Apart;
use blok_server::studio_api::gate::{
    Gate, GitToken, Grant, GrantedGit, OpensProjects, Panel, ProjectStudio,
};
use blok_server::studio_api::v1::streams::Streams;
use blok_server::studio_api::{WorkflowSource, WorkflowSources};
use blok_store_sql::{JournalSeal, SqlStore};
use serde_json::Value;

use super::dev::shutdown_signal;
use crate::studio_git::{Git, GitFiles, GitShelf};

/// What this service and the panel both know.
const SECRET: &str = "BLOK_STUDIO_TICKETS_SECRET";
/// Connections to one project's database for BLOK's tables, and as many for the rest.
const CONNECTIONS: u32 = 2;

/// Opens each project with what its ticket gave.
struct Projects {
    panel: String,
    /// The panel is on this machine: a SQLite file is then a database too.
    trying: bool,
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
    let panel = Panel::new(panel, secret.trim())?;
    let from = panel.origin().to_owned();
    let opener = Arc::new(Projects {
        trying: panel.is_here(),
        panel: from.clone(),
    });
    let screens = super::studio::screens(studio_dir);
    let gate = Gate::new(panel, screens, opener, Arc::new(SystemClock))?;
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

/// What the last release of a project had.
#[derive(Default)]
struct Published {
    release: Option<i64>,
    workflows: Vec<(String, Workflow)>,
    sources: WorkflowSources,
    contracts: Vec<NodeContract>,
}

impl Published {
    async fn read(releases: &Releases) -> Result<Self, BlokError> {
        let mut read = Self::default();
        let Some((number, parts)) = releases.last().await? else {
            return Ok(read);
        };
        read.release = Some(number);
        for (kept, mut body) in parts {
            match kept.kind {
                PartKind::Workflow => read.workflow(kept, &mut body),
                PartKind::Node => {
                    let contract = serde_json::from_value(body["contract"].take());
                    read.contracts.extend(contract.ok());
                }
                PartKind::File => {}
            }
        }
        Ok(read)
    }

    /// One a newer BLOK wrote, with something this one does not know, is left out.
    fn workflow(&mut self, kept: Kept, body: &mut Value) {
        let Ok(workflow) = serde_json::from_value(body["definition"].take()) else {
            eprintln!("[blok-studio] a workflow was left out: this BLOK does not read it");
            return;
        };
        if let Some(source) = source_of(&kept.about, body) {
            self.sources.insert(kept.id.clone(), source);
        }
        self.workflows.push((kept.id, workflow));
    }
}

/// The file a workflow was read from, when the release says it.
fn source_of(about: &Value, body: &mut Value) -> Option<WorkflowSource> {
    let text = body["text"].as_str().unwrap_or_default();
    Some(WorkflowSource {
        file: about["file"].as_str()?.to_owned(),
        language: match about["language"].as_str()? {
            "rust" => "rust",
            "typescript" => "typescript",
            _ => "json",
        },
        hash: super::migrate::checksum(text),
        lines: serde_json::from_value(body["lines"].take()).unwrap_or_default(),
        added: serde_json::from_value(body["added"].take()).unwrap_or_default(),
    })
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

fn first(git: &GrantedGit) -> Arc<GitToken> {
    let token = GitToken::default();
    token.set(&git.token);
    Arc::new(token)
}

/// Lets who may edit write the project's repository.
fn edits(
    server: BlokServerBuilder,
    git: &GrantedGit,
    token: &Arc<GitToken>,
    kept: Arc<dyn StudioMetadataStore>,
) -> Result<BlokServerBuilder, BlokError> {
    let git = Arc::new(Git::granted(git, Arc::clone(token), kept)?);
    Ok(server
        .files(Arc::new(GitFiles::new(Arc::clone(&git))))
        .shelf(Arc::new(GitShelf(Arc::clone(&git))))
        .publisher(git))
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
        let published = Published::read(&releases).await?;
        let mut engine = EngineBuilder::new()
            .only_to_show(published.contracts.clone())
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
        let apart = Apart::new(Arc::clone(&store) as _, clock, grant.url.clone(), false);
        let server = BlokServerBuilder::new(Arc::new(engine), published.workflows, shapes)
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
            .releases(Arc::clone(&releases));
        let mut token = None;
        let server = match &grant.git {
            Some(git) => {
                let kept = Arc::clone(&store) as Arc<dyn StudioMetadataStore>;
                edits(server, git, token.insert(first(git)), kept)?
            }
            None => server,
        };
        let server = server.build_studio_behind(&self.panel, apart)?;
        Ok(ProjectStudio {
            server,
            record: store,
            releases,
            release: published.release,
            token,
        })
    }
}
