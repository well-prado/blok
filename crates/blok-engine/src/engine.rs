//! Workflow execution engine composing `NodeHandler`s, `Workflow` IR, and `StepLayer` middleware.

mod cancel;
mod decisions;
mod failed;
mod failures;
mod pause;
mod releases;
mod rerun;
mod timeout;
mod trial;

use std::collections::{BTreeMap, BTreeSet};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use blok_domain::error::{CODE_TRY_STOPPED, RETRY_AFTER_MS};
use blok_domain::never_store::{
    caught_again, first_gone, is_never_stored, never_stored, read_no_more,
};
use blok_domain::{
    BlokError, Branch, CODE_LEASE_LOST, CODE_RUN_CANCELLED, CODE_WORKFLOW_SUSPENDED,
    ConnectionBudget, Entry, ErrorCategory, Finding, JsonSchema, Lookup, NodeContract, NodeShape,
    OnTimeout, Principal, Problem, Recheck, Scope, Span, Step, UnitKind, WaitEntry, Workflow,
    WorkflowShape, access_step, coerce_request, dig_json, eval_condition, find_problems,
    normalize_json_in_place, parse_duration_ms, parse_rfc3339_ms, recheck_workflows, render_json,
    render_string, render_with_nulls, required_paths, validate_and_apply_defaults, verify_workflow,
};
use futures::future::join_all;
use serde_json::{Map, Value, json};
use tokio::sync::{OnceCell, Semaphore};

pub use failures::{FAILURE_GAP_MS, FailedStep};
pub use pause::{CODE_WORKFLOW_PAUSED, CRON_MARKS, PAUSED_QUEUES, PAUSES, Pause};
pub use releases::RELEASES;
pub use rerun::{CODE_INPUT_NOT_KEPT, Rerun, RerunAsk, RerunPlan, placeholders};

use crate::ai_usage::{AiUsage, AiUsageLayer};
use crate::budget::BudgetLayer;
use crate::connection_health::ConnectionHealth;
use crate::context::CallOptions;
use crate::deferred::{DeferredJournal, Tracked};
use crate::forget::{Gone, Replay};
use crate::kept_values::{KeepValues, Keeping};
use crate::layers::{
    ConnectionInjectionLayer, ConnectionOutcomeLayer, IdempotencyLayer, JournalLayer, Next,
    RUN_IT_AGAIN, RetryTimeoutLayer, SpanLayer, SqlCapabilityLayer, StepCall, StepLayer,
    ValidationLayer, has_input, is_waiting,
};
use crate::live::{LiveState, Subject};
use crate::nodes::SystemDeps;
use crate::nodes::parse_named_files;
use crate::nodes::signal::fresh_dedupe_key;
use crate::pieces::StreamOut;
use crate::plan::{Does, LoadedWorkflow, RunPlan, continuous_problems, reached, seal_plans};
use crate::ports::StudioMetadataStore;
use crate::ports::{
    BlockJournal, CODE_RUN_NOT_FOUND, CODE_RUN_RETRYING, CODE_WAIT_TIMEOUT, Clock, Fence,
    HttpClient, IdempotencyStore, Logger, MemorySecretStore, NextAttempt, NodeHandler, NoopLogger,
    NoopSpanSink, RUN_LEASE_MS, RUN_MAX_ATTEMPTS, RunAbandon, RunEvent, RunEventKind, RunJournal,
    RunLease, RunRecord, RunStatus, SecretStore, Signal, SignalTarget, SpanSink, SqlGateway,
    SqlTransaction, SystemClock, TraceRun, TraceStore, next_attempt, run_backoff_ms,
    run_never_ended,
};
use crate::queries::{NamedQuery, check_queries, named_queries};
use crate::redact::{RedactingLogger, Redactor, blank_headers, input_lost_secrets, open_run_input};
use crate::run_search::{BATCH_TAG, LateTags, RunFacts, tags_of};
use crate::run_trace::{
    RunTraceSink, collect_spans, inside_traced_run, keep_ended, keep_input, keep_request,
    learn_secrets, next_run_id, next_worker_id, persist_run,
};
use crate::settle::SettleLayer;
use crate::templates::{Template, check_templates};
use crate::trace_context::{TraceContext, current_segment, in_segment, incoming_trace};
use crate::tx::{COMMITTED, OneCommit, TxBlock, TxSqlLayer, TxStepLayer};

pub(crate) use cancel::{first_run, stopped};
use timeout::in_time;
pub use timeout::{RunAge, RunEnds};
pub use trial::{
    CODE_NEEDS_CONFIRMATION, CODE_UNKNOWN_STEP, Given, Outside, Stop, StopWhy, Trial, Tried,
    TryAsk, is_try,
};

/// Builder enforcing explicit dependency injection (DIP — zero singletons, zero `std::env`).
pub struct EngineBuilder {
    nodes: BTreeMap<String, Arc<dyn NodeHandler>>,
    /// The ids of the engine's own nodes, which run in the host.
    native: BTreeSet<String>,
    workflows: Vec<(String, Workflow)>,
    built_requests: BTreeMap<String, blok_domain::JsonSchema>,
    env: BTreeMap<String, String>,
    secrets: Arc<dyn SecretStore>,
    spans: Arc<dyn SpanSink>,
    log: Arc<dyn Logger>,
    clock: Arc<dyn Clock>,
    journal: Option<Arc<dyn RunJournal>>,
    idempotency: Option<(Arc<dyn IdempotencyStore>, Option<u64>)>,
    trace_store: Option<Arc<dyn TraceStore>>,
    sql: Option<Arc<dyn SqlGateway>>,
    kv: Option<Arc<dyn crate::kv::KvStore>>,
    pauses: Option<Arc<dyn StudioMetadataStore>>,
    queries: BTreeMap<String, String>,
    templates: BTreeMap<String, String>,
    http: Option<Arc<dyn HttpClient>>,
    external_sql: Option<Arc<dyn crate::ports::ExternalSql>>,
    services: BTreeMap<String, String>,
    budgets: BTreeMap<String, ConnectionBudget>,
    /// The project's AI prices and limits (blok.json `ai`).
    ai: Arc<blok_domain::AiConfig>,
    cards: Arc<crate::nodes::workflow_describe::Cards>,
    extra_layers: Vec<Arc<dyn StepLayer>>,
    outer_layers: Vec<Arc<dyn StepLayer>>,
    run_lease_ms: u64,
    redactor: Arc<Redactor>,
    /// Request headers no run stores (`blok.json` `"neverStore"`).
    never_store: Arc<[String]>,
    keep_values: KeepValues,
    warn_unsealed: bool,
    digest_secret: String,
    only_shown: bool,
}

impl std::fmt::Debug for EngineBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EngineBuilder")
            .field("nodes", &self.nodes.len())
            .field("workflows", &self.workflows.len())
            .finish_non_exhaustive()
    }
}

impl Default for EngineBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl EngineBuilder {
    pub fn new() -> Self {
        Self {
            nodes: BTreeMap::new(),
            native: BTreeSet::new(),
            workflows: Vec::new(),
            built_requests: BTreeMap::new(),
            env: BTreeMap::new(),
            secrets: Arc::new(MemorySecretStore::new()),
            spans: Arc::new(NoopSpanSink),
            log: Arc::new(NoopLogger),
            clock: Arc::new(SystemClock),
            journal: None,
            idempotency: None,
            trace_store: None,
            sql: None,
            kv: None,
            pauses: None,
            queries: BTreeMap::new(),
            templates: BTreeMap::new(),
            http: None,
            external_sql: None,
            services: BTreeMap::new(),
            budgets: BTreeMap::new(),
            ai: Arc::default(),
            cards: Arc::default(),
            extra_layers: Vec::new(),
            outer_layers: Vec::new(),
            run_lease_ms: RUN_LEASE_MS,
            redactor: Arc::new(Redactor::default()),
            never_store: Arc::default(),
            keep_values: KeepValues::None,
            warn_unsealed: false,
            digest_secret: String::new(),
            only_shown: false,
        }
    }

    pub fn node(mut self, handler: Arc<dyn NodeHandler>) -> Self {
        let id = handler.contract().id.clone();
        self.nodes.insert(id, handler);
        self
    }

    /// For a process that shows a project and never runs it (`blokctl studio serve --tickets`): it
    /// has the project's contracts and neither its handlers nor its queries and templates. The app
    /// checked its workflows when it published them, so what is missing here is no problem.
    #[must_use]
    pub fn only_to_show(mut self, contracts: Vec<NodeContract>) -> Self {
        self.only_shown = true;
        for contract in contracts {
            self = self.node(Arc::new(Elsewhere(contract)));
        }
        self
    }

    pub fn workflow(mut self, id: impl Into<String>, workflow: Workflow) -> Self {
        self.workflows.push((id.into(), workflow));
        self
    }

    pub fn built_request(
        mut self,
        workflow_id: impl Into<String>,
        request: blok_domain::JsonSchema,
    ) -> Self {
        self.built_requests.insert(workflow_id.into(), request);
        self
    }

    pub fn env(mut self, env: BTreeMap<String, String>) -> Self {
        self.env = env;
        self
    }

    pub fn secrets(mut self, secrets: Arc<dyn SecretStore>) -> Self {
        self.secrets = secrets;
        self
    }

    pub fn span_sink(mut self, sink: Arc<dyn SpanSink>) -> Self {
        self.spans = sink;
        self
    }

    pub fn logger(mut self, logger: Arc<dyn Logger>) -> Self {
        self.log = logger;
        self
    }

    /// Key names hidden from the logs and the Studio run API besides `DEFAULT_REDACT_KEYS`
    /// (`blok.json` `"redact"`, ADR 0030). The journal keeps real values for replay.
    pub fn redact_keys<I, S>(mut self, keys: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.redactor = Arc::new(Redactor::new(keys));
        self
    }

    /// Request headers no run ever stores, not even while it is open (`blok.json` `"neverStore"`,
    /// ADR 0030 addendum): the first attempt reads them, a retry or a resume reads `"[REDACTED]"`.
    pub fn never_store<I, S>(mut self, headers: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.never_store = headers.into_iter().map(Into::into).collect();
        self
    }

    /// Which runs keep their steps' inputs and outputs beside their trace (`blok.json`
    /// `observability.keepValues`); none unless told.
    #[must_use]
    pub const fn keep_values(mut self, keep: KeepValues) -> Self {
        self.keep_values = keep;
        self
    }

    /// Logs once when a run stores values the redactor hides: the journal has no key to seal them.
    #[must_use]
    pub fn journal_unsealed(mut self, unsealed: bool) -> Self {
        self.warn_unsealed = unsealed;
        self
    }

    /// A secret of the installation, the same on every replica and never in the database: without
    /// it, whoever has the database can test a guess of what an open run read with `neverStore`.
    pub fn digest_secret(mut self, secret: impl Into<String>) -> Self {
        self.digest_secret = secret.into();
        self
    }

    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Length of the lease a run's holder keeps (default `RUN_LEASE_MS`), renewed every third.
    pub fn run_lease_ms(mut self, ms: u64) -> Self {
        self.run_lease_ms = ms;
        self
    }

    pub fn journal(mut self, journal: Arc<dyn RunJournal>) -> Self {
        self.journal = Some(journal);
        self
    }

    /// Persists every top-level run and its correlated spans (Studio / Blok Cloud observability).
    pub fn trace_store(mut self, store: Arc<dyn TraceStore>) -> Self {
        self.trace_store = Some(store);
        self
    }

    pub fn idempotency(
        mut self,
        store: Arc<dyn IdempotencyStore>,
        default_ttl_ms: Option<u64>,
    ) -> Self {
        self.idempotency = Some((store, default_ttl_ms));
        self
    }

    /// Lends the project database to nodes that declare `effects: ["db"]` (`ctx.sql`, ADR 0020).
    /// The project database (ADR 0020). When it is the same store as the journal, a
    /// `transaction` block's journal writes commit with its database writes (ADR 0027).
    pub fn sql(mut self, gateway: Arc<dyn SqlGateway>) -> Self {
        self.sql = Some(gateway);
        self
    }

    /// Lends the host's key-value store to nodes that declare `effects: ["kv"]` (`ctx.kv`;
    /// `["kv.read"]` for `get` only; ADR 0050).
    pub fn kv(mut self, store: Arc<dyn crate::kv::KvStore>) -> Self {
        self.kv = Some(store);
        self
    }

    /// Where the workflows people paused are kept (BLOK-448); without it none can be.
    pub fn pauses(mut self, store: Arc<dyn StudioMetadataStore>) -> Self {
        self.pauses = Some(store);
        self
    }

    /// The project's named queries (`queries/<name>.sql` by `<name>`), for `db/query@1` and
    /// `db/write@1`; `build` refuses one that does not parse, and a step that misuses one.
    pub fn queries(mut self, texts: BTreeMap<String, String>) -> Self {
        self.queries = texts;
        self
    }

    /// The project's templates (`templates/<name>` by `<name>`, `emails/welcome.html`), for
    /// `render/template@1`; `build` refuses one that does not parse, and a step naming none.
    pub fn templates(mut self, texts: BTreeMap<String, String>) -> Self {
        self.templates = texts;
        self
    }

    /// Outbound HTTP for `http/request@1`, which is registered only with it.
    pub fn http(mut self, client: Arc<dyn HttpClient>) -> Self {
        self.http = Some(client);
        self
    }

    /// Base URLs of the project's other services (`blok.json` `services`, `BLOK_SERVICE_*_URL`),
    /// by name, for `http/request@1` steps that name a `service`.
    pub fn services<I, K, V>(mut self, services: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: Into<String>,
    {
        self.services = services
            .into_iter()
            .map(|(name, url)| {
                (
                    crate::nodes::request::service_key(name.as_ref()),
                    url.into(),
                )
            })
            .collect();
        self
    }

    /// Other databases for `db/query@1` and `db/write@1` steps that bind a `db` connection.
    pub fn external_sql(mut self, databases: Arc<dyn crate::ports::ExternalSql>) -> Self {
        self.external_sql = Some(databases);
        self
    }

    /// How many calls all replicas together may make with each connection (blok.json `budgets`),
    /// counted in the project database; without one they are not counted.
    pub fn budgets(mut self, budgets: BTreeMap<String, ConnectionBudget>) -> Self {
        self.budgets = budgets;
        self
    }

    /// What AI models cost and may cost (blok.json `ai`). Their usage is counted in the project
    /// database either way; without one, it is not.
    pub fn ai(mut self, ai: blok_domain::AiConfig) -> Self {
        self.ai = Arc::new(ai);
        self
    }

    pub fn layer(mut self, layer: Arc<dyn StepLayer>) -> Self {
        self.extra_layers.push(layer);
        self
    }

    /// A layer around the whole step pipeline, the journal included: it sees cached steps too
    /// (the fault kit, `testkit`, injects crashes there).
    pub fn outer_layer(mut self, layer: Arc<dyn StepLayer>) -> Self {
        self.outer_layers.push(layer);
        self
    }

    /// Validates all workflows statically against node contracts before constructing `Engine`.
    /// An engine with a journal signals runs through `run/signal@1`, unless the project has one.
    fn register_system_nodes(
        &mut self,
        queries: Arc<BTreeMap<String, NamedQuery>>,
        templates: Arc<BTreeMap<String, Template>>,
    ) {
        let deps = SystemDeps {
            journal: self.journal.clone(),
            sql: self.sql.clone(),
            clock: Arc::clone(&self.clock),
            queries,
            templates,
            http: self.http.clone(),
            external_sql: self.external_sql.clone(),
            services: Arc::new(self.services.clone()),
            ai: Arc::clone(&self.ai),
            cards: Arc::clone(&self.cards),
        };
        for node in crate::nodes::all_handlers(&deps) {
            let id = node.contract().id.clone();
            if let std::collections::btree_map::Entry::Vacant(free) = self.nodes.entry(id) {
                self.native.insert(free.key().clone());
                free.insert(node);
            }
        }
    }

    /// The step pipeline, outermost first.
    fn step_layers(
        &mut self,
        spans: &Arc<dyn SpanSink>,
        journal: Option<&Arc<DeferredJournal>>,
        journal_in_tx: bool,
        (ai_usage, health): &(Option<Arc<AiUsage>>, Option<Arc<ConnectionHealth>>),
    ) -> Vec<Arc<dyn StepLayer>> {
        let mut layers: Vec<Arc<dyn StepLayer>> = std::mem::take(&mut self.outer_layers);
        layers.push(Arc::new(SpanLayer::new(Arc::clone(spans))));
        layers.push(Arc::new(ValidationLayer));
        layers.push(Arc::new(ConnectionOutcomeLayer {
            secrets: Arc::clone(&self.secrets),
            health: health.clone(),
        }));
        if self.sql.is_some() {
            layers.push(Arc::new(TxStepLayer {
                journal: journal.cloned(),
                clock: Arc::clone(&self.clock),
                db: self.sql.clone(),
                journal_in_tx,
                native_write: self.native.contains(crate::nodes::write::ID),
            }));
        }
        if let Some(journal) = journal {
            layers.push(Arc::new(JournalLayer::deferred(
                Arc::clone(journal),
                Arc::clone(&self.clock),
            )));
        }
        if let Some((store, ttl)) = self.idempotency.take() {
            layers.push(Arc::new(IdempotencyLayer::new(
                store,
                Arc::clone(&self.clock),
                ttl,
            )));
        }
        layers.push(Arc::new(ConnectionInjectionLayer::new(
            Arc::clone(&self.secrets),
            Arc::clone(&self.clock),
        )));
        if let Some(gateway) = &self.sql {
            layers.push(Arc::new(SqlCapabilityLayer::new(Arc::clone(gateway))));
            layers.push(Arc::new(TxSqlLayer));
        }
        if let Some(store) = &self.kv {
            layers.push(Arc::new(crate::kv::KvCapabilityLayer::new(Arc::clone(
                store,
            ))));
        }
        layers.extend(std::mem::take(&mut self.extra_layers));
        layers.push(Arc::new(RetryTimeoutLayer));
        layers.extend(self.budget_layer());
        // Innermost, as the budgets: each try of a model node that answered counts.
        let ai_layer =
            |ai: &Arc<AiUsage>| Arc::new(AiUsageLayer(Arc::clone(ai))) as Arc<dyn StepLayer>;
        layers.extend(ai_usage.as_ref().map(ai_layer));
        let settle = |journal: &Arc<DeferredJournal>| {
            Arc::new(SettleLayer(Arc::clone(journal))) as Arc<dyn StepLayer>
        };
        layers.extend(journal.map(settle));
        layers
    }

    fn config_problems(&self) -> Vec<String> {
        let mut found = crate::budget::problems(&self.budgets);
        found.extend(self.ai.problems());
        found
    }

    fn connection_health(&self) -> Option<Arc<ConnectionHealth>> {
        let sql = self.sql.clone()?;
        let clock = Arc::clone(&self.clock);
        Some(Arc::new(ConnectionHealth::new(
            sql,
            clock,
            self.budgets.clone(),
        )))
    }

    fn ai_usage(&self) -> Option<Arc<AiUsage>> {
        let (sql, clock) = (self.sql.clone()?, Arc::clone(&self.clock));
        Some(Arc::new(AiUsage::new(self.ai.as_ref().clone(), sql, clock)))
    }

    /// Near the handler, so each try of a step counts, when the project has budgets.
    fn budget_layer(&self) -> Option<Arc<dyn StepLayer>> {
        let sql = self.sql.clone().filter(|_| !self.budgets.is_empty())?;
        let clock = Arc::clone(&self.clock);
        Some(Arc::new(BudgetLayer::new(&self.budgets, sql, clock)))
    }

    /// Where steps report their spans: kept per run too when a store takes the run's trace.
    fn spans_per_run(&self) -> Arc<dyn SpanSink> {
        let spans = Arc::clone(&self.spans);
        if self.trace_store.is_none() {
            return spans;
        }
        Arc::new(RunTraceSink::new(spans, Arc::clone(&self.clock)))
    }

    /// Whether the journal is the store under the SQL gateway: the one under any decorator (the
    /// `metrics` timer), not the gateway object itself.
    fn journal_in_tx(&self) -> bool {
        matches!(
            (&self.journal, &self.sql),
            (Some(j), Some(s)) if std::ptr::addr_eq(Arc::as_ptr(j), s.store_addr())
        )
    }

    fn deferred_journal(&mut self) -> Option<Arc<DeferredJournal>> {
        let patience = std::time::Duration::from_millis(self.run_lease_ms);
        let redactor = Arc::clone(&self.redactor);
        let journal = self.journal.take()?;
        let secret = std::mem::take(&mut self.digest_secret);
        let journal = DeferredJournal::new(journal, patience, redactor).with_secret(secret);
        Some(Arc::new(journal))
    }

    /// Every problem found, with those of the configuration, or none.
    fn no_problems(&self, found: &[Problem]) -> Result<(), Vec<String>> {
        let mut problems = said(found);
        problems.extend(self.config_problems());
        problems.is_empty().then_some(()).ok_or(problems)
    }

    pub fn build(mut self) -> Result<(Engine, BTreeMap<String, WorkflowShape>), Vec<String>> {
        let headers = credential_headers(&self.workflows);
        (self.redactor, self.never_store) = hiding(&self.redactor, &self.never_store, &headers);
        self.log = Arc::new(RedactingLogger::new(self.log, Arc::clone(&self.redactor)));
        let (queries, templates, mut problems) =
            parse_named_files(&self.workflows, &self.queries, &self.templates);
        let (queries, templates) = (Arc::new(queries), Arc::new(templates));
        self.register_system_nodes(Arc::clone(&queries), Arc::clone(&templates));
        let contracts = contracts_of(&self.nodes);
        let (checked, shapes) = find_problems(&self.workflows, &contracts);
        problems.extend(checked);
        let native = &self.native;
        problems.extend(continuous_problems(&self.workflows, &contracts, native));
        if !self.only_shown {
            self.no_problems(&problems)?;
        }
        let spans = self.spans_per_run();
        let journal_in_tx = self.journal_in_tx();
        let journal = self.deferred_journal();
        let kept = (self.ai_usage(), self.connection_health());
        let layers = self.step_layers(&spans, journal.as_ref(), journal_in_tx, &kept);
        let built_requests = Arc::new(std::mem::take(&mut self.built_requests));
        let cards = &self.cards;
        cards.fill(&self.workflows, &shapes, &contracts, &self.native);
        let loaded = load_workflows(self.workflows, &built_requests, &shapes);

        let effects = |id: &str| does(&self.nodes, &self.native, id);
        let plans = seal_plans(&loaded, &effects);
        let engine = Engine {
            nodes: self.nodes,
            contracts: shared(contracts),
            native: self.native,
            plans,
            stored_plans: std::sync::Mutex::default(),
            plans_stored_at: std::sync::Mutex::default(),
            holding: HeldRuns::default(),
            stopping: tokio::sync::watch::Sender::new(false),
            env: self.env,
            spans,
            log: self.log,
            clock: self.clock,
            journal,
            journal_in_tx,
            sql: self.sql,
            trace_store: self.trace_store,
            layers,
            worker: next_worker_id(),
            run_lease_ms: self.run_lease_ms,
            keeping: Keeping {
                mode: self.keep_values,
                redactor: Arc::clone(&self.redactor),
                never_store: Arc::clone(&self.never_store),
            },
            redactor: self.redactor,
            never_store: self.never_store,
            warn_unsealed: Arc::new(AtomicBool::new(self.warn_unsealed)),
            queries,
            templates,
            cards: self.cards,
            built_requests,
            ai_usage: kept.0,
            health: kept.1,
            pauses: self.pauses.map(|store| Arc::new(pause::Pauses::new(store))),
        };
        Ok((engine, shapes))
    }
}

/// A node whose handler is in another process.
struct Elsewhere(NodeContract);

#[async_trait::async_trait]
impl NodeHandler for Elsewhere {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _: Value, _: &crate::context::NodeContext) -> Result<Value, BlokError> {
        let message = format!("\"{}\" runs only in the app.", self.0.id);
        Err(BlokError::unexpected(message, "engine"))
    }
}

/// What the node `id` does outside its run.
fn does(
    nodes: &BTreeMap<String, Arc<dyn NodeHandler>>,
    native: &BTreeSet<String>,
    id: &str,
) -> Option<Does> {
    let node = nodes.get(id)?;
    Some(Does::of(node.contract(), native.contains(id)))
}

fn contracts_of(nodes: &BTreeMap<String, Arc<dyn NodeHandler>>) -> BTreeMap<String, NodeContract> {
    let nodes = nodes.iter();
    nodes
        .map(|(id, node)| (id.clone(), node.contract().clone()))
        .collect()
}

/// How long after a worker's death the stop signal that caused it may arrive.
const STOP_FOLLOWS: std::time::Duration = std::time::Duration::from_millis(500);

/// The request headers the workflows take a credential in (`auth.header`).
fn credential_headers(workflows: &[(String, Workflow)]) -> BTreeSet<String> {
    let headers = workflows.iter().flat_map(|(_, wf)| wf.credential_headers());
    headers.cloned().collect()
}

fn shared(contracts: BTreeMap<String, NodeContract>) -> BTreeMap<String, Arc<NodeContract>> {
    let shared = contracts
        .into_iter()
        .map(|(id, contract)| (id, Arc::new(contract)));
    shared.collect()
}

/// What observers never see and what no run stores, with `headers` in both.
fn hiding(
    redactor: &Arc<Redactor>,
    never_store: &Arc<[String]>,
    headers: &BTreeSet<String>,
) -> (Arc<Redactor>, Arc<[String]>) {
    if headers.is_empty() {
        return (Arc::clone(redactor), Arc::clone(never_store));
    }
    let stored: BTreeSet<&String> = never_store.iter().chain(headers).collect();
    (
        Arc::new(redactor.also(headers)),
        stored.into_iter().cloned().collect(),
    )
}

/// Immutable, thread-safe Blok execution engine.
pub struct Engine {
    nodes: BTreeMap<String, Arc<dyn NodeHandler>>,
    /// Each node's contract, shared by its calls.
    contracts: BTreeMap<String, Arc<NodeContract>>,
    /// The ids of the engine's own nodes, which run in the host.
    native: BTreeSet<String>,
    /// Each loaded workflow's current plan, keyed by workflow id.
    plans: BTreeMap<String, Arc<RunPlan>>,
    /// Plans this engine stored or read, keyed by hash, so each is read once.
    stored_plans: std::sync::Mutex<BTreeMap<String, Arc<RunPlan>>>,
    /// When this engine last wrote each plan, by hash: it writes it again once a day.
    plans_stored_at: std::sync::Mutex<BTreeMap<String, u64>>,
    env: BTreeMap<String, String>,
    spans: Arc<dyn SpanSink>,
    log: Arc<dyn Logger>,
    clock: Arc<dyn Clock>,
    journal: Option<Arc<DeferredJournal>>,
    /// The journal is the database's own store: a block's journal writes join its transaction.
    journal_in_tx: bool,
    sql: Option<Arc<dyn SqlGateway>>,
    trace_store: Option<Arc<dyn TraceStore>>,
    layers: Vec<Arc<dyn StepLayer>>,
    /// The owner this engine writes on the runs it holds.
    worker: String,
    run_lease_ms: u64,
    /// The runs under way here, none of which this engine may claim.
    holding: HeldRuns,
    /// Turns true once this process is told to stop ([`Engine::stopping`]).
    stopping: tokio::sync::watch::Sender<bool>,
    redactor: Arc<Redactor>,
    /// Request headers no run stores (`blok.json` `"neverStore"`).
    never_store: Arc<[String]>,
    /// How a traced run keeps its steps' values.
    keeping: Keeping,
    /// Still to say that the journal is not sealed.
    warn_unsealed: Arc<AtomicBool>,
    /// The project's parsed queries and templates, and the request shapes a build declared:
    /// what [`Engine::with_workflows`] checks and seals edited workflows with.
    queries: Arc<BTreeMap<String, NamedQuery>>,
    templates: Arc<BTreeMap<String, Template>>,
    cards: Arc<crate::nodes::workflow_describe::Cards>,
    built_requests: Arc<BTreeMap<String, blok_domain::JsonSchema>>,
    /// What AI models use here; none without a project database.
    ai_usage: Option<Arc<AiUsage>>,
    health: Option<Arc<ConnectionHealth>>,
    /// The workflows whose triggers start nothing for now.
    pauses: Option<Arc<pause::Pauses>>,
}

/// The fences of the runs an engine runs now, and until when each one's lease lasts.
#[derive(Default)]
struct HeldRuns {
    runs: std::sync::Mutex<BTreeMap<String, (Fence, u64)>>,
}

impl HeldRuns {
    fn runs(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, (Fence, u64)>> {
        self.runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn hold(&self, fence: &Fence, until_ms: u64) -> HeldRun<'_> {
        let held = (fence.clone(), until_ms);
        self.runs().insert(fence.run_id.clone(), held);
        HeldRun {
            held: self,
            fence: fence.clone(),
        }
    }

    /// Notes that the journal renewed `fence`'s lease.
    fn renewed(&self, fence: &Fence, until_ms: u64) {
        if let Some((held, until)) = self.runs().get_mut(&fence.run_id)
            && held.generation == fence.generation
        {
            *until = until_ms;
        }
    }

    /// The runs whose lease ends by `at_ms`.
    fn ending_by(&self, at_ms: u64) -> Vec<Fence> {
        let runs = self.runs();
        let ending = runs.values().filter(|(_, until)| *until <= at_ms);
        ending.map(|(fence, _)| fence.clone()).collect()
    }
}

struct HeldRun<'a> {
    held: &'a HeldRuns,
    fence: Fence,
}

impl Drop for HeldRun<'_> {
    fn drop(&mut self) {
        let mut runs = self.held.runs();
        let mine = |(held, _): &(Fence, u64)| held.generation == self.fence.generation;
        if runs.get(&self.fence.run_id).is_some_and(mine) {
            runs.remove(&self.fence.run_id);
        }
    }
}

impl Engine {
    /// What AI models use and cost here; none without a project database.
    pub fn connection_health(&self) -> Option<&ConnectionHealth> {
        self.health.as_deref()
    }

    pub fn ai_usage(&self) -> Option<&AiUsage> {
        self.ai_usage.as_deref()
    }
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("nodes", &self.nodes.len())
            .field("workflows", &self.plans.len())
            .finish_non_exhaustive()
    }
}

/// Each problem as the terminal shows it.
fn said(problems: &[Problem]) -> Vec<String> {
    problems.iter().map(Problem::to_string).collect()
}

#[derive(Clone)]
pub(crate) struct UndoRecord {
    step_name: String,
    steps: Vec<Entry>,
    scope: Scope,
    /// The sub-workflow the step ran in, and its call options; None for the undoing workflow's
    /// own steps.
    call: Option<(String, CallOptions)>,
}

/// The undos of a sub-workflow's finished steps, handed up to the step that called it
/// (ADR 0035). Only the run's top workflow undoes them, with its own, and only when the run fails
/// for good: a child that undid its steps itself would undo work that a retry of the run then
/// takes from the journal as done.
#[derive(Clone, Default)]
pub struct SubUndos(Arc<std::sync::Mutex<Vec<UndoRecord>>>);

impl std::fmt::Debug for SubUndos {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubUndos").finish_non_exhaustive()
    }
}

impl SubUndos {
    /// Hands up `undos` of workflow `wf_id`, run with `options`.
    fn give(&self, wf_id: &str, undos: Vec<UndoRecord>, options: &CallOptions) {
        // An undo runs after the run's steps, outside any block they ran in.
        let call = CallOptions {
            sub_undos: None,
            transaction: None,
            ..options.clone()
        };
        let mut held = lock_plans(&self.0);
        held.extend(undos.into_iter().map(|mut record| {
            record
                .call
                .get_or_insert_with(|| (wf_id.to_owned(), call.clone()));
            record
        }));
    }

    fn take(&self) -> Vec<UndoRecord> {
        std::mem::take(&mut *lock_plans(&self.0))
    }
}

impl Engine {
    /// What `blokctl check` would say of `workflows` after the `changed` ones (by id) were edited,
    /// added or removed, on this engine's nodes, queries and templates. Nothing is built, so
    /// Studio checks a draft with it. `shapes` is what this engine's workflows were checked into.
    pub fn recheck(
        &self,
        workflows: &[(String, Workflow)],
        changed: &BTreeSet<String>,
        shapes: &BTreeMap<String, WorkflowShape>,
    ) -> Recheck {
        let node = |id: &str| self.nodes.get(id).map(|n| NodeShape::from(n.contract()));
        let mut recheck = recheck_workflows(workflows, &node, changed, shapes);
        let edited: Vec<(String, Workflow)> = workflows
            .iter()
            .filter(|(id, _)| recheck.rechecked.contains(id))
            .cloned()
            .collect();
        let mut problems = check_queries(&edited, &self.queries);
        problems.extend(check_templates(&edited, &self.templates));
        if workflows.iter().any(|(_, wf)| wf.continuous) {
            let contracts = contracts_of(&self.nodes);
            problems.extend(continuous_problems(workflows, &contracts, &self.native));
        }
        problems.append(&mut recheck.problems);
        recheck.problems = problems;
        recheck
    }

    /// The verifier's findings (ADR 0041) in the workflow `id` of `workflows`, on this engine's
    /// nodes.
    pub fn verify(&self, id: &str, workflows: &[(String, Workflow)]) -> Vec<Finding> {
        let contract = |id: &str| self.nodes.get(id).map(|node| node.contract());
        verify_workflow(id, workflows, &contract)
    }

    /// This engine with `workflows` as its workflows, after the `changed` ones (by id) were
    /// edited, added or removed: only those and the workflows that call them are checked again
    /// (against `shapes`, what this engine's workflows were checked into) and get a new plan;
    /// nodes, layers and every other plan stay as they are. A run that started on an older
    /// plan keeps it (ADR 0022). `blokctl dev` reloads an edited workflow with it.
    pub fn with_workflows(
        &self,
        workflows: Vec<(String, Workflow)>,
        changed: &BTreeSet<String>,
        shapes: &BTreeMap<String, WorkflowShape>,
    ) -> Result<(Self, BTreeMap<String, WorkflowShape>), Vec<String>> {
        let recheck = self.recheck(&workflows, changed, shapes);
        if !recheck.problems.is_empty() {
            return Err(said(&recheck.problems));
        }
        let headers = credential_headers(&workflows);
        let (redactor, never_store) = hiding(&self.redactor, &self.never_store, &headers);
        let contracts = contracts_of(&self.nodes);
        self.cards
            .fill(&workflows, &recheck.shapes, &contracts, &self.native);
        let plans = self.plans_after(workflows, &recheck.rechecked, &recheck.shapes);
        let mut engine = self.with_plans(plans);
        engine.keeping.redactor = Arc::clone(&redactor);
        engine.keeping.never_store = Arc::clone(&never_store);
        engine.redactor = redactor;
        engine.never_store = never_store;
        Ok((engine, recheck.shapes))
    }

    /// This engine with the named queries in `texts` in the place of its own by those names, or
    /// beside them; or what is wrong with them. The steps that name them are not checked here.
    pub fn with_queries(&self, texts: &BTreeMap<String, String>) -> Result<Self, Vec<Problem>> {
        let (parsed, problems) = named_queries(texts);
        if !problems.is_empty() {
            return Err(problems);
        }
        let mut queries = (*self.queries).clone();
        queries.extend(parsed);
        let mut engine = self.with_plans(self.plans.clone());
        engine.queries = Arc::new(queries);
        for node in engine.nodes.values_mut() {
            if let Some(other) = node.with_queries(&engine.queries) {
                *node = other;
            }
        }
        Ok(engine)
    }

    /// This engine again, with `plans` and nothing of its runs.
    fn with_plans(&self, plans: BTreeMap<String, Arc<RunPlan>>) -> Self {
        Self {
            nodes: self.nodes.clone(),
            contracts: self.contracts.clone(),
            native: self.native.clone(),
            plans,
            stored_plans: std::sync::Mutex::default(),
            plans_stored_at: std::sync::Mutex::default(),
            holding: HeldRuns::default(),
            stopping: self.stopping.clone(),
            env: self.env.clone(),
            spans: Arc::clone(&self.spans),
            log: Arc::clone(&self.log),
            clock: Arc::clone(&self.clock),
            journal: self.journal.clone(),
            journal_in_tx: self.journal_in_tx,
            sql: self.sql.clone(),
            trace_store: self.trace_store.clone(),
            layers: self.layers.clone(),
            worker: next_worker_id(),
            run_lease_ms: self.run_lease_ms,
            keeping: Keeping {
                mode: self.keeping.mode,
                redactor: Arc::clone(&self.keeping.redactor),
                never_store: Arc::clone(&self.keeping.never_store),
            },
            redactor: Arc::clone(&self.redactor),
            never_store: Arc::clone(&self.never_store),
            warn_unsealed: Arc::clone(&self.warn_unsealed),
            queries: Arc::clone(&self.queries),
            templates: Arc::clone(&self.templates),
            cards: Arc::clone(&self.cards),
            built_requests: Arc::clone(&self.built_requests),
            ai_usage: self.ai_usage.clone(),
            pauses: self.pauses.clone(),
            health: self.health.clone(),
        }
    }

    /// This engine's plans for `workflows`: the `resealed` ones sealed again, the others kept.
    fn plans_after(
        &self,
        workflows: Vec<(String, Workflow)>,
        resealed: &BTreeSet<String>,
        shapes: &BTreeMap<String, WorkflowShape>,
    ) -> BTreeMap<String, Arc<RunPlan>> {
        let mut plans: BTreeMap<String, Arc<RunPlan>> = workflows
            .iter()
            .filter(|(id, _)| !resealed.contains(id))
            .filter_map(|(id, _)| Some((id.clone(), Arc::clone(self.plans.get(id)?))))
            .collect();
        let reach = reached(resealed, &workflows);
        let needed = workflows
            .into_iter()
            .filter(|(id, _)| reach.contains(id))
            .collect();
        let loaded = load_workflows(needed, &self.built_requests, shapes);
        let effects = |id: &str| {
            let node = self.nodes.get(id)?;
            Some(Does::of(node.contract(), self.native.contains(id)))
        };
        for id in resealed {
            plans.insert(id.clone(), Arc::new(RunPlan::seal(id, &loaded, &effects)));
        }
        plans
    }

    /// Whether a run of workflow `id` may do something that must not be lost or repeated, so that
    /// it is journaled unless that is one commit (ADR 0059).
    pub fn changes_state(&self, id: &str) -> bool {
        self.plans.get(id).is_none_or(|plan| plan.durable())
    }

    /// Whether all that a run of workflow `id` changes is one commit on the project database,
    /// where a [`crate::MadeUp`] claim can land with it.
    pub fn commits_with_claim(&self, id: &str) -> bool {
        let one = self.plans.get(id).is_some_and(|plan| plan.one_commit());
        one && self.sql.is_some() && self.journal_in_tx
    }

    /// Calls a registered node or workflow by id with default call options.
    pub async fn call(&self, id: &str, input: Value) -> Result<Value, BlokError> {
        self.call_with_options(id, input, CallOptions::default())
            .await
    }

    /// Calls a registered node outside any run, as a trigger's guard does: no trace row, no run
    /// id and no journal. Its contract, timeout and connections hold as in a step.
    pub async fn call_guard(&self, node: &str, input: Value) -> Result<Value, BlokError> {
        self.call_guard_with(node, input, &BTreeMap::new()).await
    }

    /// [`Self::call_guard`] with the node's connections bound, as a step's `connect` binds them.
    pub async fn call_guard_with(
        &self,
        node: &str,
        input: Value,
        connect: &BTreeMap<String, String>,
    ) -> Result<Value, BlokError> {
        if !self.nodes.contains_key(node) {
            return Err(BlokError::workflow_node(
                format!("Nothing is called \"{node}\"."),
                node,
            ));
        }
        let options = CallOptions {
            connect: connect.clone(),
            ..CallOptions::default()
        };
        self.dispatch(node, input, options).await
    }

    /// What the access rule of workflow `id` (its first step, ADR 0060) returns for this request,
    /// before the workflow runs: a live route's channels may name it. Outside any run, as a
    /// guard; null when the workflow has no rule.
    pub async fn call_access(
        &self,
        id: &str,
        request: &Value,
        auth: Option<Principal>,
    ) -> Result<Value, BlokError> {
        let loaded = self.plans.get(id).and_then(|plan| plan.workflow(id));
        let Some((wf, step)) = loaded.and_then(|wf| Some((wf, access_step(&wf.workflow)?))) else {
            return Ok(Value::Null);
        };
        let mut options = CallOptions {
            auth,
            connect: step.connect.clone(),
            ..CallOptions::default()
        };
        let scope = self.workflow_scope(wf, request, &options)?;
        let mut input = render_inputs(step, &scope, id)?;
        if self.is_workflow(&step.node, &options) {
            input = called_request(input, &scope);
            options.parent = Some(id.to_owned());
        }
        let found = self.dispatch(&step.node, input, options).await?;
        // The rule's `allow`, which the workflow has as its next entry.
        if let Some(Entry::Fail(fail)) = wf.workflow.steps.get(1) {
            let mut scope = scope;
            scope.set(blok_domain::ACCESS_STEP, found.clone());
            let refuses = match &fail.condition {
                Some(cond) => eval_condition(cond, &scope, id)?,
                None => true,
            };
            if refuses {
                let err = refusal(fail, &scope, id)?;
                return Err(err);
            }
        }
        Ok(found)
    }

    /// Runs a node as a stream's source (`trigger.stream.source`, ADR 0061): outside any run, with
    /// `ctx.deliver` lent. It ends when the node returns.
    pub async fn call_source(
        &self,
        source: &blok_domain::StreamSource,
        feed: crate::streams_source::SourceFeed,
    ) -> Result<Value, BlokError> {
        let options = CallOptions {
            connect: source.connect.clone(),
            source: Some(Arc::new(feed)),
            ..CallOptions::default()
        };
        self.dispatch(&source.node, source.inputs.clone(), options)
            .await
    }

    /// Calls a registered node or workflow with explicit call metadata (`parent`, `key`, `connect`, `auth`).
    pub fn call_with_options<'a>(
        &'a self,
        id: &'a str,
        input: Value,
        mut options: CallOptions,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<Value, BlokError>> + Send + 'a>> {
        Box::pin(async move {
            if options.parent.is_none() {
                options.late_tags = self.late_tags(id, &options);
            }
            match &self.trace_store {
                Some(store) if !inside_traced_run() => {
                    Box::pin(self.dispatch_traced(store.as_ref(), id, input, options)).await
                }
                _ => {
                    // A durable run is journaled under an id whether or not traces are kept.
                    let now = self.clock.now_ms();
                    if self.journal.is_some() && options.parent.is_none() {
                        options.run_id.get_or_insert_with(|| next_run_id(now));
                    }
                    match untraced_segment(&options, now) {
                        Some(seg) => {
                            Box::pin(in_segment(seg, self.dispatch(id, input, options))).await
                        }
                        None => self.dispatch(id, input, options).await,
                    }
                }
            }
        })
    }

    async fn dispatch_traced(
        &self,
        store: &dyn TraceStore,
        id: &str,
        input: Value,
        mut options: CallOptions,
    ) -> Result<Value, BlokError> {
        let started_at_ms = self.clock.now_ms();
        let made_up = options.made_up.clone();
        let alone = options.caller_waits || made_up.is_some();
        // A cron's run has an id of its own, and is still executed once.
        let journaled = (options.run_id.is_some() && made_up.is_none())
            || self
                .plans
                .get(id)
                .is_none_or(|plan| plan.durable() && !(alone && plan.one_commit()));
        let run_id = options
            .run_id
            .clone()
            .unwrap_or_else(|| next_run_id(started_at_ms));
        options.run_id.get_or_insert_with(|| run_id.clone());
        let facts = self.facts_of(id, &input, &options);
        options.facts = Some(Arc::clone(&facts));
        let late = options.late_tags.clone();
        let start = std::time::Instant::now();
        let incoming = incoming_trace();
        let seg = TraceContext::for_segment(incoming, &run_id, started_at_ms);
        let (outcome, spans) = Box::pin(in_segment(
            seg,
            collect_spans(
                &self.keeping,
                options.trial.is_some(),
                self.dispatch(id, input, options),
            ),
        ))
        .await;
        let mut facts = Arc::unwrap_or_clone(facts);
        if let Some(late) = late {
            facts.tags.extend(late.all());
        }
        let plan = self.plans.get(id);
        facts.continuous = plan
            .and_then(|plan| plan.workflow(id))
            .is_some_and(|wf| wf.workflow.continuous);
        let still = plan.is_some_and(|plan| !plan.changes());
        facts.idle = made_up.is_some_and(|run| !run.has_changed()) || facts.continuous && still;
        let run = TraceRun {
            run_id,
            workflow_id: id.to_owned(),
            // A try that got where it was asked to stop did not fail.
            ok: match &outcome {
                Ok(_) => true,
                Err(err) => err.code == CODE_TRY_STOPPED,
            },
            error_code: outcome.as_ref().err().map(|e| e.code.clone()),
            duration_ms: start.elapsed().as_secs_f64() * 1000.0,
            started_at_ms,
            trace_id: Some(seg.trace_id_hex()),
            parent_span_id: incoming.map(|c| format!("{:016x}", c.span_id)),
            facts,
        };
        // A run that failed may have gone on as a durable one, which a later execution finishes; a
        // pass of a `continuous` workflow never does.
        let ends_here = run.facts.continuous || plan.is_some_and(|plan| !plan.durable());
        let whole = !journaled && (run.ok || ends_here);
        persist_run(store, self.log.as_ref(), run, spans, whole).await;
        outcome
    }

    async fn dispatch(
        &self,
        id: &str,
        input: Value,
        options: CallOptions,
    ) -> Result<Value, BlokError> {
        if let Some(handler) = self.nodes.get(id) {
            // What a node measures in a try is no measure of the app.
            let metrics: Arc<dyn SpanSink> = match options.trial {
                Some(_) => Arc::new(NoopSpanSink),
                None => Arc::clone(&self.spans),
            };
            let req = StepCall {
                handler: Arc::clone(handler),
                contract: self
                    .contracts
                    .get(id)
                    .map_or_else(|| Arc::new(handler.contract().clone()), Arc::clone),
                input,
                options,
                log: Arc::clone(&self.log),
                metrics,
                connections: BTreeMap::new(),
                sql: None,
                kv: None,
            };
            return Next::new(&self.layers)
                .run(req)
                .await
                .map(|outcome| outcome.output)
                .map_err(|failure| failure.error);
        }
        // Inside a run, its plan's version of the workflow; otherwise the one loaded now.
        let plan = options
            .plan
            .as_ref()
            .filter(|plan| plan.workflow(id).is_some())
            .cloned()
            .or_else(|| self.plans.get(id).cloned());
        if let Some(plan) = plan {
            let options = CallOptions {
                plan: Some(Arc::clone(&plan)),
                ..options
            };
            if let Some(wf) = plan.workflow(id) {
                return self.run_workflow(wf, input, options).await;
            }
        }
        Err(BlokError::workflow_node(
            format!("Nothing is called \"{id}\"."),
            id,
        ))
    }

    /// The contract of the node `id`.
    pub fn contract(&self, id: &str) -> Option<&NodeContract> {
        self.contracts.get(id).map(Arc::as_ref)
    }

    pub fn workflow(&self, id: &str) -> Option<&Workflow> {
        self.plans
            .get(id)
            .and_then(|plan| plan.workflow(id))
            .map(|w| &w.workflow)
    }

    /// The hash of the plan a run of workflow `id` would store if it started now.
    pub fn plan_hash(&self, id: &str) -> Option<&str> {
        self.plans.get(id).map(|plan| plan.hash())
    }

    /// Which runs keep their steps' values.
    #[must_use]
    pub const fn keeps_values(&self) -> KeepValues {
        self.keeping.mode
    }

    /// The plan a new run of workflow `id` takes.
    #[must_use]
    pub fn plan(&self, id: &str) -> Option<&Arc<RunPlan>> {
        self.plans.get(id)
    }

    /// Whether `id` names a workflow, in the run's plan or loaded now.
    fn is_workflow(&self, id: &str, options: &CallOptions) -> bool {
        options
            .plan
            .as_ref()
            .is_some_and(|plan| plan.workflow(id).is_some())
            || self.plans.contains_key(id)
    }

    pub fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }

    /// The project database, when the engine has one.
    pub fn database(&self) -> Option<&Arc<dyn SqlGateway>> {
        self.sql.as_ref()
    }

    /// What this engine calls itself on what it holds: no other engine has the same name.
    pub fn worker(&self) -> &str {
        &self.worker
    }

    pub fn logger(&self) -> &Arc<dyn Logger> {
        &self.log
    }

    /// What answers read by people and tools (the Studio run API) pass through (ADR 0030).
    pub fn redactor(&self) -> &Arc<Redactor> {
        &self.redactor
    }

    /// `log` with its lines passed through this engine's redactor, for loggers the engine does
    /// not own (the HTTP layer's).
    pub fn redact_log(&self, log: Arc<dyn Logger>) -> Arc<dyn Logger> {
        Arc::new(RedactingLogger::new(log, Arc::clone(&self.redactor)))
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// Resumes a suspended or crashed durable workflow run from its `RunJournal`.
    /// Signals an unfinished run, by id or key, and wakes it if it waits (ADR 0022). A
    /// `dedupe_key` the run already got (by key, any run of the key) is ignored; without one, every
    /// call is a new signal.
    pub async fn signal(
        &self,
        target: &SignalTarget,
        name: &str,
        payload: &Value,
        dedupe_key: Option<&str>,
    ) -> Result<String, BlokError> {
        let Some(journal) = &self.journal else {
            return Err(target.not_found());
        };
        let dedupe = dedupe_key.map_or_else(fresh_dedupe_key, ToOwned::to_owned);
        let run_id = journal
            .signal(target, name, payload, &dedupe, self.clock.now_ms())
            .await?;
        // The run may be due now: this process's claimer looks at once (CLOUD-36).
        crate::wake::wakeups().wake_runs();
        Ok(run_id)
    }

    /// Gives up on a `stuck` or `failed` run (CLOUD-35), recording why, who and when.
    pub async fn abandon_run(
        &self,
        run_id: &str,
        reason: &str,
        by: Option<String>,
    ) -> Result<(), BlokError> {
        let Some(journal) = &self.journal else {
            return Err(SignalTarget::Run(run_id.to_owned()).not_found());
        };
        let abandon = RunAbandon {
            reason: reason.to_owned(),
            by,
            at_ms: self.clock.now_ms(),
        };
        if journal.abandon_run(run_id, &abandon).await? {
            self.forget_run(journal, run_id).await;
            return Ok(());
        }
        let Some(run) = journal.get_run(run_id).await? else {
            return Err(BlokError::new(
                CODE_RUN_NOT_FOUND,
                format!("Durable run \"{run_id}\" was not found in the journal."),
                "engine",
                ErrorCategory::NotFound,
            )
            .with_http_status(404));
        };
        Err(BlokError::new(
            "run_not_abandonable",
            format!(
                "Run \"{run_id}\" is {}: only a stuck or failed run can be abandoned.",
                run.status.as_str()
            ),
            "engine",
            ErrorCategory::Conflict,
        )
        .with_http_status(409))
    }

    pub async fn resume_run(&self, run_id: &str) -> Result<Value, BlokError> {
        let Some(journal) = &self.journal else {
            return Err(BlokError::new(
                "journal_not_configured",
                "Cannot resume a durable run without a configured RunJournal.",
                "engine",
                blok_domain::ErrorCategory::Configuration,
            ));
        };
        let Some(record) = journal.get_run(run_id).await? else {
            return Err(BlokError::new(
                "run_not_found",
                format!("Durable run \"{run_id}\" was not found in the journal."),
                "engine",
                blok_domain::ErrorCategory::NotFound,
            ));
        };
        if matches!(
            record.status,
            RunStatus::Completed | RunStatus::Compensated | RunStatus::Cancelled
        ) {
            return Err(BlokError::new(
                "run_already_finished",
                format!(
                    "Durable run \"{run_id}\" is already in terminal state \"{}\".",
                    record.status.as_str()
                ),
                "engine",
                blok_domain::ErrorCategory::Conflict,
            ));
        }
        if record.status == RunStatus::Failed && is_never_stored(&record.input) {
            return Err(rerun::input_not_kept(run_id));
        }
        if record.status == RunStatus::Failed {
            if input_lost_secrets(&record.input) {
                return Err(values_gone(run_id, Gone::Secrets));
            }
            let gone = crate::forget::gone(journal.as_ref(), run_id).await?;
            if gone != Gone::Nothing {
                return Err(values_gone(run_id, gone));
            }
        }
        let now = self.clock.now_ms();
        let lease = journal
            .start_run(&RunRecord {
                updated_at_ms: now,
                lease: self.new_lease(now, true),
                ..record.clone()
            })
            .await?;
        let fence = self.fence_of(run_id, &lease)?;
        // The lease start_run returned: its attempt counts this resume.
        let waited_ms = timeout::waited_until(&record, now);
        let held = RunRecord {
            waited_ms,
            lease,
            ..record
        };
        self.run_held(held, fence, FailedStep::default()).await
    }

    /// Replays a run this engine holds, first passing the wait it was suspended at.
    /// `failed` learns the step whose failure ended it.
    async fn run_held(
        &self,
        mut record: RunRecord,
        fence: Fence,
        failed: FailedStep,
    ) -> Result<Value, BlokError> {
        if let Some(journal) = &self.journal {
            if record.plan_hash.is_none() {
                record.plan_hash = self.adopt_plan(journal, &record).await?;
            }
            // A run suspended before waits recorded their target: its wait keeps the old one.
            if let (Some(key), Some(at)) = (&record.wakeup_step_key, record.wakeup_at_ms)
                && journal.get_step(&record.run_id, key).await?.is_none()
            {
                journal
                    .save_step(&fence, key, &json!({ "until": at }))
                    .await?;
            }
        }
        self.resume_record(record, fence, failed).await
    }

    /// A run stored before plans existed takes the plan loaded now, and keeps it.
    async fn adopt_plan(
        &self,
        journal: &DeferredJournal,
        record: &RunRecord,
    ) -> Result<Option<String>, BlokError> {
        let Some(plan) = self.plans.get(&record.workflow_id) else {
            return Ok(None);
        };
        self.store_plan(journal, plan).await?;
        let pinned = RunRecord {
            plan_hash: Some(plan.hash().to_owned()),
            ..record.clone()
        };
        journal.start_run(&pinned).await?;
        Ok(pinned.plan_hash)
    }

    /// Replays a run with the plan it started with; a run stored before plans existed uses the
    /// workflow loaded now.
    async fn resume_record(
        &self,
        record: RunRecord,
        fence: Fence,
        failed: FailedStep,
    ) -> Result<Value, BlokError> {
        let plan = match &record.plan_hash {
            Some(hash) => Some(self.load_plan(hash).await?),
            None => None,
        };
        // A claimed `unwinding` run fails at its first step not done, with its first error.
        let unwinding = cancel::unwinding_error(&record);
        let answers_again = record.run_key.is_some() && !record.holds_business_key();
        let facts = self.facts_again(&record, plan.as_ref());
        let age = Some(Box::new(RunAge::of(&record)));
        let opts = CallOptions {
            run_id: Some(record.run_id),
            auth: record.auth,
            plan,
            fence: Some(fence),
            answers_again,
            parent_run: record.parent_run_id,
            unwinding,
            facts: Some(Arc::new(facts)),
            age,
            attempt: u32::try_from(record.lease.attempt).unwrap_or(u32::MAX),
            failed_step: Some(failed),
            ..CallOptions::default()
        };
        self.call_with_options(&record.workflow_id, record.input, opts)
            .await
    }

    async fn load_plan(&self, hash: &str) -> Result<Arc<RunPlan>, BlokError> {
        if let Some(plan) = self.plans.values().find(|plan| plan.hash() == hash) {
            return Ok(Arc::clone(plan));
        }
        if let Some(plan) = lock_plans(&self.stored_plans).get(hash) {
            return Ok(Arc::clone(plan));
        }
        let stored = match &self.journal {
            Some(journal) => journal.get_plan(hash).await?,
            None => None,
        };
        let Some(json) = stored else {
            return Err(BlokError::new(
                "run_plan_missing",
                format!("The plan {hash} of this run is not in the journal."),
                "engine",
                blok_domain::ErrorCategory::Internal,
            ));
        };
        let plan = Arc::new(RunPlan::from_stored(hash, &json)?);
        lock_plans(&self.stored_plans).insert(hash.to_owned(), Arc::clone(&plan));
        Ok(plan)
    }

    /// Claims up to `limit` runs that are due, or whose holder stopped renewing its lease.
    pub async fn claim_runs(&self, limit: u32) -> Result<Vec<RunRecord>, BlokError> {
        let Some(journal) = &self.journal else {
            return Ok(Vec::new());
        };
        // Read first: what runs here is renewed past this moment, so the claim cannot take it.
        let now = self.clock.now_ms();
        self.renew_held(journal, now).await?;
        journal
            .claim_runs(&self.worker, now, self.run_lease_ms, limit)
            .await
    }

    /// A lease held here runs out by the clock while its run is still under way when the process
    /// was paused or starved, the computer slept, or the database was too busy to renew it. It is
    /// renewed before this process claims, or it would take its own runs and start their steps a
    /// second time (BLOK-241, BLOK-765). One another replica took meanwhile stays its: the renewal
    /// is refused and that run's watchdog stops it.
    async fn renew_held(&self, journal: &DeferredJournal, now: u64) -> Result<(), BlokError> {
        let soon = now.saturating_add(self.run_lease_ms / 6);
        for fence in self.holding.ending_by(soon) {
            self.renew(journal, &fence).await?;
        }
        Ok(())
    }

    /// Renews a lease held here for its whole length; false when another worker has the run.
    async fn renew(&self, journal: &DeferredJournal, fence: &Fence) -> Result<bool, BlokError> {
        let until = self.clock.now_ms().saturating_add(self.run_lease_ms);
        let kept = journal.renew_lease(fence, until).await?;
        if kept {
            self.holding.renewed(fence, until);
        }
        Ok(kept)
    }

    /// Runs a claimed run to its end or its next suspension, fenced by the claim's generation.
    pub async fn run_claimed(&self, run: RunRecord) -> Result<Value, BlokError> {
        let fence = self.fence_of(&run.run_id, &run.lease)?;
        let run = self.stop_endless(run, &fence).await?;
        let ids = (run.run_id.clone(), run.workflow_id.clone());
        let failed = FailedStep::default();
        let outcome = self.run_held(run, fence, failed.clone()).await;
        if let Err(err) = &outcome {
            self.log_background((&ids.0, &ids.1), &failed, err);
        }
        outcome
    }

    /// A claimed run whose attempts keep dying without a word (BLOK-250) comes back `unwinding`,
    /// so it undoes what it did and fails; one that dies undoing too ends `stuck`, with the error.
    async fn stop_endless(
        &self,
        mut run: RunRecord,
        fence: &Fence,
    ) -> Result<RunRecord, BlokError> {
        let max = self
            .nodes
            .values()
            .filter_map(|node| node.contract().retries)
            .map(|retries| u64::from(retries) + 1)
            .fold(RUN_MAX_ATTEMPTS, u64::max)
            .max(u64::from(self.step_attempts(&run.workflow_id)));
        let next = next_attempt(run.lease.attempt, max);
        let (Some(journal), true) = (&self.journal, next != NextAttempt::Run) else {
            return Ok(run);
        };
        let now = self.clock.now_ms();
        if next == NextAttempt::GiveUp {
            let err = run_never_ended(&run.run_id, run.lease.attempt, run.error.as_deref());
            self.log.error(&err.to_string());
            let end = (RunStatus::Stuck, Some(&err));
            self.note_end(journal, &run.run_id, end, &CallOptions::default())
                .await;
            journal
                .complete_run(fence, RunStatus::Stuck, None, Some(&err.to_string()), now)
                .await?;
            if let Some(parent) = &run.parent_run_id {
                self.tell_parent(journal, parent, &run.run_id, RunStatus::Stuck)
                    .await;
            }
            return Err(err);
        }
        if run.status != RunStatus::Unwinding {
            let err = run_never_ended(&run.run_id, run.lease.attempt, run.error.as_deref());
            self.log.error(&err.to_string());
            journal.begin_unwind(fence, &err.to_string(), now).await?;
            run.status = RunStatus::Unwinding;
            run.error = Some(err.to_string());
        }
        Ok(run)
    }

    /// The most attempts a step's own `retries` gives a run of `workflow`, over the workflows it
    /// runs too; 0 when no step sets one. A trigger that counts deliveries itself lets that many
    /// through before it takes the run as one that never ends (BLOK-377).
    #[must_use]
    pub fn step_attempts(&self, workflow: &str) -> u32 {
        self.plans
            .get(workflow)
            .map_or(0, |plan| plan.step_attempts())
    }

    /// A new lease held by this engine from `now`: the start of a run or a manual resume. A run
    /// the claim may retry gets the time of that retry; a run its caller retries gets none.
    fn new_lease(&self, now: u64, claimable: bool) -> RunLease {
        RunLease {
            owner: Some(self.worker.clone()),
            generation: 1,
            attempt: 1,
            lease_until_ms: Some(now.saturating_add(self.run_lease_ms)),
            next_at_ms: claimable.then(|| now.saturating_add(run_backoff_ms(1))),
        }
    }

    /// The fence of a stored lease when this engine holds it; `lease_lost` when another does.
    fn fence_of(&self, run_id: &str, lease: &RunLease) -> Result<Fence, BlokError> {
        if lease.owner.as_deref() == Some(self.worker.as_str()) {
            Ok(Fence {
                run_id: run_id.to_owned(),
                generation: lease.generation,
            })
        } else {
            Err(BlokError::lease_lost(run_id, "engine"))
        }
    }

    /// Claims up to `limit` runs and runs them concurrently.
    /// Alerts once for each step of an open run past its `deadline` (CLOUD-34): an error log
    /// line `run.deadline_missed` and a run event; returns how many. Workers call it as they poll.
    pub async fn alert_deadlines(&self, limit: u32) -> Result<usize, BlokError> {
        let Some(journal) = &self.journal else {
            return Ok(0);
        };
        let now = self.clock.now_ms();
        let overdue = journal.take_overdue_deadlines(now, limit).await?;
        for late in &overdue {
            self.log.error(&format!(
                "run.deadline_missed: step \"{}\" of run \"{}\" was due at {} and has not finished.",
                late.step_key, late.run_id, late.due_at_ms
            ));
            let Some(run) = journal.get_run(&late.run_id).await? else {
                continue;
            };
            let event = RunEvent {
                run_id: late.run_id.clone(),
                generation: run.lease.generation,
                step_key: late.step_key.clone(),
                kind: RunEventKind::DeadlineMissed,
                at_ms: now,
                detail: Some(late.due_at_ms.to_string()),
            };
            match journal.append_event(&event).await {
                // A claim moved the run on meanwhile: the log line stands.
                Err(err) if err.code != CODE_LEASE_LOST => return Err(err),
                _ => {}
            }
            self.note_late(journal, &run, late).await?;
        }
        Ok(overdue.len())
    }

    pub async fn process_claimed(
        &self,
        limit: u32,
    ) -> Result<Vec<(String, Result<Value, BlokError>)>, BlokError> {
        let runs = self.claim_runs(limit).await?;
        Ok(futures::future::join_all(runs.into_iter().map(|run| async {
            let run_id = run.run_id.clone();
            (run_id, self.run_claimed(run).await)
        }))
        .await)
    }

    async fn run_workflow(
        &self,
        wf: &LoadedWorkflow,
        given: Value,
        mut options: CallOptions,
    ) -> Result<Value, BlokError> {
        if options.parent.is_some() {
            options.depth = options.depth.saturating_add(1);
            if options.depth > MAX_WORKFLOW_DEPTH {
                return Err(too_deep(&wf.id));
            }
        } else {
            options.only_try = wf.workflow.never_store;
        }
        options.never_store |= wf.workflow.never_store;
        let never = options.never_store;
        // Under way until it ends, whoever started it: the process is not frozen meanwhile.
        let _work = options.parent.is_none().then(|| crate::freeze().work());
        let start = std::time::Instant::now();
        let (parent, key) = (options.parent.clone(), options.key.clone());
        // A sub-workflow step's path is the prefix its steps' keys carry (ADR 0035).
        let path = parent.as_ref().and(options.step_key_prefix.clone());
        let within = options.within.clone();
        let branch = options.branch.as_deref().map(str::to_owned);
        if path.is_some() {
            options.within.clone_from(&path);
        }
        let root = options
            .plan
            .as_ref()
            .map_or(wf.id.as_str(), |plan| plan.root());
        let subject = Subject::new(options.run_id.clone(), root.to_owned());
        if path.is_none() {
            subject.tell(None, None, LiveState::Running);
        }
        // A step that calls a workflow gives it a request made of its inputs.
        let kept = match &path {
            Some(_) => keep_input(given.get("body").unwrap_or(&Value::Null), never),
            None => keep_request(&given, never),
        };
        let held =
            !never && (options.plan.as_ref()).is_some_and(|plan| plan.holds_answer_of(&wf.id));
        let outcome = self.run_workflow_held(wf, &given, options).await;
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let node = path.as_ref().map(|_| wf.id.as_str());
        subject.ended(path.as_deref(), node, ms, outcome.as_ref().err());
        self.spans.record(Span {
            id: wf.id.clone(),
            kind: UnitKind::Workflow,
            parent,
            key,
            ms,
            attempts: 1,
            ok: outcome.as_ref().err().is_none_or(is_waiting),
            error: outcome.as_ref().err().map(|e| e.code.clone()),
            path,
            within,
            branch,
        });
        match &outcome {
            // It read a step with `neverStore`: the run keeps the size of its answer.
            Ok(answer) if held && kept.is_some() => keep_ended(kept, Ok(&never_stored(answer))),
            outcome => keep_ended(kept, outcome.as_ref()),
        }
        outcome
    }

    /// Checks the request, takes the run (at the top level), then runs the body while renewing
    /// the run's lease.
    async fn run_workflow_held(
        &self,
        wf: &LoadedWorkflow,
        given: &Value,
        mut options: CallOptions,
    ) -> Result<Value, BlokError> {
        if options.parent.is_none() {
            options.failed_step.get_or_insert_with(FailedStep::default);
        }
        // Boxed: what a run holds stays off the stack of the route that waits for it.
        let mut outcome = Box::pin(self.run_taken(wf, given, &mut options)).await;
        if let Err(err) = &outcome
            && cron_tick_cut(&options, err)
        {
            options.failed_step = Some(FailedStep::default());
            options.attempt = options.attempt.max(1).saturating_add(1);
            outcome = Box::pin(self.run_taken(wf, given, &mut options)).await;
        }
        if let Err(err) = &outcome
            && options.fence.is_none()
        {
            self.note_plain(&wf.id, &options, err).await;
        }
        outcome
    }

    async fn run_taken(
        &self,
        wf: &LoadedWorkflow,
        given: &Value,
        options: &mut CallOptions,
    ) -> Result<Value, BlokError> {
        options.ends = timeout::ends(wf, options, self.clock.now_ms());
        if self.commits_once(options) {
            let passing = match self.run_one_commit(wf, given, options).await {
                Ok(outcome) => return outcome,
                Err(passing) => passing,
            };
            if let (Some(run), Some(db)) = (&options.made_up, &self.sql) {
                run.claim_on(db.as_ref()).await?;
            }
            if wf.workflow.continuous {
                // The next pass is its next try (ADR 0083).
                return Err(passing);
            }
        }
        if options.parent.is_none() && options.fence.is_some() && is_never_stored(given) {
            return Err(self.end_unkept(wf, options).await);
        }
        let scope = match self.workflow_scope(wf, given, options) {
            Ok(scope) => scope,
            // A run the journal holds already ends here: left open, it would be claimed and
            // refused again until it was taken for one that never ends.
            Err(err) => {
                let err = as_told(options, err);
                let end = self.record_run_finish(options, RunStatus::Failed, None, Some(&err));
                end.await?;
                return Err(err);
            }
        };
        if let Some(output) = self.record_run_start(wf, given, options).await? {
            return Ok(output);
        }
        if options.age.is_some() {
            // The journal may know the run from before: a queue job delivered again.
            options.ends = timeout::ends(wf, options, self.clock.now_ms());
        }
        // A called workflow keeps its caller's flag: it is the one a stop raises (BLOK-759).
        if options.parent.is_none() || options.cancel_seen.is_none() {
            options.cancel_seen = Some(cancel::flag(options));
        }
        // Effect-free steps of this run ride its next durable write (`deferred.rs`).
        let _deferring = self.track_run(options);
        let body = self.execute_workflow_body(wf, scope, options);
        let outcome = self.keep_lease(options, body).await;
        self.forget_secrets(wf, given, options).await;
        outcome
    }

    /// Whether the run needs no journal because its one change is one commit on the project
    /// database, and its caller waits for the answer: a crash before the commit left nothing, and
    /// the caller sees that its request failed (ADR 0059) or makes up for it (`made_up`). A run
    /// held by a key, retried by its caller or resumed is journaled as ever.
    fn commits_once(&self, options: &CallOptions) -> bool {
        (options.caller_waits || options.made_up.is_some())
            && options.trial.is_none()
            && options.parent.is_none()
            && options.fence.is_none()
            && options.run_key.is_none()
            // It runs a passing failure again from the start, and so its caller would get pieces twice.
            && options.stream.is_none()
            && options.caller_retries.is_none()
            && options.parent_run.is_none()
            && self.journal.is_some()
            && self.sql.is_some()
            && options.plan.as_ref().is_some_and(|plan| plan.one_commit())
    }

    /// Runs a workflow whose one change is one commit, without the journal. An outer error when it
    /// failed for a passing reason (a busy database, a lost worker) with nothing committed: the caller
    /// then runs it again as a journaled run, which retries it as any durable run.
    async fn run_one_commit(
        &self,
        wf: &LoadedWorkflow,
        given: &Value,
        options: &mut CallOptions,
    ) -> Result<Result<Value, BlokError>, BlokError> {
        let scope = match self.workflow_scope(wf, given, options) {
            Ok(scope) => scope,
            Err(err) => return Ok(Err(err)),
        };
        let once = OneCommit::of(options.made_up.clone());
        options.one_commit = Some(once.clone());
        let outcome = self.execute_workflow_body(wf, scope, options).await;
        options.one_commit = None;
        match outcome {
            Err(err) if err.retryable && !once.committed() => Err(err),
            outcome => Ok(outcome),
        }
    }

    /// Ends a run a crash cut short whose workflow has `neverStore`: nothing has its request, so it
    /// cannot go on. What its steps did stays, and its rows say which ones ended.
    async fn end_unkept(&self, wf: &LoadedWorkflow, options: &CallOptions) -> BlokError {
        let run_id = options.run_id.as_deref().unwrap_or_default();
        // One that was stopped ends as such.
        let err = match &options.unwinding {
            Some(stopped) => unwound_error(stopped),
            None => rerun::input_not_kept(run_id),
        };
        self.end_failed(&wf.id, Vec::new(), err, options).await
    }

    /// The input an open run stores: credential headers and cookies only when its workflow reads
    /// them, so a retry sees them (BLOK-148) and a run that never needs them never stores them; a
    /// header the project never stores, not even then (BLOK-238).
    fn stored_input(&self, wf: &LoadedWorkflow, given: &Value) -> Value {
        if wf.workflow.never_store {
            return never_stored(given);
        }
        let text = serde_json::to_string(&wf.workflow).unwrap_or_default();
        let reads = |what: &str| text.contains(what);
        let mut input = open_run_input(given, reads("request.headers"), reads("request.cookies"));
        blank_headers(&mut input, &self.never_store);
        input
    }

    /// A run that has ended keeps its input without the values the redactor hides (`password`,
    /// `token`, `cardNumber`, blok.json `"redact"`; ADR 0030 addendum). The store changes only an
    /// ended run, which nothing resumes; an open one keeps what its retry or resume replays.
    /// A failed write is logged, never the run's error.
    async fn forget_secrets(&self, wf: &LoadedWorkflow, given: &Value, options: &CallOptions) {
        let (Some(journal), Some(fence), None) = (&self.journal, &options.fence, &options.parent)
        else {
            return;
        };
        let run_id = &fence.run_id;
        let input = self.redactor.finished_input(&self.stored_input(wf, given));
        // Earlier generations of the run may have stored what this one never saw.
        let stored =
            fence.generation > 1 || journal.has_secret(run_id) || journal.has_reads(run_id);
        if input.is_some() || journal.has_secret(run_id) || journal.has_open_reads(run_id) {
            self.warn_unsealed(&wf.id);
        }
        let forgotten = async {
            if let Some(input) = &input {
                journal.redact_finished_input(run_id, input).await?;
            }
            if !stored {
                return Ok(());
            }
            let Some(run) = journal.get_run(run_id).await? else {
                return Ok(());
            };
            let Some(may) = crate::forget::allowed(journal.as_ref(), &run, options).await? else {
                return Ok(());
            };
            let kept = crate::forget::forget(journal.as_ref(), &self.redactor, run_id, may).await?;
            if kept && let Some(flag) = &options.kept_secret {
                flag.store(true, Ordering::Release);
            }
            Ok::<(), BlokError>(())
        };
        if let Err(err) = forgotten.await {
            self.log
                .error(&format!("run {run_id} keeps its secrets: {err}"));
        }
    }

    /// Takes away what the redactor hides in an ended run nobody asks again: its key keeps the
    /// answer elsewhere now (`CallOptions::answers_again`), or a person gave it up. An open run
    /// stays as it is; a failed write is logged.
    pub async fn forget_answer(&self, run_id: &str) {
        if let Some(journal) = &self.journal {
            self.forget_run(journal, run_id).await;
        }
    }

    async fn forget_run(&self, journal: &DeferredJournal, run_id: &str) {
        let all = crate::forget::Forgets {
            steps: true,
            output: true,
        };
        let forgotten = async {
            if let Some(run) = journal.get_run(run_id).await?
                && let Some(input) = self.redactor.finished_input(&run.input)
            {
                journal.redact_finished_input(run_id, &input).await?;
            }
            crate::forget::forget(journal, &self.redactor, run_id, all).await
        };
        if let Err(err) = forgotten.await {
            self.log
                .error(&format!("run {run_id} keeps its secrets: {err}"));
        }
    }

    /// Says once per process that open runs keep such values in clear (`journal_unsealed`).
    fn warn_unsealed(&self, wf_id: &str) {
        if self.warn_unsealed.swap(false, Ordering::Relaxed) {
            self.log.error(&format!(
                "journal_unsealed: {wf_id} stores values under names this project hides (password, token, ...), or digests of what it reads with \"neverStore\", in clear while its runs are open. Set BLOK_JOURNAL_KEY (32 bytes in base64) to seal the run journal."
            ));
        }
    }

    /// Runs `work` while renewing the run's lease every third of it, so no worker claims a live
    /// run. The watchdog cancels `work` (drops it) with `lease_lost` when a renewal is refused,
    /// or when none is answered by the end of the lease.
    async fn keep_lease(
        &self,
        options: &CallOptions,
        work: impl Future<Output = Result<Value, BlokError>>,
    ) -> Result<Value, BlokError> {
        let (Some(journal), Some(fence), None) = (&self.journal, &options.fence, &options.parent)
        else {
            return work.await;
        };
        let until = self.clock.now_ms().saturating_add(self.run_lease_ms);
        let _held = self.holding.hold(fence, until);
        let flag = options.cancel_seen.as_ref();
        let _told = flag.map(|flag| crate::stops().hold(&fence.run_id, flag));
        tokio::select! {
            out = work => out,
            lost = self.watchdog(journal, fence, options) => Err(self.still_running(options, lost)),
        }
    }

    /// Renews `fence`'s lease until it is lost; returns the `lease_lost` that stops the run.
    /// The stop margin is a sixth of the lease (5 s of the default 30 s, ADR 0022). Past it the
    /// journal is asked one last time: the process may have been starved or asleep, or the database
    /// busy, and only the journal knows whether another worker took the run (its generation moved)
    /// or not (BLOK-765). With no answer the run stops, before its lease ends when it still can. A
    /// thaw renews at once, and gives the database time to answer again.
    async fn watchdog(
        &self,
        journal: &DeferredJournal,
        fence: &Fence,
        options: &CallOptions,
    ) -> BlokError {
        use tokio::time::{Duration, Instant};
        let lease_ms = self.run_lease_ms.max(1);
        let lease = Duration::from_millis(lease_ms);
        let margin = Duration::from_millis(lease_ms / 6);
        let held = Duration::from_millis(lease_ms - lease_ms / 6);
        let mut stop_at = Instant::now() + held;
        let mut phase = crate::freeze().watch();
        let mut thaws = crate::freeze().thaws();
        loop {
            tokio::select! {
                () = tokio::time::sleep_until((Instant::now() + lease / 3).min(stop_at)) => {},
                Ok(_) = phase.wait_for(|phase| phase.thaws != thaws) => {},
            }
            let seen = crate::freeze().thaws();
            if seen != thaws {
                thaws = seen;
                stop_at = Instant::now() + held;
            }
            let sent = Instant::now();
            let last = sent >= stop_at;
            let in_time = stop_at + margin / 2;
            let answer_by = match last {
                false => stop_at,
                true if sent < in_time => in_time,
                true => sent + margin,
            };
            match tokio::time::timeout_at(answer_by, self.renew(journal, fence)).await {
                Ok(Ok(true)) => {
                    stop_at = sent + held;
                    let look = self.see_cancel(journal, fence, options);
                    let _ = tokio::time::timeout_at(stop_at, look).await;
                }
                Ok(Ok(false)) => break,
                Err(_) => {}
                Ok(Err(err)) => self.log.error(&format!(
                    "journal renew_lease({}) failed: {}",
                    fence.run_id, err.message
                )),
            }
            if last && Instant::now() >= stop_at {
                break;
            }
        }
        self.log
            .error(&format!("run {} lost its lease; stopping", fence.run_id));
        BlokError::lease_lost(&fence.run_id, "engine")
    }

    /// The request checked against the workflow's shape, as the scope its steps start from.
    fn workflow_scope(
        &self,
        wf: &LoadedWorkflow,
        given: &Value,
        options: &CallOptions,
    ) -> Result<Scope, BlokError> {
        if options.parent.is_some() && given.get("body").is_some_and(is_never_stored) {
            return Ok(self.request_scope(given.clone(), options));
        }
        let request_map = coerce_request(given, wf.request_shape.as_ref());
        let request_val = Value::Object(request_map);

        if let Some(shape) = &wf.request_shape {
            let missing: Vec<String> = required_paths(shape)
                .into_iter()
                .filter(|path| dig_json(&request_val, path).is_none())
                .map(|path| path.join("."))
                .collect();
            if !missing.is_empty() {
                let msg = format!("The request is missing: {}.", missing.join(", "));
                return Err(BlokError::invalid_input(msg, &wf.id)
                    .with_details(serde_json::json!({ "missing": missing })));
            }
        }

        Ok(self.request_scope(request_val, options))
    }

    /// Who starts this run and what it is about: the ones a resumed run has, else what the
    /// workflow's `tags` read of the request.
    fn facts_of(&self, id: &str, given: &Value, options: &CallOptions) -> Arc<RunFacts> {
        if let Some(facts) = &options.facts {
            return Arc::clone(facts);
        }
        let subject = options.auth.as_ref().map(|by| by.subject.clone());
        let mut facts = RunFacts {
            started_by: options.started_by.map(str::to_owned),
            subject: subject.filter(|_| options.started_by.is_some()),
            ..RunFacts::default()
        };
        let plan = options.plan.as_ref().or_else(|| self.plans.get(id));
        let tagged = plan.and_then(|plan| plan.workflow(id));
        if let Some(wf) = tagged.filter(|wf| !wf.workflow.tags.is_empty()) {
            let request = coerce_request(given, wf.request_shape.as_ref());
            let scope = self.request_scope(Value::Object(request), options);
            facts.tags = tags_of(&wf.workflow, &scope, &|name| self.hides_in_tag(name), id);
        }
        Arc::new(facts)
    }

    fn hides_in_tag(&self, name: &str) -> bool {
        self.redactor.hides(name)
            || crate::redact::is_sensitive_header(name)
            || (self.never_store.iter()).any(|header| header.eq_ignore_ascii_case(name))
    }

    /// The tags a run of `id` reads from its steps.
    fn late_tags(&self, id: &str, options: &CallOptions) -> Option<Arc<LateTags>> {
        let plan = options.plan.as_ref().or_else(|| self.plans.get(id))?;
        let workflow = &plan.workflow(id)?.workflow;
        LateTags::of(workflow, &|name| self.hides_in_tag(name)).map(Arc::new)
    }

    /// Keeps the tags whose steps ended by now, so the run is found by them while it still works.
    /// Not inside a `transaction` block, which may be undone. A failed write is only logged: a
    /// tag never fails a run, and its history gets it at the end.
    async fn keep_late_tags(&self, wf_id: &str, scope: &Scope, options: &CallOptions) {
        let Some(late) = &options.late_tags else {
            return;
        };
        if options.transaction.is_some() {
            return;
        }
        let tags = late.read(scope, wf_id);
        if tags.is_empty() {
            return;
        }
        if let (Some(journal), Some(fence)) = (&self.journal, &options.fence)
            && let Err(err) = journal.tag_run(&fence.run_id, &tags).await
        {
            let id = &fence.run_id;
            self.log
                .error(&format!("the tags of run {id} were not kept: {err}"));
        }
    }

    /// The facts of a run that goes on: its own, with its tags when nothing read them yet, as of a
    /// child run, which another run made.
    fn facts_again(&self, run: &RunRecord, plan: Option<&Arc<RunPlan>>) -> RunFacts {
        let mut facts = run.facts.clone();
        if facts.tags.keys().all(|name| name == BATCH_TAG) {
            let options = CallOptions {
                auth: run.auth.clone(),
                plan: plan.cloned(),
                ..CallOptions::default()
            };
            let read = self.facts_of(&run.workflow_id, &run.input, &options);
            facts.tags.extend(read.tags.clone());
        }
        facts
    }

    fn request_scope(&self, request: Value, options: &CallOptions) -> Scope {
        let mut scope = Scope::new();
        scope.set("request", request);
        let env_obj: Map<String, Value> = self
            .env
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        scope.set("env", Value::Object(env_obj));
        // No principal (an `auth: optional` route called anonymously): `${auth}` is null and
        // each of its fields reads as null, so `${auth.subject} == null` tells the two apart.
        let principal = options
            .auth
            .as_ref()
            .map_or(Value::Null, Principal::to_json);
        scope.set("auth", principal);
        scope.clear_root("prev");
        scope
    }

    async fn execute_workflow_body(
        &self,
        wf: &LoadedWorkflow,
        mut scope: Scope,
        options: &CallOptions,
    ) -> Result<Value, BlokError> {
        let mut undos = Vec::new();
        let ran = self
            .run_entries(&wf.id, &wf.workflow.steps, &mut scope, &mut undos, options)
            .await
            .and_then(|()| cancel::asked(options))
            .and_then(|()| cancel::still_undoes(options));
        // A sub-workflow hands its undos to its caller, which decides (ADR 0035); a suspension
        // or a lost lease replays it, undos included.
        match (ran, &options.sub_undos) {
            (Err(err), Some(sink)) if !err.stops_run() => {
                sink.give(&wf.id, undos, options);
                return Err(err);
            }
            (Err(err), _) => return Err(self.end_failed(&wf.id, undos, err, options).await),
            (Ok(()), Some(sink)) => sink.give(&wf.id, undos, options),
            (Ok(()), None) => {}
        }

        if resumed_unkept(options) && answer_lost(&wf.workflow, &scope) {
            // Only its caller, which a crash took, was to have this answer.
            let lost = never_stored(&Value::Null);
            self.record_run_finish(options, RunStatus::Completed, Some(&lost), None)
                .await
                .map_err(|err| self.still_running(options, err))?;
            return Ok(lost);
        }

        // Headers, cookies, page and redirect for the http answer; a parent workflow gets the
        // bare result.
        let http = match (&wf.workflow.response, &options.parent) {
            (Some(response), None) => Some(crate::response::answer(response, &scope, &wf.id)?),
            _ => None,
        };
        let output = if let Some(result_tpl) = &wf.workflow.result {
            let nulls = wf.workflow.response.as_ref();
            let nulls = http.is_some() && nulls.is_some_and(|r| r.absent_as_null);
            let render = if nulls {
                render_with_nulls
            } else {
                render_json
            };
            match render(result_tpl, &scope, &wf.id)? {
                Lookup::Present(mut v) => {
                    normalize_json_in_place(&mut v);
                    v
                }
                Lookup::Absent => Value::Null,
            }
        } else {
            scope.into_root("prev").unwrap_or(Value::Null)
        };
        let output = match http {
            Some(http) => crate::response::envelope(http, output),
            None => output,
        };
        self.record_run_finish(options, RunStatus::Completed, Some(&output), None)
            .await
            .map_err(|err| self.still_running(options, err))?;
        Ok(output)
    }

    /// Ends a run whose steps failed: undone and failed, or released for a retry. The error says
    /// which, so a caller never starts again a run that will still finish.
    async fn end_failed(
        &self,
        wf_id: &str,
        mut undos: Vec<UndoRecord>,
        err: BlokError,
        options: &CallOptions,
    ) -> BlokError {
        let err = if err.code == CODE_WORKFLOW_SUSPENDED && options.only_try {
            cannot_wait(wf_id)
        } else {
            as_told(options, err)
        };
        if err.code == CODE_WORKFLOW_SUSPENDED {
            return match self.suspend_run(options, &err).await {
                Ok(()) => err,
                Err(stored) => stored,
            };
        }
        if err.stops_run() {
            return self.still_running(options, err);
        }
        let err = match Box::pin(self.out_of_time(options, err)).await {
            Ok(err) => err,
            Err(stored) => return self.still_running(options, stored),
        };
        match self.retry_later(options, &err).await {
            Ok(false) => {}
            Ok(true) => return self.still_running(options, err),
            Err(stored) => return self.still_running(options, stored),
        }
        if (err.cancels_run() || err.times_run_out())
            && let Err(stored) = self.stop_children(options, &err, &mut undos).await
        {
            return self.still_running(options, stored);
        }
        let had_undos = !undos.is_empty();
        if had_undos && let Err(stored) = self.begin_unwind(options, &err).await {
            return self.still_running(options, stored);
        }
        let failed_undo = match self.run_undos(wf_id, undos, &err, options).await {
            Ok(failed) => failed,
            Err(undo) => return self.still_running(options, undo),
        };
        let (status, end) = match failed_undo {
            Some(undo) => (RunStatus::Stuck, stuck_error(&err, &undo)),
            None if err.cancels_run() => (RunStatus::Cancelled, err.clone()),
            None if had_undos => (RunStatus::Compensated, err.clone()),
            None => (RunStatus::Failed, err.clone()),
        };
        match self
            .record_run_finish(options, status, None, Some(&end))
            .await
        {
            Ok(()) => err,
            Err(stored) => self.still_running(options, stored),
        }
    }

    /// Marks the run `unwinding` before its undos run (CLOUD-35), so a crash among them is
    /// resumed by a claim instead of running the failed step again.
    async fn begin_unwind(&self, options: &CallOptions, err: &BlokError) -> Result<(), BlokError> {
        let (Some(journal), Some(fence), None) = (&self.journal, &options.fence, &options.parent)
        else {
            return Ok(());
        };
        journal
            .begin_unwind(fence, &err.to_string(), self.clock.now_ms())
            .await
    }

    /// The error of a durable run that stopped without ending, `run_retrying`: a claim of the run
    /// (or its caller, with `caller_retries`) finishes it later. Any other call keeps `cause`.
    fn still_running(&self, options: &CallOptions, cause: BlokError) -> BlokError {
        let (Some(_), Some(fence), None) = (&self.journal, &options.fence, &options.parent) else {
            return cause;
        };
        let message = format!(
            "Run \"{}\" did not finish yet and will on a later attempt: {}",
            fence.run_id,
            cause.told()
        );
        BlokError::new(
            CODE_RUN_RETRYING,
            message,
            cause.node.clone(),
            cause.category,
        )
        .with_retryable(cause.retryable)
        .with_details(match cause.retry_after_ms() {
            // The caller that retries the run itself (a queue job) waits as long (BLOK-262).
            Some(wait) => {
                json!({ "runId": fence.run_id, "cause": cause.code, "retryAfterMs": wait })
            }
            None => json!({ "runId": fence.run_id, "cause": cause.code }),
        })
    }

    /// Suspends the run until the earliest of its pending waits, which `err` carries: the
    /// errors of parallel branches and `each` items keep the earliest suspension.
    async fn suspend_run(&self, options: &CallOptions, err: &BlokError) -> Result<(), BlokError> {
        let (Some(journal), Some(fence), None) = (&self.journal, &options.fence, &options.parent)
        else {
            return Ok(());
        };
        let details = err.extra.as_ref().and_then(|extra| extra.details.as_ref());
        let detail = |name: &str| details.and_then(|d| d.get(name)).cloned();
        let key = detail("stepKey").and_then(|v| v.as_str().map(ToOwned::to_owned));
        let at = detail("wakeupAtMs").and_then(|v| v.as_u64());
        let (key, now) = (key.as_deref().unwrap_or_default(), self.clock.now_ms());
        let at = timeout::wake_at(options, at);
        journal
            .schedule_wakeup(fence, key, at, now, &suspended_events(err))
            .await
    }

    /// A retryable error with attempts left releases the run instead of failing it: the claim,
    /// or the caller for `caller_retries`, runs it again. The caller still gets the error.
    async fn retry_later(&self, options: &CallOptions, err: &BlokError) -> Result<bool, BlokError> {
        let (Some(journal), Some(fence), None) = (&self.journal, &options.fence, &options.parent)
        else {
            return Ok(false);
        };
        if !self.will_retry(options, err).await? {
            return Ok(false);
        }
        let now = self.clock.now_ms();
        // What the receiver asked to wait (a 429's Retry-After, a spent budget), up to a day.
        let not_before = err
            .retry_after_ms()
            .map(|wait| now.saturating_add(wait.min(MAX_RETRY_AFTER_MS)));
        journal
            .release_run(fence, &err.to_string(), now, not_before)
            .await?;
        Ok(true)
    }

    /// Whether this error will run the durable run again rather than end it: retryable, at the
    /// top of the run, with attempts left (the failing node's contract `retries` + 1, else the
    /// ADR default). A step's `onError` waits for that last attempt: a worker lost to a restart
    /// must not record a failure the retry then cannot undo. A step of a sub-workflow is judged as
    /// one of the run it is part of.
    async fn will_retry(&self, options: &CallOptions, err: &BlokError) -> Result<bool, BlokError> {
        if let Some(once) = &options.one_commit {
            // `run_one_commit` runs it again as a journaled run.
            return Ok(err.retryable && !once.committed());
        }
        let (Some(journal), Some(fence)) = (&self.journal, &options.fence) else {
            return Ok(false);
        };
        if options.only_try {
            // Another try would read a request nothing stored (ADR 0083).
            return Ok(false);
        }
        if !err.retryable {
            return Ok(false);
        }
        let max = match (err.attempts(), options.caller_retries) {
            (Some(max), _) | (None, Some(max)) => u64::from(max),
            (None, None) => self
                .nodes
                .get(&err.node)
                .and_then(|node| node.contract().retries)
                .map_or(RUN_MAX_ATTEMPTS, |retries| u64::from(retries) + 1),
        };
        let run = journal.get_run(&fence.run_id).await?;
        if run.is_some_and(|run| run.lease.attempt < max) {
            return Ok(true);
        }
        // A node or queue that allows a single attempt keeps it, whatever ended it.
        Ok(max > 1 && self.cut_by_stop(err).await)
    }

    /// Tells the engine this process is stopping: a run whose worker dies from now on is handed to
    /// the next replica even on its last attempt (BLOK-308), as the step did nothing wrong. Starts
    /// past the allowance are still bounded, by `next_attempt`.
    pub fn stopping(&self) {
        self.stopping.send_replace(true);
    }

    /// Whether this error is a worker that died because the process is stopping. A platform may
    /// signal every process of a container at once, so the worker's death can come first.
    async fn cut_by_stop(&self, err: &BlokError) -> bool {
        if err.code != blok_domain::error::CODE_WORKER_LOST {
            return false;
        }
        let mut stopping = self.stopping.subscribe();
        tokio::time::timeout(STOP_FOLLOWS, stopping.wait_for(|stop| *stop))
            .await
            .is_ok_and(|seen| seen.is_ok())
    }

    /// Takes the run's fence and attempt from the lease `start_run` returns.
    async fn record_run_start(
        &self,
        wf: &LoadedWorkflow,
        given: &Value,
        options: &mut CallOptions,
    ) -> Result<Option<Value>, BlokError> {
        // A child step runs under its parent's fence; a claimed or resumed run holds one already.
        // A try is no run of the app: nothing resumes it, and it holds nothing.
        if options.parent.is_some() || options.fence.is_some() || options.trial.is_some() {
            return Ok(None);
        }
        let (Some(journal), Some(run_id)) = (&self.journal, &options.run_id) else {
            return Ok(None);
        };
        // A run that can do nothing that must not be lost or repeated runs unjournaled, unless
        // its caller holds it by key or retries it (a queue job).
        let held = options.run_key.is_some() || options.caller_retries.is_some();
        if !held && options.plan.as_ref().is_some_and(|plan| !plan.durable()) {
            return Ok(None);
        }
        let plan_hash = match &options.plan {
            Some(plan) => {
                self.store_plan(journal, plan).await?;
                Some(plan.hash().to_owned())
            }
            None => None,
        };
        let now = self.clock.now_ms();
        let mut held = self.new_lease(now, options.caller_retries.is_none());
        // A run its caller starts again (a queue job, a stream record) is held under a name of
        // this delivery alone: one that stopped without giving the run back (its job's claim
        // lost, a release the journal refused) left the lease live, and under the engine's own
        // name the next delivery here would go on in that generation, where a step that
        // started reads `stepStarts` 1 again (BLOK-267). It is refused like a run another
        // replica holds, and takes the run, as a new generation, once that lease runs out.
        if options.caller_retries.is_some() {
            held.owner = Some(next_worker_id());
        }
        let owner = held.owner.clone();
        let lease = journal
            .start_run(&RunRecord {
                run_id: run_id.clone(),
                workflow_id: wf.id.clone(),
                plan_hash,
                status: RunStatus::Running,
                input: self.stored_input(wf, given),
                auth: options.auth.clone(),
                output: None,
                error: None,
                wakeup_step_key: None,
                wakeup_at_ms: None,
                run_key: options.run_key.clone(),
                parent_run_id: None,
                abandoned: None,
                retry_of: None,
                cancel: None,
                waited_ms: 0,
                created_at_ms: now,
                updated_at_ms: now,
                facts: self.facts_of(&wf.id, given, options).as_ref().clone(),
                // The caller holds the run: if it dies, a worker claims the run once this expires.
                lease: held,
            })
            .await?;
        if lease.owner != owner {
            return Err(BlokError::lease_lost(run_id, "engine"));
        }
        options.fence = Some(Fence {
            run_id: run_id.clone(),
            generation: lease.generation,
        });
        // A run started again (a queue job delivered again after a crash) is its next attempt.
        options.attempt = u32::try_from(lease.attempt).unwrap_or(u32::MAX);
        options.answers_again |= options.run_key.is_some() && options.caller_retries.is_none();
        if let Some(fence) = options.fence.clone() {
            self.read_again(journal, &fence, options).await?;
        }
        self.answer_before(journal, options).await
    }

    /// The answer of a run that completed before and forgot its secrets: starting it again under
    /// its id ends it again with that answer, never with steps that read placeholders. One that
    /// failed is refused, as `resume_run` does.
    async fn answer_before(
        &self,
        journal: &DeferredJournal,
        options: &CallOptions,
    ) -> Result<Option<Value>, BlokError> {
        let Some(fence) = &options.fence else {
            return Ok(None);
        };
        match crate::forget::replay_of(journal, fence).await? {
            Replay::Whole => Ok(None),
            Replay::Answered(output) => {
                self.record_run_finish(options, RunStatus::Completed, Some(&output), None)
                    .await?;
                Ok(Some(output))
            }
            // These keep a failed run's steps (`forget::allowed`): nothing was taken from them.
            Replay::Lost(_) if options.caller_retries.is_some() || options.answers_again => {
                Ok(None)
            }
            Replay::Lost(gone) => {
                let err = values_gone(&fence.run_id, gone);
                self.record_run_finish(options, RunStatus::Failed, None, Some(&err))
                    .await?;
                Err(err)
            }
        }
    }

    /// Writes a plan before the first run that uses it, and again once a day: the write renews
    /// the plan's age, so retention never deletes a plan an engine still starts runs with
    /// (ADR 0029).
    async fn store_plan(
        &self,
        journal: &DeferredJournal,
        plan: &Arc<RunPlan>,
    ) -> Result<(), BlokError> {
        const DAY_MS: u64 = 86_400_000;
        let now = self.clock.now_ms();
        let last = lock_plans(&self.plans_stored_at).get(plan.hash()).copied();
        if last.is_some_and(|at| now < at.saturating_add(DAY_MS)) {
            return Ok(());
        }
        journal
            .put_plan(plan.hash(), plan.root(), plan.json())
            .await?;
        lock_plans(&self.stored_plans).insert(plan.hash().to_owned(), Arc::clone(plan));
        lock_plans(&self.plans_stored_at).insert(plan.hash().to_owned(), now);
        Ok(())
    }

    fn track_run(&self, options: &CallOptions) -> Option<Tracked> {
        match (&self.journal, &options.fence, &options.parent) {
            (Some(journal), Some(fence), None) => Some(journal.track(fence)),
            _ => None,
        }
    }

    /// Appends an event of the run this execution holds; nothing without a journal.
    async fn run_event(
        &self,
        options: &CallOptions,
        step_key: String,
        kind: RunEventKind,
        detail: Option<String>,
    ) -> Result<(), BlokError> {
        let (Some(journal), Some(fence)) = (&self.journal, &options.fence) else {
            return Ok(());
        };
        let event = RunEvent {
            run_id: fence.run_id.clone(),
            generation: fence.generation,
            step_key,
            kind,
            at_ms: self.clock.now_ms(),
            detail,
        };
        match options.transaction.as_ref().and_then(TxBlock::running) {
            Some(block) => {
                block.hold_event(event);
                Ok(())
            }
            None => journal.append_event(&event).await,
        }
    }

    /// Records the run's end; the journal retries it until it lands or the lease is lost.
    async fn record_run_finish(
        &self,
        options: &CallOptions,
        status: RunStatus,
        output: Option<&Value>,
        err: Option<&BlokError>,
    ) -> Result<(), BlokError> {
        if options.parent.is_some() {
            return Ok(());
        }
        let (Some(journal), Some(fence)) = (&self.journal, &options.fence) else {
            return Ok(());
        };
        self.note_end(journal, &fence.run_id, (status, err), options)
            .await;
        let err_msg = err.map(ToString::to_string);
        let unkept = (options.plan.as_ref())
            .is_some_and(|plan| plan.answer_not_stored())
            .then(|| output.filter(|output| !is_never_stored(output)))
            .flatten()
            .map(never_stored);
        journal
            .complete_run(
                fence,
                status,
                unkept.as_ref().or(output),
                err_msg.as_deref(),
                self.clock.now_ms(),
            )
            .await?;
        if let Some(parent) = &options.parent_run {
            self.tell_parent(journal, parent, &fence.run_id, status)
                .await;
        }
        Ok(())
    }

    /// Wakes the parent of a child run that ended (CLOUD-33). A parent that ended or a lost
    /// signal is no error: the parent's safety wake-up reads the child again.
    async fn tell_parent(
        &self,
        journal: &DeferredJournal,
        parent: &str,
        child: &str,
        status: RunStatus,
    ) {
        let target = SignalTarget::Run(parent.to_owned());
        let name = crate::nodes::start::ended_event(child);
        let payload = json!({ "runId": child, "status": status.as_str() });
        let dedupe = format!("ended:{child}");
        let sent = journal
            .signal(&target, &name, &payload, &dedupe, self.clock.now_ms())
            .await;
        match sent {
            Ok(_) => crate::wake::wakeups().wake_runs(),
            Err(err) if err.code == CODE_RUN_NOT_FOUND => {}
            Err(err) => self.log.error(&format!(
                "Run \"{child}\" ended but could not wake its parent \"{parent}\": {err}"
            )),
        }
    }

    fn run_entries<'a>(
        &'a self,
        wf_id: &'a str,
        entries: &'a [Entry],
        scope: &'a mut Scope,
        undos: &'a mut Vec<UndoRecord>,
        options: &'a CallOptions,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), BlokError>> + Send + 'a>> {
        self.run_entries_from(wf_id, (0, entries), scope, undos, options)
    }

    /// Runs `entries`, the first of them at position `first` of its list: a block's position is
    /// part of its steps' keys.
    fn run_entries_from<'a>(
        &'a self,
        wf_id: &'a str,
        (first, entries): (usize, &'a [Entry]),
        scope: &'a mut Scope,
        undos: &'a mut Vec<UndoRecord>,
        options: &'a CallOptions,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<(), BlokError>> + Send + 'a>> {
        Box::pin(async move {
            for (idx, entry) in (first..).zip(entries) {
                match entry {
                    Entry::Conditions { conditions } => {
                        let key = decisions::place_key(options, "c", idx);
                        let nested = child_prefix_options(options, &format!("c{idx}"));
                        self.run_conditions(wf_id, (conditions, &key), scope, undos, nested)
                            .await?;
                    }
                    Entry::Parallel { parallel } => {
                        let nested = child_prefix_options(options, &format!("p{idx}"));
                        self.run_parallel(wf_id, parallel, scope, undos, &nested)
                            .await?;
                    }
                    Entry::Transaction(tx) => {
                        let nested = child_prefix_options(options, &format!("t{idx}"));
                        self.run_transaction(wf_id, &tx.steps, scope, undos, &nested)
                            .await?;
                    }
                    Entry::Fail(fail) => {
                        let key = || decisions::place_key(options, "fail", idx) + decisions::IF;
                        let refuses = match &fail.condition {
                            Some(cond) => self.holds(cond, scope, wf_id, options, key).await?,
                            None => true,
                        };
                        if refuses {
                            return Err(self.refused(fail, scope, wf_id, options)?);
                        }
                        continue;
                    }
                    Entry::Wait(wait) => {
                        let wait_key = wait_key(options, wait, idx);
                        if !self.wait_given(wf_id, &wait_key, wait, scope, options)? {
                            self.run_wait(wf_id, &wait_key, wait, scope, options)
                                .await?;
                        }
                    }
                    Entry::Step(step) => {
                        self.run_step(wf_id, step, scope, undos, options).await?;
                    }
                }
                self.keep_late_tags(wf_id, scope, options).await;
                if let Some(trial) = &options.trial {
                    trial.after(&trial::entry_key(entry, idx, options))?;
                }
            }
            Ok(())
        })
    }

    /// A wait records its target time the first time it is reached; on every replay it passes
    /// once the clock reached that target, and suspends until it otherwise. An `event` wait's
    /// target is its timeout. Outside a durable run a time wait sleeps.
    async fn run_wait(
        &self,
        wf_id: &str,
        wait_key: &str,
        wait: &WaitEntry,
        scope: &mut Scope,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        if options.transaction.is_some() {
            return Err(BlokError::new(
                "transaction_wait",
                "A wait cannot run inside a transaction block: the transaction would stay open.",
                wf_id,
                blok_domain::ErrorCategory::Configuration,
            ));
        }
        let now = self.clock.now_ms();
        let (Some(journal), Some(fence)) = (&self.journal, &options.fence) else {
            if wait.wait.event.is_some() {
                let msg = "An \"event\" wait needs a durable run: a journal and a run id.";
                return Err(BlokError::invalid_input(msg, wf_id));
            }
            let ms = resolve_wait_target(wait, scope, wf_id, now)?.0;
            return self.sleep_in_run(options, ms.unwrap_or_default()).await;
        };
        let took = self.has_wait(wait_key, wait, scope, options).await?;
        let target = self
            .wait_target(wf_id, wait_key, wait, scope, options, now)
            .await?;
        let suspend = |event| {
            // A run that only undoes never waits again: a wait not over yet is where it stops.
            if let Some(error) = options.unwinding.as_deref() {
                return Err(unwound_error(error));
            }
            in_time(options, now)?;
            Err(suspension(&fence.run_id, wait_key, target, wf_id, event))
        };
        let over = target.is_some_and(|at| at <= now);
        let Some(event) = &wait.wait.event else {
            let passes = over || target.is_none();
            return if passes { Ok(()) } else { suspend(None) };
        };
        let done = |scope: &mut Scope, payload: Value, at: u64, timed_out: bool| {
            if let Some(name) = &wait.name {
                let output = json!({ "payload": payload, "at": at, "timedOut": timed_out });
                scope.set(name, output);
            }
            Ok(())
        };
        // A replay after the timeout goes the same way, whatever signal came since.
        let late_key = format!("{wait_key}:timed-out");
        let goes_on = wait.wait.on_timeout == OnTimeout::Continue;
        if goes_on && let Some(late) = journal.get_step(&fence.run_id, &late_key).await? {
            let at = late["at"].as_u64().unwrap_or_default();
            return done(scope, Value::Null, at, true);
        }
        if let Some(signal) = took {
            return done(scope, signal.payload, signal.at_ms, false);
        }
        let event = &render_text(event, scope, wf_id)?;
        if let Some(signal) = journal.take_signal(fence, event, wait_key).await? {
            learn_secrets(&signal.payload);
            return done(scope, signal.payload, signal.at_ms, false);
        }
        if !over || options.unwinding.is_some() {
            return suspend(Some(event));
        }
        if !goes_on {
            return self.ran_out(wait_key, event, wf_id, options).await;
        }
        let at = json!({ "at": now });
        journal.save_step(fence, &late_key, &at).await?;
        done(scope, Value::Null, now, true)
    }

    /// Whether a `wait` that is not over has the values its fields read (`has_input`). One that is over
    /// needs none: a time that is written, a timeout that passed, or the signal it took, returned here.
    async fn has_wait(
        &self,
        wait_key: &str,
        wait: &WaitEntry,
        scope: &Scope,
        options: &CallOptions,
    ) -> Result<Option<Signal>, BlokError> {
        let spec = &wait.wait;
        let time = json!([spec.duration, spec.until, spec.timeout]);
        let lost = |texts: &Value| {
            let resumed = resumed_unkept(options);
            resumed.then(|| first_gone(texts, scope, true)).flatten()
        };
        let (time, name) = (lost(&time), lost(&json!(spec.event)));
        let (Some(journal), Some(fence)) = (&self.journal, &options.fence) else {
            return Ok(None);
        };
        if time.is_none() && name.is_none() {
            return Ok(None);
        }
        let run_id = &fence.run_id;
        let begun = journal.get_step(run_id, wait_key).await?.is_some();
        if name.is_some() {
            let late = format!("{wait_key}:timed-out");
            if journal.get_step(run_id, &late).await?.is_some() {
                return Ok(None);
            }
            let taken = journal.taken_signals(run_id).await?;
            let mine = taken.into_iter().find(|(by, _)| by == wait_key);
            if let Some((_, signal)) = mine {
                learn_secrets(&signal.payload);
                return Ok(Some(signal));
            }
        }
        let lost = name.or(time.filter(|_| !begun));
        if lost.is_some() {
            stopped(options, self.clock.now_ms())?;
            if let Some(error) = options.unwinding.as_deref() {
                return Err(unwound_error(error));
            }
        }
        has_input("Wait", wait_key, lost.as_ref())?;
        Ok(None)
    }

    /// When the wait is over, written in the journal the first time (`None`: only its event ends it).
    /// One the run failed by fails again: a signal that came since does not save it.
    async fn wait_target(
        &self,
        wf_id: &str,
        wait_key: &str,
        wait: &WaitEntry,
        scope: &Scope,
        options: &CallOptions,
        now: u64,
    ) -> Result<Option<u64>, BlokError> {
        let (Some(journal), Some(fence)) = (&self.journal, &options.fence) else {
            return Ok(None);
        };
        if let Some(err) = self.known_failure(wait_key, options).await? {
            return Err(err);
        }
        // A row without `until` was a wait passed by a manual resume before targets existed.
        if let Some(recorded) = journal.get_step(&fence.run_id, wait_key).await? {
            Ok(recorded.get("until").and_then(Value::as_u64))
        } else {
            let target = match &wait.wait.timeout {
                Some(timeout) => parse_duration_ms(&render_text(timeout, scope, wf_id)?)
                    .map(|ms| Some(now.saturating_add(ms)))
                    .map_err(|msg| BlokError::invalid_input(msg, wf_id))?,
                None => resolve_wait_target(wait, scope, wf_id, now)?.1,
            };
            journal
                .save_step(fence, wait_key, &json!({ "until": target }))
                .await?;
            Ok(target)
        }
    }

    async fn run_conditions(
        &self,
        wf_id: &str,
        (branches, key): (&[Branch], &str),
        scope: &mut Scope,
        undos: &mut Vec<UndoRecord>,
        mut options: CallOptions,
    ) -> Result<(), BlokError> {
        for (idx, branch) in branches.iter().enumerate() {
            let steps = match branch {
                Branch::If { condition, steps } => {
                    let key = || format!("{key}.{idx}{}", decisions::IF);
                    let holds = self.holds(condition, scope, wf_id, &options, key);
                    if !holds.await? {
                        continue;
                    }
                    steps
                }
                Branch::Else { steps } => steps,
            };
            options.branch = Some(match &options.branch {
                Some(outer) => format!("{outer}.{idx}").into(),
                None => idx.to_string().into(),
            });
            return self.run_entries(wf_id, steps, scope, undos, &options).await;
        }
        Ok(())
    }

    async fn run_parallel(
        &self,
        wf_id: &str,
        parallel: &[Entry],
        scope: &mut Scope,
        undos: &mut Vec<UndoRecord>,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        let own_keys = options.plan.as_ref().is_some_and(|p| p.branch_keys());
        // Every branch runs to completion so any finished work can still be undone on failure.
        let futures = parallel.iter().enumerate().map(|(idx, one)| {
            let mut branch_scope = scope.child();
            async move {
                let mut branch_undos = Vec::new();
                // A wait has its branch's position in its key, and so has a block, so two of them
                // side by side never share one (BLOK-461).
                let positioned = own_keys || matches!(one, Entry::Wait(_) | Entry::Fail(_));
                let entry = (if positioned { idx } else { 0 }, std::slice::from_ref(one));
                let res = self
                    .run_entries_from(wf_id, entry, &mut branch_scope, &mut branch_undos, options)
                    .await;
                (branch_scope, branch_undos, res)
            }
        });

        let outcomes = join_all(futures).await;
        let mut first_error: Option<BlokError> = None;
        for (branch_scope, branch_undos, res) in outcomes {
            undos.extend(branch_undos);
            scope.adopt_new(branch_scope);
            if let Err(err) = res {
                first_error = Some(reported(first_error, err));
            }
        }
        scope.clear_root("prev");
        if let Some(err) = first_error {
            return Err(err);
        }
        Ok(())
    }

    /// A failed step's `onError` entries; its failure is final.
    async fn run_on_error(
        &self,
        wf_id: &str,
        step: &Step,
        error: Value,
        scope: &Scope,
        undos: &mut Vec<UndoRecord>,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        let Some(on_error) = &step.on_error else {
            return Ok(());
        };
        let mut err_scope = scope.child();
        err_scope.set("error", error);
        let mut options = options.clone();
        options.inside = Some(format!("{}.", step.name).into());
        self.run_entries(wf_id, on_error, &mut err_scope, undos, &options)
            .await
    }

    /// What a step's failure does: nothing yet when the run stops (suspended, lease lost) or will
    /// retry it (`will_retry`), else its `onError`, and then the run fails with it, unless its
    /// `catch` takes it. Either is journaled first, so a run that stops after it never tries again
    /// a step the entries after it already know as failed (BLOK-752).
    async fn step_failed(
        &self,
        wf_id: &str,
        step: &Step,
        err: BlokError,
        scope: &mut Scope,
        undos: &mut Vec<UndoRecord>,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        let err = cancel::or_stopped(options, out_of_step_retries(step, options, err));
        let run_ends = err.stops_run() || err.cancels_run() || err.times_run_out();
        if run_ends || self.will_retry(options, &err).await? {
            return Err(err);
        }
        // An unwinding run goes nowhere: it only finds what to undo.
        let caught = step
            .catch
            .as_ref()
            .filter(|c| !c.items && c.takes(&err.code) && options.unwinding.is_none())
            .filter(|_| !err.lost_a_value());
        let key = undo_key(options, &step.name);
        let Some(catch) = caught else {
            self.keep_failure(&key, &err, options).await?;
            return self
                .after_failure(wf_id, step, err, scope, undos, options)
                .await;
        };
        if let Some(failed) = &options.failed_step {
            failed.set(key);
        }
        let error = error_as_scope_value(&err);
        if let (Some(journal), Some(fence)) = (&self.journal, &options.fence) {
            journal
                .save_step(fence, &caught_key(options, step), &stored_error(&err))
                .await?;
        }
        self.go_on(wf_id, step, &catch.name, error, scope, undos, options)
            .await?;
        if let Some(failed) = &options.failed_step {
            failed.clear();
        }
        Ok(())
    }

    /// Whether the run stops at `err` without ending by it, or is tried again.
    async fn goes_on_later(
        &self,
        options: &CallOptions,
        err: &BlokError,
    ) -> Result<bool, BlokError> {
        let stops = err.stops_run() || err.cancels_run() || err.times_run_out();
        Ok(stops || self.will_retry(options, err).await?)
    }

    /// Goes on after a step whose `catch` took `error`, read as `name` from here.
    #[allow(clippy::too_many_arguments)]
    async fn go_on(
        &self,
        wf_id: &str,
        step: &Step,
        name: &str,
        error: Value,
        scope: &mut Scope,
        undos: &mut Vec<UndoRecord>,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        // An `onError` that is not over yet needs its text as any other entry does.
        let error = caught_again(error);
        self.run_on_error(wf_id, step, error.clone(), scope, undos, options)
            .await?;
        if step.deadline.is_some() {
            self.close_step_deadline(options, undo_key(options, &step.name))
                .await?;
        }
        scope.skip(&step.name);
        scope.set(name, error);
        Ok(())
    }

    /// The error an earlier attempt of the run took from this step by its `catch`.
    async fn caught_before(
        &self,
        step: &Step,
        options: &CallOptions,
    ) -> Result<Option<Value>, BlokError> {
        let (Some(_), Some(journal), Some(fence)) = (&step.catch, &self.journal, &options.fence)
        else {
            return Ok(None);
        };
        journal.done_step(fence, &caught_key(options, step)).await
    }

    /// Only a stored plan can name a node that is gone: loaded workflows are checked at build.
    fn known_step(&self, wf_id: &str, step: &Step, options: &CallOptions) -> Result<(), BlokError> {
        if !self.nodes.contains_key(&step.node) && !self.is_workflow(&step.node, options) {
            return Err(BlokError::new(
                "plan_node_missing",
                format!(
                    "Step \"{}\" uses \"{}\", which is not loaded.",
                    step.name, step.node
                ),
                wf_id,
                blok_domain::ErrorCategory::Configuration,
            ));
        }
        Ok(())
    }

    async fn run_step(
        &self,
        wf_id: &str,
        step: &Step,
        scope: &mut Scope,
        undos: &mut Vec<UndoRecord>,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        if !self.step_runs(step, scope, wf_id, options).await? {
            skip_step(step, scope);
            return Ok(());
        }
        if self.take_given(wf_id, step, scope, options) {
            return Ok(());
        }
        self.known_step(wf_id, step, options)?;
        if let Some(catch) = step.catch.as_ref().filter(|catch| !catch.items)
            && let Some(error) = self.caught_before(step, options).await?
        {
            return self
                .go_on(wf_id, step, &catch.name, error, scope, undos, options)
                .await;
        }
        let key = undo_key(options, &step.name);
        if let Some(err) = self.known_failure(&key, options).await? {
            return self
                .failed_before(wf_id, step, err, scope, undos, options)
                .await;
        }
        let deadline = self.open_step_deadline(wf_id, step, options).await?;
        // A sub-workflow step takes on the undos of the steps its workflow finished (ADR 0035).
        let sink = SubUndos::default();
        let exec_res = if let Some(each_expr) = &step.each {
            self.run_step_each(wf_id, step, each_expr, scope, options, &sink)
                .await
        } else {
            self.invoke_step_once(wf_id, step, None, scope, options, &sink)
                .await
                .map(|output| (output, Vec::new()))
        };
        undos.extend(sink.take());

        let (output, refused) = match exec_res {
            Ok(ended) => ended,
            // What it read the first time is gone: whatever still needs it says so.
            Err(err) if self.gives_up_reading(step, &err, options).await? => {
                let why = format!("could not be read again: \"{}\" at {}", err.code, err.node);
                (read_no_more(&why), Vec::new())
            }
            Err(err) => {
                return self
                    .step_failed(wf_id, step, err, scope, undos, options)
                    .await;
            }
        };
        if let Some(key) = deadline {
            self.close_step_deadline(options, key).await?;
        }

        self.keep_undo(step, &output, options).await?;
        set_output(step, scope, output, refused);
        if let Some(undo_steps) = trial::to_undo(step, options) {
            undos.push(UndoRecord {
                step_name: step.name.clone(),
                steps: undo_steps.clone(),
                scope: scope.child(),
                call: None,
            });
        }
        scope.alias("prev", &step.name);
        Ok(())
    }

    /// Whether a step runs: it is not turned off, and its `if` holds.
    async fn step_runs(
        &self,
        step: &Step,
        scope: &Scope,
        wf_id: &str,
        options: &CallOptions,
    ) -> Result<bool, BlokError> {
        let key = || undo_key(options, &step.name) + decisions::IF;
        match &step.condition {
            _ if step.off => Ok(false),
            Some(cond) => self.holds(cond, scope, wf_id, options, key).await,
            None => Ok(true),
        }
    }

    /// Whether `err` is of a step that could not read again what it had read in this run, and that
    /// is not tried any more.
    async fn gives_up_reading(
        &self,
        step: &Step,
        err: &BlokError,
        options: &CallOptions,
    ) -> Result<bool, BlokError> {
        if !err.is_reread() {
            return Ok(false);
        }
        let err = out_of_step_retries(step, options, err.clone());
        Ok(!self.will_retry(options, &err).await?)
    }

    /// Keeps what the `undo` of a finished step reads of it.
    async fn keep_undo(
        &self,
        step: &Step,
        output: &Value,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        let (Some(_), Some(journal), Some(fence)) = (&step.undo, &self.journal, &options.fence)
        else {
            return Ok(());
        };
        let plan = options.plan.as_ref();
        let unkept = (holds_back(step, options)
            || plan.is_some_and(|plan| plan.holds_answer_of(&step.node)))
        .then(|| never_stored(output));
        let payload = unkept.as_ref().unwrap_or(output);
        let key = undo_key(options, &step.name);
        match options.transaction.as_ref().and_then(TxBlock::running) {
            Some(block) => {
                block.hold_undo(&key, payload);
                Ok(())
            }
            None => journal.record_undo(fence, &key, payload).await,
        }
    }

    /// Records when a step with a `deadline` is due (CLOUD-34); its journal key, if any.
    async fn open_step_deadline(
        &self,
        wf_id: &str,
        step: &Step,
        options: &CallOptions,
    ) -> Result<Option<String>, BlokError> {
        let (Some(raw), Some(journal), Some(fence)) =
            (&step.deadline, &self.journal, &options.fence)
        else {
            return Ok(None);
        };
        let ms = parse_duration_ms(raw).map_err(|msg| BlokError::invalid_input(msg, wf_id))?;
        let key = undo_key(options, &step.name);
        let due = self.clock.now_ms().saturating_add(ms);
        journal.open_deadline(fence, &key, due).await?;
        Ok(Some(key))
    }

    /// Clears a finished step's deadline; one that already alerted records `deadline_resolved`.
    async fn close_step_deadline(
        &self,
        options: &CallOptions,
        key: String,
    ) -> Result<(), BlokError> {
        let (Some(journal), Some(fence)) = (&self.journal, &options.fence) else {
            return Ok(());
        };
        if journal.close_deadline(fence, &key).await? {
            self.run_event(options, key, RunEventKind::DeadlineResolved, None)
                .await?;
        }
        Ok(())
    }

    /// The outputs of a step's items, and the errors its `catch` took item by item.
    async fn run_step_each(
        &self,
        wf_id: &str,
        step: &Step,
        each_expr: &str,
        scope: &Scope,
        options: &CallOptions,
        sink: &SubUndos,
    ) -> Result<(Value, Vec<Value>), BlokError> {
        let list = self.items(step, each_expr, scope, wf_id, options).await?;
        if let Some(until) = &step.until {
            return self
                .run_step_until(wf_id, step, (list, until), scope, options, sink)
                .await
                .map(|output| (output, Vec::new()));
        }

        let limit = step.concurrency.unwrap_or(1).max(1);
        let semaphore = Arc::new(Semaphore::new(limit));
        let failed = Arc::new(AtomicBool::new(false));
        let events = &OnceCell::new();

        let tasks = list.into_iter().enumerate().map(|(idx, item)| {
            let sem = Arc::clone(&semaphore);
            let fail_flag = Arc::clone(&failed);
            let mut inside = scope.child();
            inside.set("item", item);
            async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return Ok(None);
                };
                // One that began before a crash goes on, as it would have beside the failed one.
                if fail_flag.load(Ordering::SeqCst)
                    && !self.item_began((step, idx), options, events).await?
                {
                    return Ok(None);
                }
                let done = self
                    .run_item(wf_id, step, idx, &inside, options, sink)
                    .await;
                if done.as_ref().is_err_and(|(_, stops)| *stops) {
                    fail_flag.store(true, Ordering::SeqCst);
                }
                done.map(Some).map_err(|(err, _)| err)
            }
        });

        let outcomes = join_all(tasks).await;
        let (mut results, mut refused) = (Vec::with_capacity(outcomes.len()), Vec::new());
        let mut error = None;
        for outcome in outcomes {
            match outcome {
                Ok(Some(ItemEnd::Done(val))) => results.push(val),
                Ok(Some(ItemEnd::Refused(why))) => {
                    results.push(Value::Null);
                    refused.push(why);
                }
                Ok(None) => {}
                Err(err) => error = Some(reported(error, err)),
            }
        }
        match error {
            Some(err) => Err(err),
            None => Ok((Value::Array(results), refused)),
        }
    }

    /// One item of an `each` step. Its error says whether the items not started yet stay so: a
    /// suspended item lets them start, and so does one a `catch` with `items` waits to try again.
    async fn run_item(
        &self,
        wf_id: &str,
        step: &Step,
        idx: usize,
        inside: &Scope,
        options: &CallOptions,
        sink: &SubUndos,
    ) -> Result<ItemEnd, (BlokError, bool)> {
        let ends_all = |err| (err, true);
        let of_items = step.catch.as_ref().filter(|catch| catch.items);
        let item = undo_key(options, &format!("{}[{idx}]", step.name));
        let known = self.known_item_failure(step, &item, options).await;
        if let Some(err) = known.map_err(ends_all)? {
            let undos = self.undos_of_item(wf_id, (step, idx), inside, options, sink);
            undos.await.map_err(ends_all)?;
            return Err((err, true));
        }
        let key = format!("{item}~caught");
        let journal = self.journal.as_ref().zip(options.fence.as_ref());
        if let (Some(_), Some((journal, fence))) = (of_items, journal)
            && let Some(error) = journal.done_step(fence, &key).await.map_err(ends_all)?
        {
            return Ok(ItemEnd::Refused(error));
        }
        let ran = self
            .invoke_step_once(wf_id, step, Some(idx), inside, options, sink)
            .await;
        let err = match ran {
            Ok(output) => return Ok(ItemEnd::Done(output)),
            Err(err) => err,
        };
        let suspended = err.code == CODE_WORKFLOW_SUSPENDED;
        let ends = err.stops_run() || err.cancels_run() || err.times_run_out();
        let lost = err.is_reread() || err.lost_a_value();
        if of_items.is_none() || ends || lost || options.unwinding.is_some() {
            let kept = self.keep_item_failure(step, &item, &err, options).await;
            kept.map_err(ends_all)?;
            return Err((err, !suspended));
        }
        let err = out_of_step_retries(step, options, err);
        if self.will_retry(options, &err).await.map_err(ends_all)? {
            return Err((err, false));
        }
        if !of_items.is_some_and(|catch| catch.takes(&err.code)) {
            let kept = self.keep_item_failure(step, &item, &err, options).await;
            kept.map_err(ends_all)?;
            return Err((err, true));
        }
        let indexed = |mut error: Value| {
            error["index"] = json!(idx);
            error
        };
        let error = indexed(error_as_scope_value(&err));
        if let Some((journal, fence)) = journal {
            let kept = indexed(stored_error(&err));
            let saved = journal.save_step(fence, &key, &kept).await;
            saved.map_err(ends_all)?;
        }
        Ok(ItemEnd::Refused(error))
    }

    /// A loop: one item after the other, until the condition holds after one of them. An item that
    /// suspends the run stops here, so the next never starts before it ended. An item reads what the
    /// one before it answered under the step's own name, null for the first.
    async fn run_step_until(
        &self,
        wf_id: &str,
        step: &Step,
        (list, until): (Vec<Value>, &str),
        scope: &Scope,
        options: &CallOptions,
        sink: &SubUndos,
    ) -> Result<Value, BlokError> {
        let mut results = Vec::new();
        for (idx, item) in list.into_iter().enumerate() {
            let mut inside = scope.child();
            inside.set("item", item);
            inside.set(&step.name, results.last().cloned().unwrap_or_default());
            let output = self
                .invoke_step_once(wf_id, step, Some(idx), &inside, options, sink)
                .await?;
            inside.set(&step.name, output.clone());
            results.push(output);
            let of_item = undo_key(options, &format!("{}[{idx}]", step.name));
            let key = || of_item + decisions::UNTIL;
            if self.holds(until, &inside, wf_id, options, key).await? {
                break;
            }
        }
        Ok(Value::Array(results))
    }

    async fn invoke_step_once(
        &self,
        wf_id: &str,
        step: &Step,
        each_idx: Option<usize>,
        scope: &Scope,
        parent_options: &CallOptions,
        sink: &SubUndos,
    ) -> Result<Value, BlokError> {
        let (rendered, sealed, lost) = filled(step, scope, wf_id, parent_options)?;
        let is_subworkflow = self.is_workflow(&step.node, parent_options);
        let payload = if !is_subworkflow {
            rendered
        } else if let Some(gone) = lost {
            // Its steps that ended need none of it, and any other fails for want of it.
            called_request(gone, scope)
        } else {
            called_request(rendered, scope)
        };

        let step_key = match each_idx {
            Some(i) => format!("{}[{i}]", step.name),
            None => step.name.clone(),
        };
        let path = undo_key(parent_options, &step_key);
        let at = (step_key.as_str(), path.as_str());
        if let Some(output) = self.instead(wf_id, step, at, &payload, parent_options)? {
            return Ok(output);
        }
        let step_key_prefix = if is_subworkflow {
            Some(path)
        } else {
            parent_options.step_key_prefix.clone()
        };
        let of_item = |k: &String| each_idx.map_or_else(|| k.clone(), |i| format!("{k}[{i}]"));

        let child_opts = CallOptions {
            parent: Some(wf_id.to_owned()),
            key: Some(step_key),
            run_id: parent_options.run_id.clone(),
            step_key_prefix,
            idempotency_key: parent_options.idempotency_key.as_ref().map(of_item),
            runtime_kind: parent_options.runtime_kind.clone(),
            connect: step.connect.clone(),
            sealed,
            auth: parent_options.auth.clone(),
            plan: parent_options.plan.clone(),
            fence: parent_options.fence.clone(),
            caller_retries: parent_options.caller_retries,
            transaction: parent_options.transaction.clone(),
            attempt: parent_options.attempt,
            output: step.output.clone(),
            within: parent_options.within.clone(),
            branch: parent_options.branch.clone(),
            sub_undos: is_subworkflow.then(|| sink.clone()),
            depth: parent_options.depth,
            now_ms: parent_options.now_ms,
            unwinding: parent_options.unwinding.clone(),
            cancel_seen: parent_options.cancel_seen.clone(),
            failed_step: parent_options.failed_step.clone(),
            ends: parent_options.ends.clone(),
            one_commit: parent_options.one_commit.clone(),
            as_step: parent_options.trial.is_some(),
            trial: parent_options.trial.clone(),
            stream: Self::step_stream(wf_id, step, scope, parent_options)?,
            ..unkept_options(step, scope, parent_options)
        };
        self.plain_in_time(parent_options)?;
        let private = child_opts.never_store;
        let called = self.call_with_options(&step.node, payload, child_opts);
        let output = (called.await).map_err(|e| if private { e.into_private() } else { e })?;
        match &step.output {
            Some(schema) if is_subworkflow => as_declared(schema, output, step, parent_options),
            _ => Ok(output),
        }
    }

    /// Where a step's pieces go, when it has a `stream` and its caller listens. The first such step
    /// of the run's own workflow settles how the answer begins: its status, headers and cookies.
    fn step_stream(
        wf_id: &str,
        step: &Step,
        scope: &Scope,
        options: &CallOptions,
    ) -> Result<Option<StreamOut>, BlokError> {
        let (Some(stream), Some(out)) = (&step.stream, &options.stream) else {
            return Ok(None);
        };
        if options.parent.is_none() && !out.opened() {
            let wf = options.plan.as_ref().and_then(|plan| plan.workflow(wf_id));
            if let Some(response) = wf.and_then(|wf| wf.workflow.response.as_ref()) {
                out.open(crate::response::answer(response, scope, wf_id)?);
            }
        }
        Ok(Some(out.through(stream, scope, wf_id)))
    }

    /// Undoes finished steps, newest first, recording each undo's start and end. Only a lost
    /// lease ends it early: the run's new holder unwinds it. An undo that fails is recorded and
    /// the rest still run; the first one is returned, which leaves the run `stuck` (CLOUD-35).
    async fn run_undos(
        &self,
        wf_id: &str,
        undos: Vec<UndoRecord>,
        cause: &BlokError,
        options: &CallOptions,
    ) -> Result<Option<String>, BlokError> {
        let err_val = error_as_scope_value(cause);
        let mut first_failed = None;
        let mut by_hand = Vec::new();
        for record in undos.into_iter().rev() {
            let (wf_id, options) = match &record.call {
                Some((id, call)) => (id.as_str(), call),
                None => (wf_id, options),
            };
            let key = match &options.step_key_prefix {
                Some(prefix) => format!("{prefix}:{}", record.step_name),
                None => record.step_name.clone(),
            };
            self.run_event(options, key.clone(), RunEventKind::UndoStarted, None)
                .await?;
            let mut inside = record.scope;
            inside.set("error", err_val.clone());
            // Under the sub-workflow's own prefix, so a workflow called twice, or a parent and
            // a child step of the same name, never share an undo's journal keys.
            let mut undo_opts =
                child_prefix_options(options, &format!("undo:{}", record.step_name));
            // Undo steps run for real, also when a claim resumes an unwinding.
            undo_opts.unwinding = None;
            undo_opts.cancel_seen = None;
            undo_opts.ends = None;
            undo_opts.late_tags = None;
            let mut ignored = Vec::new();
            let undone = self
                .run_entries(wf_id, &record.steps, &mut inside, &mut ignored, &undo_opts)
                .await;
            let (kind, detail) = match undone {
                Ok(()) => (RunEventKind::UndoFinished, None),
                Err(err) if err.stops_run() => return Err(err),
                Err(err) => {
                    self.log.error(&format!(
                        "{wf_id}: a step could not be undone after \"{}\".",
                        cause.code
                    ));
                    if err.lost_a_value() {
                        by_hand.push(format!("\"{key}\""));
                    } else {
                        let failed = || format!("undo of \"{key}\" failed: {err}");
                        first_failed.get_or_insert_with(failed);
                    }
                    (RunEventKind::UndoFailed, Some(err.code))
                }
            };
            self.run_event(options, key, kind, detail).await?;
        }
        if by_hand.is_empty() {
            return Ok(first_failed);
        }
        let steps = by_hand.join(", ");
        let left = format!(
            "not undone: {steps}. Their \"undo\" needs what a step with \"neverStore\" returned, and that is gone. Undo them by hand, then abandon the run; a new run would do them once more"
        );
        Ok(Some(match first_failed {
            Some(failed) => format!("{left}; {failed}"),
            None => left,
        }))
    }

    /// A `transaction` block as one database transaction (ADR 0027): its steps' SQL and journal
    /// writes commit together when it ends, or roll back together when a step fails. A block
    /// inside a block joins it; without a database there is nothing to hold together.
    async fn run_transaction(
        &self,
        wf_id: &str,
        steps: &[Entry],
        scope: &mut Scope,
        undos: &mut Vec<UndoRecord>,
        options: &CallOptions,
    ) -> Result<(), BlokError> {
        let Some(gateway) = self.sql.as_ref().filter(|_| options.transaction.is_none()) else {
            return self.run_entries(wf_id, steps, scope, undos, options).await;
        };
        let prefix = options.step_key_prefix.as_deref().unwrap_or_default();
        let marker = format!("{prefix}:{COMMITTED}");
        let mut inner = options.clone();
        if self.block_committed(options, &marker).await? {
            inner.transaction = Some(TxBlock::replay());
            return self.run_entries(wf_id, steps, scope, undos, &inner).await;
        }
        // An unwinding run (CLOUD-35) starts nothing new: its undos are all that is left.
        if let Some(stopped) = &options.unwinding {
            return Err(unwound_error(stopped));
        }
        if let Some(err) = self.known_failure(prefix, options).await? {
            return Err(err);
        }
        let tx = gateway.begin().await?;
        let block = TxBlock::open(Arc::clone(&tx));
        inner.transaction = Some(block.clone());
        let before = undos.len();
        let ran = self.run_entries(wf_id, steps, scope, undos, &inner).await;
        let held = block
            .running()
            .map(|open| open.take(marker))
            .unwrap_or_default();
        let ended = match ran {
            Ok(()) => self.commit_block(&tx, options, &held).await,
            Err(err) => Err(err),
        };
        let Err(err) = ended else {
            block.land();
            return Ok(());
        };
        if let Err(e) = tx.rollback().await {
            self.log.error(&format!(
                "{wf_id}: transaction rollback failed: {}",
                e.message
            ));
        }
        // Nothing the block did is left to undo; its events still tell what happened.
        undos.truncate(before);
        self.append_events(&held.events).await;
        self.keep_if_final(prefix, &err, options).await?;
        Err(err)
    }

    /// Whether the block committed before a crash, by its marker. If not, the run's deferred
    /// results are written first, so the block never commits before the inputs it used.
    async fn block_committed(
        &self,
        options: &CallOptions,
        marker: &str,
    ) -> Result<bool, BlokError> {
        let (Some(journal), Some(fence)) = (&self.journal, &options.fence) else {
            return Ok(false);
        };
        // A journal outside the transaction does not fence the block's commit, so the marker is
        // always read there: a worker that lost the run must not write the block again.
        let stored = if self.journal_in_tx {
            journal.done_step(fence, marker).await?
        } else {
            journal.get_step(&fence.run_id, marker).await?
        };
        if stored.is_some() {
            return Ok(true);
        }
        journal.save_steps(fence, &[]).await?;
        Ok(false)
    }

    /// Commits the block with its journal writes. A commit whose answer was lost counts as done
    /// when its marker landed.
    async fn commit_block(
        &self,
        tx: &Arc<dyn SqlTransaction>,
        options: &CallOptions,
        held: &BlockJournal,
    ) -> Result<(), BlokError> {
        let (Some(journal), Some(fence)) = (&self.journal, &options.fence) else {
            return match &options.one_commit {
                Some(once) => once.commit(tx).await,
                None => tx.commit(None).await,
            };
        };
        if !self.journal_in_tx {
            // Another store keeps the journal: it hears of the block once the block committed.
            tx.commit(None).await?;
            return write_block(journal, fence, held).await;
        }
        journal.note_held(&fence.run_id, held);
        let Err(err) = tx.commit(Some((fence, held))).await else {
            return Ok(());
        };
        if err.code != CODE_LEASE_LOST
            && let Ok(Some(_)) = journal.get_step(&fence.run_id, &held.marker.0).await
        {
            return Ok(());
        }
        Err(err)
    }

    /// The events of a block that rolled back, so the run's history still shows its steps.
    async fn append_events(&self, events: &[RunEvent]) {
        let Some(journal) = &self.journal else {
            return;
        };
        for event in events {
            if let Err(err) = journal.append_event(event).await {
                self.log.error(&format!(
                    "journal append_event({}) failed: {}",
                    event.run_id, err.message
                ));
            }
        }
    }
}

/// A committed block's journal writes, for a journal kept in another store than the database.
async fn write_block(
    journal: &DeferredJournal,
    fence: &Fence,
    held: &BlockJournal,
) -> Result<(), BlokError> {
    let mut steps = held.steps.clone();
    steps.push(held.marker.clone());
    journal.save_steps(fence, &steps).await?;
    for (key, payload) in &held.undos {
        journal.record_undo(fence, key, payload).await?;
    }
    for event in &held.events {
        journal.append_event(event).await?;
    }
    Ok(())
}

/// The request a workflow called as a step gets: the step's inputs as its body, and the address
/// of the route's caller, which only the host can say.
fn called_request(inputs: Value, scope: &Scope) -> Value {
    let mut request = Map::from_iter([("body".to_owned(), inputs)]);
    if let Some(ip) = scope.get_root("request").and_then(|r| r.get("ip")) {
        request.insert("ip".to_owned(), ip.clone());
    }
    Value::Object(request)
}

/// A wait's journal key: its name, or its position among `options`' entries.
fn wait_key(options: &CallOptions, wait: &WaitEntry, idx: usize) -> String {
    let own = wait.name.clone().unwrap_or_else(|| format!("__wait:{idx}"));
    match &options.step_key_prefix {
        Some(prefix) => format!("{prefix}:{own}"),
        None => own,
    }
}

/// The suspension of wait `key` until `at`, or until signal `event`; the run's top level
/// schedules its wake-up.
pub(crate) fn suspension(
    run_id: &str,
    key: &str,
    at: Option<u64>,
    wf_id: &str,
    event: Option<&str>,
) -> BlokError {
    let mut err = BlokError::suspended(run_id, at, wf_id);
    if let Some(Value::Object(details)) = err.extra.as_mut().and_then(|x| x.details.as_mut()) {
        details.insert("stepKey".to_owned(), json!(key));
        details.insert(
            "events".to_owned(),
            json!(event.into_iter().collect::<Vec<_>>()),
        );
    }
    err
}

/// An `event` wait whose timeout passed: not retryable, a replay would time out again.
fn wait_timeout(event: &str, wf_id: &str) -> BlokError {
    BlokError::new(
        CODE_WAIT_TIMEOUT,
        format!("No \"{event}\" signal came before the wait's timeout."),
        wf_id,
        ErrorCategory::Timeout,
    )
    .with_retryable(false)
}

/// The signals a suspension waits for.
fn suspended_events(err: &BlokError) -> Vec<String> {
    let details = err.extra.as_ref().and_then(|extra| extra.details.as_ref());
    details
        .and_then(|d| d.get("events"))
        .and_then(|events| serde_json::from_value(events.clone()).ok())
        .unwrap_or_default()
}

/// Of the errors of steps that ran side by side, the one their parent reports: the first
/// failure over any suspension, else the earliest suspension.
fn reported(kept: Option<BlokError>, next: BlokError) -> BlokError {
    let wake = |err: &BlokError| {
        let details = err.extra.as_ref().and_then(|extra| extra.details.as_ref());
        details
            .and_then(|d| d.get("wakeupAtMs"))
            .and_then(Value::as_u64)
            .unwrap_or(u64::MAX)
    };
    let Some(kept) = kept else {
        return next;
    };
    if kept.code == CODE_TRY_STOPPED {
        return next;
    }
    let stops = |err: &BlokError| err.stops_run() || err.cancels_run() || err.times_run_out();
    if next.lost_a_value() && !(kept.lost_a_value() || stops(&kept) && !is_waiting(&kept)) {
        // Whoever takes the other error as data would go on without what this one left out.
        return next;
    }
    let suspended = |err: &BlokError| err.code == CODE_WORKFLOW_SUSPENDED;
    match (suspended(&kept), suspended(&next)) {
        (true, false) => next,
        (true, true) => {
            // The earliest wake-up, waiting for the signals of both.
            let events = [suspended_events(&kept), suspended_events(&next)].concat();
            let mut out = if wake(&next) < wake(&kept) {
                next
            } else {
                kept
            };
            if let Some(Value::Object(d)) = out.extra.as_mut().and_then(|x| x.details.as_mut()) {
                d.insert("events".to_owned(), json!(events));
            }
            out
        }
        _ => kept,
    }
}

/// A field of a `wait` with its `${}` filled in.
fn render_text(template: &str, scope: &Scope, wf_id: &str) -> Result<String, BlokError> {
    Ok(match render_string(template, scope, wf_id)? {
        Lookup::Present(Value::String(text)) => text,
        Lookup::Present(value) => value.to_string(),
        Lookup::Absent => String::new(),
    })
}

fn resolve_wait_target(
    wait: &WaitEntry,
    scope: &Scope,
    wf_id: &str,
    now_ms: u64,
) -> Result<(Option<u64>, Option<u64>), BlokError> {
    if let Some(dur_tpl) = &wait.wait.duration {
        let raw = render_text(dur_tpl, scope, wf_id)?;
        let ms = parse_duration_ms(&raw).map_err(|msg| BlokError::invalid_input(msg, wf_id))?;
        return Ok((Some(ms), Some(now_ms.saturating_add(ms))));
    }
    if let Some(until_tpl) = &wait.wait.until {
        let raw = render_text(until_tpl, scope, wf_id)?;
        let target_ms =
            parse_rfc3339_ms(&raw).map_err(|msg| BlokError::invalid_input(msg, wf_id))?;
        let delay = target_ms.saturating_sub(now_ms);
        return Ok((Some(delay), Some(target_ms)));
    }
    Ok((None, None))
}

/// The journal key of a step's undo record: the step's path in its run (ADR 0035).
/// Most sub-workflow calls nested in one another. Each level keeps its caller's futures on the
/// thread's stack: about 40 levels overflowed a 2 MiB tokio worker and aborted the whole process
/// (BLOK-53), so a deeper call fails its run instead.
pub const MAX_WORKFLOW_DEPTH: u32 = 16;

/// The longest a retry waits because the failed step's error asked it to (BLOK-262): a day.
const MAX_RETRY_AFTER_MS: u64 = 86_400_000;

fn too_deep(id: &str) -> BlokError {
    BlokError::new(
        "workflow_too_deep",
        format!(
            "{id} would run {} sub-workflow calls deep; at most {MAX_WORKFLOW_DEPTH} nest.",
            MAX_WORKFLOW_DEPTH + 1
        ),
        id,
        ErrorCategory::Configuration,
    )
    .with_remediation("Flatten the chain: call the deepest workflows from a shallower one.")
}

fn undo_key(options: &CallOptions, step_name: &str) -> String {
    match &options.step_key_prefix {
        Some(prefix) => format!("{prefix}:{step_name}"),
        None => step_name.to_owned(),
    }
}

/// A step that worked: its output is there, and under the name of its `catch` null, or, item by
/// item, the errors it took.
fn set_output(step: &Step, scope: &mut Scope, output: Value, refused: Vec<Value>) {
    scope.set(&step.name, output);
    match &step.catch {
        Some(catch) if catch.items => {
            let refused = refused.into_iter().map(caught_again).collect();
            scope.set(&catch.name, Value::Array(refused));
        }
        Some(catch) => scope.skip(&catch.name),
        None => {}
    }
}

/// How one item of an `each` step ended, when the step goes on.
enum ItemEnd {
    Done(Value),
    /// The error the step's `catch` took from it.
    Refused(Value),
}

/// A step's inputs with its templates filled in, less those that read nothing.
fn render_inputs(step: &Step, scope: &Scope, wf_id: &str) -> Result<Value, BlokError> {
    let mut rendered = Map::new();
    for (key, value) in step.inputs.iter() {
        if let Lookup::Present(value) = render_json(value, scope, wf_id)? {
            rendered.insert(key.clone(), value);
        }
    }
    Ok(Value::Object(rendered))
}

/// The inputs of a step, its sealed fields, and what stands for a value it reads that is gone.
type Filled = (
    Value,
    BTreeMap<String, crate::sealed::SealedFields>,
    Option<Value>,
);

/// What the step gives its node: its inputs, and the sealed fields of its connections. Of a step that
/// reads what is lost, nothing it cannot fill in: that is no error of the workflow's text, and a step
/// that ended has its row while any other says what it lacks.
fn filled(
    step: &Step,
    scope: &Scope,
    wf_id: &str,
    options: &CallOptions,
) -> Result<Filled, BlokError> {
    let lost = lost_input(step, scope, options);
    let inputs = match render_inputs(step, scope, wf_id) {
        Err(_) if lost.is_some() => json!({}),
        inputs => inputs?,
    };
    let sealed = match crate::sealed::render(step, scope, wf_id) {
        Err(_) if lost.is_some() => BTreeMap::new(),
        sealed => sealed?,
    };
    Ok((inputs, sealed, lost))
}

/// The error a `fail` entry ends its run with, or none when its `if` does not hold.
fn refusal(
    fail: &blok_domain::FailEntry,
    scope: &Scope,
    wf_id: &str,
) -> Result<BlokError, BlokError> {
    let msg = match &fail.message {
        None => format!("Refused: {}.", fail.fail),
        Some(tpl) => match render_string(tpl, scope, wf_id)? {
            Lookup::Present(Value::String(s)) => s,
            Lookup::Present(v) => v.to_string(),
            Lookup::Absent => String::new(),
        },
    };
    let err = BlokError::business(&fail.fail, msg, wf_id);
    Ok(match &fail.field {
        Some(field) => err.with_details(serde_json::json!({ "field": field })),
        None => err,
    })
}

/// A step its `if` left out: neither its output nor the error of its `catch` is there.
fn skip_step(step: &Step, scope: &mut Scope) {
    scope.skip(&step.name);
    if let Some(catch) = &step.catch {
        scope.skip(&catch.name);
    }
}

/// The journal key of the error a step's `catch` took: no step name holds a `~`.
fn caught_key(options: &CallOptions, step: &Step) -> String {
    format!("{}~caught", undo_key(options, &step.name))
}

fn child_prefix_options(options: &CallOptions, segment: &str) -> CallOptions {
    let mut cloned = options.clone();
    cloned.step_key_prefix = Some(match &options.step_key_prefix {
        Some(p) => format!("{p}:{segment}"),
        None => segment.to_owned(),
    });
    cloned
}

/// What the journal keeps of an error a `catch` took.
fn stored_error(err: &BlokError) -> Value {
    error_as_scope_value(&err.to_store())
}

/// The error of a run or a step whose values are not stored, for whoever stores or logs it.
fn as_told(options: &CallOptions, err: BlokError) -> BlokError {
    if options.never_store {
        err.into_private()
    } else {
        err
    }
}

/// Whether this execution goes on with a run that may miss an output it did not store.
fn resumed_unkept(options: &CallOptions) -> bool {
    options.fence.as_ref().is_some_and(|f| f.generation > 1)
        && options.plan.as_ref().is_some_and(|plan| plan.holds_back())
}

/// Whether no value of the step is stored: it has `neverStore`, or the workflow it is in or the one
/// it runs has.
fn holds_back(step: &Step, options: &CallOptions) -> bool {
    let plan = options.plan.as_ref();
    options.never_store
        || step.never_store
        || plan
            .and_then(|plan| plan.workflow(&step.node))
            .is_some_and(|wf| wf.workflow.never_store)
}

/// Whether the step reads, in a resumed run, what was not stored and is gone.
fn lost_input(step: &Step, scope: &Scope, options: &CallOptions) -> Option<Value> {
    let lost = || {
        let inputs = step.inputs.iter();
        let mut inputs = inputs.map(|(_, value)| first_gone(value, scope, true));
        let sealed = || first_gone(&serde_json::to_value(&step.sealed).ok()?, scope, true);
        inputs.find_map(|gone| gone).or_else(sealed)
    };
    resumed_unkept(options).then(lost).flatten()
}

/// What `neverStore` means for one call of the step (ADR 0083).
fn unkept_options(step: &Step, scope: &Scope, options: &CallOptions) -> CallOptions {
    CallOptions {
        never_store: holds_back(step, options),
        only_try: options.only_try,
        lost_input: lost_input(step, scope, options),
        ..CallOptions::default()
    }
}

/// The output of a sub-workflow, checked against the step's: `ValidationLayer` checks a node's.
fn as_declared(
    schema: &JsonSchema,
    output: Value,
    step: &Step,
    options: &CallOptions,
) -> Result<Value, BlokError> {
    if resumed_unkept(options) && is_never_stored(&output) {
        return Ok(output);
    }
    validate_and_apply_defaults(schema, output)
        .map_err(|msg| BlokError::invalid_output(msg, &step.node))
}

/// Whether what `workflow` answers reads an output that was not stored.
fn answer_lost(workflow: &Workflow, scope: &Scope) -> bool {
    let lost = |value: &Value| first_gone(value, scope, true).is_some();
    let result = workflow.result.clone();
    let response = workflow.response.as_ref();
    let response = response.and_then(|response| serde_json::to_value(response).ok());
    lost(&result.unwrap_or_else(|| json!("${prev}")))
        || response.is_some_and(|response| lost(&response))
}

/// A run nothing can resume has no later (ADR 0083); the checker refuses what waits, and this is
/// for a node that does so by itself.
fn cannot_wait(wf_id: &str) -> BlokError {
    BlokError::new(
        "never_store_cannot_wait",
        "The workflow has \"neverStore\", so its run cannot stop and go on later.",
        wf_id,
        ErrorCategory::Configuration,
    )
}

fn error_as_scope_value(err: &BlokError) -> Value {
    let mut map = Map::new();
    map.insert("code".to_owned(), Value::String(err.code.clone()));
    map.insert("message".to_owned(), Value::String(err.message.clone()));
    map.insert("node".to_owned(), Value::String(err.node.clone()));
    let wait = err.retry_after_ms().map_or(Value::Null, Value::from);
    map.insert(RETRY_AFTER_MS.to_owned(), wait);
    let details = err.extra.as_ref().and_then(|extra| extra.details.clone());
    map.insert("details".to_owned(), details.unwrap_or_default());
    Value::Object(map)
}

/// Whether a cron's tick that keeps nothing lost its worker, as when a platform stops every process
/// of a container at once (BLOK-603). Its mark has moved and no caller tries again, so it runs once
/// more, on a fresh worker; it changed nothing. A run that is journaled is retried by its claim.
fn cron_tick_cut(options: &CallOptions, err: &BlokError) -> bool {
    err.code == blok_domain::error::CODE_WORKER_LOST
        && options.started_by == Some("cron")
        && options.parent.is_none()
        && options.fence.is_none()
        && options.plan.as_ref().is_some_and(|plan| !plan.durable())
}

fn lock_plans<T>(plans: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    plans
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Each workflow with its request shape: the one a build declared, else the checker's.
fn load_workflows(
    workflows: Vec<(String, Workflow)>,
    built_requests: &BTreeMap<String, blok_domain::JsonSchema>,
    shapes: &BTreeMap<String, WorkflowShape>,
) -> BTreeMap<String, LoadedWorkflow> {
    workflows
        .into_iter()
        .map(|(id, workflow)| {
            let request_shape = built_requests
                .get(&id)
                .cloned()
                .or_else(|| shapes.get(&id).map(|s| s.request.clone()));
            let loaded = LoadedWorkflow {
                id: id.clone(),
                workflow,
                request_shape,
            };
            (id, loaded)
        })
        .collect()
}

/// A step's own `"retries": n` (BLOK-149, BLOK-377): its retryable error allows the run `n` + 1
/// attempts, whatever its node's contract or the run's trigger allow, and after them it is no
/// longer retryable, so the run fails and its caller hears that error. It counts the run's
/// attempts, as a contract's `retries` does.
fn out_of_step_retries(step: &Step, options: &CallOptions, err: BlokError) -> BlokError {
    match step.retries {
        Some(n) if err.retryable && !err.stops_run() => {
            if options.attempt > n {
                err.with_retryable(false)
            } else {
                err.with_attempts(n.saturating_add(1))
            }
        }
        _ => err,
    }
}

/// The execution an untraced top-level call runs as: the run's own when it has an id (a durable
/// run), else the incoming request's context as it came; none inside a run, which keeps its own.
fn untraced_segment(options: &CallOptions, now_ms: u64) -> Option<TraceContext> {
    if options.parent.is_some() || current_segment().is_some() {
        return None;
    }
    let incoming = incoming_trace();
    match &options.run_id {
        Some(run_id) => Some(TraceContext::for_segment(incoming, run_id, now_ms)),
        None => incoming,
    }
}

/// The end of a run whose undo failed (CLOUD-35): its first error, naming the undo that failed.
fn stuck_error(cause: &BlokError, undo: &str) -> BlokError {
    BlokError::new(
        cause.code.clone(),
        format!("{} ({undo})", cause.told().replace(RUN_IT_AGAIN, "")),
        cause.node.clone(),
        cause.category,
    )
    .with_retryable(false)
}

/// The error a run stopped with, back from its stored text
/// (`[code] (node): message`), which the replay of an
/// `unwinding` run fails with again (CLOUD-35).
pub(crate) fn unwound_error(text: &str) -> BlokError {
    let parsed = text.strip_prefix('[').and_then(|rest| {
        let (code, rest) = rest.split_once("] (")?;
        let (node, message) = rest.split_once("): ")?;
        Some((code, node, message))
    });
    let (code, node, message) = parsed.unwrap_or(("run_unwinding", "engine", text));
    let category = if code == CODE_RUN_CANCELLED {
        ErrorCategory::Conflict
    } else {
        ErrorCategory::Internal
    };
    BlokError::new(code, message, node, category).with_retryable(false)
}

/// A failed run that would go on without what it no longer has.
fn values_gone(run_id: &str, gone: Gone) -> BlokError {
    let (code, message) = if gone == Gone::Reads {
        (
            "run_not_resumable",
            format!(
                "Run \"{run_id}\" failed and cannot go on from where it stopped: a step of it has \"neverStore\", and what tells whether it reads the same again is erased when a run ends. Run it again as a new run (blokctl rerun {run_id}): every step acts again."
            ),
        )
    } else {
        (
            "run_input_redacted",
            format!(
                "Durable run \"{run_id}\" failed and what it stored no longer holds its secrets (ADR 0030), so it cannot be replayed. Send the request again."
            ),
        )
    };
    BlokError::new(code, message, "engine", ErrorCategory::Conflict)
}
