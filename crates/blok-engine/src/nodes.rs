//! The system nodes an engine registers by itself, one file each in `src/nodes/`. `build.rs`
//! declares every file it finds there, so a new node only adds its file, which defines `ID`,
//! `contract()` and `handler(deps)` (`None` when the engine lacks what it needs).
//!
//! `cargo fmt` does not reach these files (they are declared in generated code), so the local CI
//! checks them with `rustfmt --edition 2024 --check crates/blok-engine/src/nodes/*.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Problem, Workflow};
use serde_json::Value;

use crate::context::NodeContext;
use crate::ports::{Clock, ExternalSql, HttpClient, NodeHandler, RunJournal, SqlGateway};

use crate::queries::{NamedQuery, check_queries, named_queries};
use crate::templates::{Template, check_templates, named_templates};

/// What a system node may need from its engine.
pub(crate) struct SystemDeps {
    pub(crate) journal: Option<Arc<dyn RunJournal>>,
    pub(crate) sql: Option<Arc<dyn SqlGateway>>,
    pub(crate) clock: Arc<dyn Clock>,
    /// The project's `queries/*.sql`, for `db/query@1` and `db/write@1`.
    pub(crate) queries: Arc<BTreeMap<String, NamedQuery>>,
    /// The project's `templates/*`, for `render/template@1`.
    pub(crate) templates: Arc<BTreeMap<String, Template>>,
    /// Outbound HTTP, for `http/request@1`.
    pub(crate) http: Option<Arc<dyn HttpClient>>,
    /// Other databases, for `db/query@1` and `db/write@1` steps with a `db` connection.
    pub(crate) external_sql: Option<Arc<dyn ExternalSql>>,
    /// Base URL of each other service of the project by `request::service_key`, for
    /// `http/request@1` steps that name a `service`.
    pub(crate) services: Arc<BTreeMap<String, String>>,
    /// The project's AI prices, for `ai/cost@1`.
    pub(crate) ai: Arc<blok_domain::AiConfig>,
    /// What each workflow of the project says of itself, for `workflow/describe@1`.
    pub(crate) cards: Arc<workflow_describe::Cards>,
}

/// Every problem in the project's `queries/` and `templates/` (by name) or in a step that names
/// one: what `blokctl check` reports and what stops an engine's build.
pub fn check_named_files(
    workflows: &[(String, Workflow)],
    queries: &BTreeMap<String, String>,
    templates: &BTreeMap<String, String>,
) -> Vec<Problem> {
    parse_named_files(workflows, queries, templates).2
}

pub(crate) fn parse_named_files(
    workflows: &[(String, Workflow)],
    queries: &BTreeMap<String, String>,
    templates: &BTreeMap<String, String>,
) -> (
    BTreeMap<String, NamedQuery>,
    BTreeMap<String, Template>,
    Vec<Problem>,
) {
    let (queries, mut problems) = named_queries(queries);
    problems.extend(check_queries(workflows, &queries));
    let (templates, unparsed) = named_templates(templates);
    problems.extend(unparsed);
    problems.extend(check_templates(workflows, &templates));
    (queries, templates, problems)
}

include!(concat!(env!("OUT_DIR"), "/system_nodes.rs"));

/// A system node this engine lacks what it needs for (`run/signal@1` with no run journal, as in
/// `blokctl run` without a database): a workflow that names it loads, and the step fails if it is
/// reached.
struct NeedsJournal(NodeContract);

#[async_trait]
impl NodeHandler for NeedsJournal {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let id = &self.0.id;
        let msg = format!(
            "{id} acts on runs kept in a database, and this one is not: run it with `blokctl run \
             --db <url>`, `dev` or `serve`."
        );
        Err(BlokError::invalid_input(msg, id))
    }
}

/// Every system node: the ones this engine can run, then the others as steps that say why not.
pub(crate) fn all_handlers(deps: &SystemDeps) -> Vec<Arc<dyn NodeHandler>> {
    let mut all = handlers(deps);
    let known: BTreeSet<String> = all.iter().map(|n| n.contract().id.clone()).collect();
    let others = contracts().into_iter().filter(|c| !known.contains(&c.id));
    all.extend(others.map(|c| Arc::new(NeedsJournal(c)) as Arc<dyn NodeHandler>));
    all
}
