//! Composable `StepLayer` middleware pipeline (OCP / Tower-style decorators).
//!
//! Each concern (Validation, Managed Connections, Journal Memoization, Retry/Timeout, Telemetry Spans)
//! is an isolated, independently testable layer wrapped around `NodeHandler::run`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_domain::error::CODE_OUTPUT_NOT_KEPT;
use blok_domain::never_store::{is_never_stored, json_bytes, never_stored, read_no_more, why_gone};
use blok_domain::{
    BlokError, NodeContract, Span, UnitKind, normalize_json_in_place, validate_and_apply_defaults,
};
use serde_json::Value;

use crate::connection_health::{Caller, ConnectionHealth, sends};
use crate::context::{CallOptions, NodeContext, ResolvedConnections};
use crate::deferred::DeferredJournal;
use crate::live::{LiveState, Subject, live};
use crate::pieces::{PieceWriter, StreamOut};
use crate::ports::{
    Clock, Fence, IdempotencyStore, Logger, NodeHandler, RUN_LEASE_MS, RunEvent, RunEventKind,
    RunJournal, SecretReader, SecretStore, SpanSink, SqlGateway, SqlResult, SqlStatement,
    SystemClock,
};
use crate::run_trace::{keep_ended, keep_input};
use crate::telling::NodeLine;

const HTTP: &str = "http/request@1";

/// How a step ends that the run knows the output of, its node not called.
const fn known(output: Value) -> StepOutcome {
    StepOutcome {
        output,
        attempts: 0,
    }
}

/// Said of a value that was not read again, for a run that only undoes.
const NOT_READ: &str = "was not read again";

/// Whether running the node again changes nothing: what a resumed run does with a step that has
/// `neverStore`, as nothing of it is stored (ADR 0083).
pub(crate) fn runs_again(contract: &NodeContract, input: &Value) -> bool {
    let method = input.get("method").and_then(Value::as_str);
    let gets = method.is_none_or(|m| ["get", "head"].iter().any(|g| m.eq_ignore_ascii_case(g)));
    contract.kind == UnitKind::Node && (!contract.leaves_a_change() || contract.id == HTTP && gets)
}

/// What to do after such an error. Not said of a run that has an `undo` left to do by hand.
pub(crate) const RUN_IT_AGAIN: &str = " `blokctl rerun` runs it all again as a new run, and that repeats what its steps did outside: `--dry-run` lists them. To make this rare, have the step with \"neverStore\" return only what stays the same while the run works (docs/guides/storing-nothing.md).";

/// The error of `what`, a step or a condition of a run that goes on, which needs what the run no
/// longer has: `gone` stands for it. It says why, and nothing of the value.
pub(crate) fn output_not_kept(what: &str, gone: &Value) -> BlokError {
    let why = why_gone(gone).unwrap_or("came from a step that does not run twice");
    let message = format!(
        "{what} needs what a step with \"neverStore\" returned earlier in this run. That is stored nowhere, and it {why}. The run stopped here instead of going on without it.{RUN_IT_AGAIN}"
    );
    let category = blok_domain::ErrorCategory::Conflict;
    BlokError::new(CODE_OUTPUT_NOT_KEPT, message, "engine", category).with_retryable(false)
}

/// The rule of a value that is gone (ADR 0083): a step that has not ended and needs one fails, with
/// effects or without. A step with none may be there to refuse what it is given.
/// A `wait` is such a step too: `what` is one of them, by its `key`.
pub(crate) fn has_input(what: &str, key: &str, lost: Option<&Value>) -> Result<(), BlokError> {
    lost.map_or(Ok(()), |gone| {
        Err(output_not_kept(&format!("{what} \"{key}\""), gone))
    })
}

/// The same of a step about to run its node.
pub(crate) fn step_has_input(options: &CallOptions) -> Result<(), StepFailure> {
    let key = options.key.as_deref().unwrap_or_default();
    has_input("Step", key, options.lost_input.as_ref())
        .map_err(|error| StepFailure { error, attempts: 0 })
}

/// The lines of a node whose values are not stored: level, call and size, no text nor fields.
struct SizesOnly(Arc<dyn Logger>);

impl SizesOnly {
    fn said(bytes: usize) -> String {
        format!("[not stored: {bytes} bytes] (\"neverStore\")")
    }
}

impl Logger for SizesOnly {
    fn info(&self, message: &str) {
        self.0.info(&Self::said(message.len()));
    }

    fn error(&self, message: &str) {
        self.0.error(&Self::said(message.len()));
    }

    fn line(&self, mut line: NodeLine) -> Option<NodeLine> {
        let fields = std::mem::take(&mut line.fields);
        let fields = if fields.is_empty() {
            0
        } else {
            usize::try_from(json_bytes(&Value::Object(fields))).unwrap_or(usize::MAX)
        };
        line.message = Self::said(line.message.len().saturating_add(fields));
        self.0.line(line)
    }
}

/// Whether the run stopped to wait: nothing failed (BLOK-422).
pub(crate) fn is_waiting(err: &BlokError) -> bool {
    err.code == blok_domain::CODE_WORKFLOW_SUSPENDED
}

/// Request envelope passing through the `StepLayer` pipeline.
pub struct StepCall {
    pub handler: Arc<dyn NodeHandler>,
    /// The handler's contract, shared: a step must not copy its schemas (BLOK-257).
    pub contract: Arc<NodeContract>,
    pub input: Value,
    pub options: CallOptions,
    pub log: Arc<dyn Logger>,
    /// Where the metrics the node measures itself go.
    pub metrics: Arc<dyn SpanSink>,
    pub connections: ResolvedConnections,
    /// Set by `SqlCapabilityLayer` for nodes that declare `effects: ["db"]`.
    pub sql: Option<Arc<dyn SqlGateway>>,
    /// Set by `KvCapabilityLayer` for nodes that declare `effects: ["kv"]` or `["kv.read"]`.
    pub kv: Option<Arc<dyn crate::kv::KvStore>>,
}

impl StepCall {
    /// The same call again, for a retry or a second delivery.
    pub(crate) fn copy(&self) -> Self {
        Self {
            handler: Arc::clone(&self.handler),
            contract: Arc::clone(&self.contract),
            input: self.input.clone(),
            options: self.options.clone(),
            log: Arc::clone(&self.log),
            metrics: Arc::clone(&self.metrics),
            connections: self.connections.clone(),
            sql: self.sql.clone(),
            kv: self.kv.clone(),
        }
    }
}

impl std::fmt::Debug for StepCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StepCall")
            .field("node", &self.handler.contract().id)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// Outcome returned up the middleware stack, including attempt telemetry.
#[derive(Debug, Clone)]
pub struct StepOutcome {
    pub output: Value,
    pub attempts: u32,
}

/// Error + attempt count propagated back to `SpanLayer`.
#[derive(Debug, Clone)]
pub struct StepFailure {
    pub error: BlokError,
    pub attempts: u32,
}

/// Continuation handle representing the remaining layers and terminal handler.
pub struct Next<'a> {
    pub(crate) layers: &'a [Arc<dyn StepLayer>],
}

impl std::fmt::Debug for Next<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Next")
            .field("remaining_layers", &self.layers.len())
            .finish()
    }
}

impl<'a> Next<'a> {
    pub fn new(layers: &'a [Arc<dyn StepLayer>]) -> Self {
        Self { layers }
    }

    /// Invokes the next layer, or executes the terminal `NodeHandler` when the stack ends.
    pub async fn run(self, call: StepCall) -> Result<StepOutcome, StepFailure> {
        let mut layers = self.layers;
        while let Some((first, rest)) = layers.split_first() {
            if first.applies(&call) {
                return first.call(call, Next { layers: rest }).await;
            }
            layers = rest;
        }
        let log = if call.options.never_store {
            Arc::new(SizesOnly(call.log))
        } else {
            call.log
        };
        let mut ctx = NodeContext::new(call.contract, log);
        ctx.connections = call.connections;
        ctx.step_key = call
            .options
            .key
            .map(|key| match &call.options.step_key_prefix {
                Some(prefix) => format!("{prefix}:{key}"),
                None => key,
            });
        ctx.metrics = call.metrics;
        ctx.workflow_id = call.options.plan.as_ref().map(|p| p.root().to_owned());
        ctx.run_id = call.options.run_id;
        ctx.attempt = call.options.attempt.max(1);
        ctx.step_starts = call.options.step_starts.max(1);
        ctx.sql = call.sql;
        ctx.kv = call.kv;
        ctx.source = call.options.source;
        ctx.stop = call.options.cancel_seen;
        ctx.write = PieceWriter::lent(&ctx.contract, call.options.stream.as_ref());
        ctx.now_ms = call.options.now_ms;
        ctx.traceparent = crate::trace_context::current_segment().map(|seg| seg.header());
        if let Some(called) = &call.options.handler_called {
            called.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        if live().on() {
            let workflow = ctx.workflow_id.clone().unwrap_or_default();
            let subject = Subject::new(ctx.run_id.clone(), workflow);
            subject.tell(
                ctx.step_key.as_deref(),
                Some(&ctx.contract.id),
                LiveState::Running,
            );
        }
        let ran = call.handler.run(call.input, &ctx);
        let ended = match &ctx.write {
            Some(writer) => writer.watch(ran).await,
            None => ran.await,
        };
        match ended {
            Ok(mut output) => {
                normalize_json_in_place(&mut output);
                Ok(StepOutcome {
                    output,
                    attempts: 1,
                })
            }
            Err(error) => Err(StepFailure { error, attempts: 1 }),
        }
    }
}

/// Open/Closed middleware trait wrapping node execution.
#[async_trait]
pub trait StepLayer: Send + Sync {
    /// Whether the layer does anything for this call; one that does not is skipped.
    fn applies(&self, _req: &StepCall) -> bool {
        true
    }

    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure>;
}

/// Layer 1 (outermost): records a single telemetry `Span` for every call (`PATTERN.md` step 8).
pub struct SpanLayer {
    sink: Arc<dyn SpanSink>,
}

impl std::fmt::Debug for SpanLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpanLayer").finish_non_exhaustive()
    }
}

impl SpanLayer {
    pub fn new(sink: Arc<dyn SpanSink>) -> Self {
        Self { sink }
    }
}

#[async_trait]
impl StepLayer for SpanLayer {
    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let id = req.handler.contract().id.clone();
        let kind = req.handler.contract().kind;
        let parent = req.options.parent.clone();
        let key = req.options.key.clone();
        let path = key.as_ref().map(|key| match &req.options.step_key_prefix {
            Some(prefix) => format!("{prefix}:{key}"),
            None => key.clone(),
        });
        let within = req.options.within.clone();
        let branch = req.options.branch.as_deref().map(str::to_owned);
        let kept = keep_input(&req.input, req.options.never_store);
        let root = req.options.plan.as_ref().map(|plan| plan.root().to_owned());
        let subject = Subject::new(req.options.run_id.clone(), root.unwrap_or_default());
        let start = Instant::now();

        let result = next.run(req).await;
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        // A step read back from the journal was told when it ran.
        if live().on() && !result.as_ref().is_ok_and(|o| o.attempts == 0) {
            let error = result.as_ref().err().map(|failure| &failure.error);
            subject.ended(path.as_deref(), Some(&id), ms, error);
        }
        match &result {
            Ok(outcome) => self.sink.record(Span {
                id,
                kind,
                parent,
                key,
                ms,
                attempts: outcome.attempts,
                ok: true,
                error: None,
                path,
                within,
                branch,
            }),
            Err(failure) => self.sink.record(Span {
                id,
                kind,
                parent,
                key,
                ms,
                attempts: failure.attempts,
                // A step that waits did not fail (BLOK-422).
                ok: is_waiting(&failure.error),
                error: Some(failure.error.code.clone()),
                path,
                within,
                branch,
            }),
        }
        let ended = result.as_ref();
        keep_ended(kept, ended.map(|o| &o.output).map_err(|f| &f.error));
        result
    }
}

/// Layer 2: strict JSON Schema input validation (`invalid_input`), `not_implemented` check,
/// and strict JSON Schema output validation (`invalid_output`) — `PATTERN.md` steps 1, 2, 5.
#[derive(Debug, Default, Clone, Copy)]
pub struct ValidationLayer;

#[async_trait]
impl StepLayer for ValidationLayer {
    async fn call(&self, mut req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let handler = Arc::clone(&req.handler);
        let contract = handler.contract();
        if contract.kind == UnitKind::Node {
            // On an input that was not stored the node never runs (`has_input`), and what the
            // journal knows of the step needs none.
            if req.options.lost_input.is_none() {
                let input = std::mem::take(&mut req.input);
                req.input = validate_and_apply_defaults(&contract.input, input).map_err(|msg| {
                    StepFailure {
                        error: BlokError::invalid_input(msg, &contract.id),
                        attempts: 0,
                    }
                })?;
            }
            if !contract.implemented {
                return Err(StepFailure {
                    error: BlokError::not_implemented(&contract.id),
                    attempts: 0,
                });
            }
        }

        let declared = req.options.output.take();
        let mut outcome = next.run(req).await?;
        if contract.kind == UnitKind::Node {
            // What a resumed run reads where an output was not stored is no output.
            if outcome.attempts == 0 && is_never_stored(&outcome.output) {
                return Ok(outcome);
            }
            for schema in std::iter::once(&contract.output).chain(declared.as_deref()) {
                let output = std::mem::take(&mut outcome.output);
                outcome.output =
                    validate_and_apply_defaults(schema, output).map_err(|msg| StepFailure {
                        error: BlokError::invalid_output(msg, &contract.id),
                        attempts: outcome.attempts,
                    })?;
            }
        }
        Ok(outcome)
    }
}

/// The step a connection is resolved for: its run and `ctx.stepKey`, for the read log.
fn secret_reader(options: &CallOptions, node: &str) -> SecretReader {
    SecretReader {
        run_id: options.run_id.clone(),
        step: options
            .key
            .as_ref()
            .map(|key| match &options.step_key_prefix {
                Some(prefix) => format!("{prefix}:{key}"),
                None => key.clone(),
            }),
        node: node.to_owned(),
    }
}

/// The connections of a call its service judges: not one a customer's own secret fills, nor any of
/// a call outside a run (a guard), which judges its caller.
fn judged(options: &CallOptions, contract: &NodeContract, given: &[String]) -> Vec<String> {
    let bound = contract.connections.iter().filter_map(|(handle, needs)| {
        let sent = sends(contract, &needs.provider) && !options.sealed.contains_key(handle);
        options.connect.get(handle).filter(|_| sent)
    });
    let in_run = options.run_id.is_some();
    bound
        .filter(|name| in_run && given.contains(name))
        .cloned()
        .collect()
}

tokio::task_local! {
    static SENT: Mutex<Option<Sent>>;
}

/// A call that got its connections and ran: who made it, with what.
struct Sent {
    reader: SecretReader,
    workflow: Option<String>,
    /// Every connection it was given, and the ones its service judges.
    given: Vec<String>,
    judged: Vec<String>,
    began: i64,
}

/// Hands `sent` to the `ConnectionOutcomeLayer` around this step.
fn keep_sent(sent: Sent) {
    let _ = SENT.try_with(|slot| {
        if let Ok(mut slot) = slot.lock() {
            *slot = Some(sent);
        }
    });
}

/// Tells the store and the health of a call's connections how it ended. Outside the step's
/// transaction: both write to the database, which on `SQLite`, or with every connection of a pool
/// taken, waits for that transaction to end (BLOK-502). A step the journal answers sent nothing.
pub(crate) struct ConnectionOutcomeLayer {
    pub(crate) secrets: Arc<dyn SecretStore>,
    pub(crate) health: Option<Arc<ConnectionHealth>>,
}

#[async_trait]
impl StepLayer for ConnectionOutcomeLayer {
    fn applies(&self, req: &StepCall) -> bool {
        !req.contract.connections.is_empty()
    }

    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let ran = async {
            let outcome = next.run(req).await;
            let sent = SENT.with(|sent| sent.lock().ok().and_then(|mut sent| sent.take()));
            (outcome, sent)
        };
        let (outcome, sent) = SENT.scope(Mutex::default(), ran).await;
        if let Some(sent) = sent {
            self.tell(&sent, outcome.as_ref().err().map(|failure| &failure.error))
                .await;
        }
        outcome
    }
}

impl ConnectionOutcomeLayer {
    async fn tell(&self, sent: &Sent, error: Option<&BlokError>) {
        let reader = &sent.reader;
        if error.is_some_and(|err| err.code == "unauthorized") {
            // Has the store renew what it can.
            for name in &sent.given {
                self.secrets.refused(name, reader).await;
            }
        }
        let Some(health) = &self.health else { return };
        let by = Caller {
            node: &reader.node,
            workflow: sent.workflow.as_deref(),
            step: reader.step.as_deref(),
            run_id: reader.run_id.as_deref(),
        };
        for name in &sent.judged {
            health.heard(name, by, sent.began, error).await;
        }
    }
}

/// Layer 3: injects managed connection credentials (`S10`) strictly for this call.
pub struct ConnectionInjectionLayer {
    secrets: Arc<dyn SecretStore>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for ConnectionInjectionLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionInjectionLayer")
            .finish_non_exhaustive()
    }
}

impl ConnectionInjectionLayer {
    pub fn new(secrets: Arc<dyn SecretStore>, clock: Arc<dyn Clock>) -> Self {
        Self { secrets, clock }
    }
}

#[async_trait]
impl StepLayer for ConnectionInjectionLayer {
    fn applies(&self, req: &StepCall) -> bool {
        !req.contract.connections.is_empty()
    }

    async fn call(&self, mut req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let contract = req.handler.contract();
        let reader = secret_reader(&req.options, &contract.id);
        let mut given = Vec::new();
        for (handle, requirement) in &contract.connections {
            let Some(binding_name) = req.options.connect.get(handle) else {
                if requirement.optional || req.options.sealed.contains_key(handle) {
                    continue;
                }
                return Err(StepFailure {
                    error: BlokError::new(
                        "missing_connection",
                        format!(
                            "Connection \"{handle}\" (provider \"{}\") required by {} is not bound. Run: blokctl connection add {}",
                            requirement.provider, contract.id, requirement.provider
                        ),
                        &contract.id,
                        blok_domain::ErrorCategory::Configuration,
                    ),
                    attempts: 0,
                });
            };
            // Resolved once, when the step starts: its retries keep the value it started with.
            let resolved = self
                .secrets
                .resolve_for_step(binding_name, &reader)
                .await
                .map_err(|error| StepFailure { error, attempts: 0 })?;
            let Some(fields) = resolved else {
                // A bound `sql` connection must exist, or a db/query@1 meant for another
                // database would quietly run on the project's (ADR 0032).
                if requirement.optional && requirement.provider != "sql" {
                    continue;
                }
                return Err(StepFailure {
                    error: BlokError::new(
                        "missing_connection",
                        format!(
                            "Connection \"{binding_name}\" for handle \"{handle}\" was not found in the connection store. Run: blokctl connection add {} --name {binding_name}",
                            requirement.provider
                        ),
                        &contract.id,
                        blok_domain::ErrorCategory::Configuration,
                    ),
                    attempts: 0,
                });
            };
            given.push(binding_name.clone());
            req.connections.insert(handle.clone(), fields);
        }
        for (handle, sealed) in &req.options.sealed {
            let fields = sealed
                .open(handle, &contract.id, self.secrets.as_ref(), &reader)
                .await
                .map_err(|error| StepFailure { error, attempts: 0 })?;
            let bound = req.connections.entry(handle.clone()).or_default();
            bound.extend(fields);
        }
        let sent = Sent {
            judged: judged(&req.options, contract, &given),
            workflow: req.options.parent.clone(),
            began: crate::stdlib_db::now(self.clock.now_ms()),
            given,
            reader,
        };
        keep_sent(sent);
        next.run(req).await
    }
}

/// Lends the project database to nodes whose contract declares `effects: ["db"]` (ADR 0020), and a
/// read-only view of it to nodes that declare `db.read`; every other node runs without it, so
/// `effects` stays the truth about who touches the database.
pub struct SqlCapabilityLayer {
    gateway: Arc<dyn SqlGateway>,
    read_only: Arc<dyn SqlGateway>,
}

/// The project database for a `db.read` node: every call runs read-only.
struct ReadOnlySql(Arc<dyn SqlGateway>);

#[async_trait]
impl SqlGateway for ReadOnlySql {
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.0.read(statements).await
    }

    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.0.read(statements).await
    }
}

impl std::fmt::Debug for SqlCapabilityLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlCapabilityLayer").finish_non_exhaustive()
    }
}

impl SqlCapabilityLayer {
    pub fn new(gateway: Arc<dyn SqlGateway>) -> Self {
        let read_only = Arc::new(ReadOnlySql(Arc::clone(&gateway)));
        Self { gateway, read_only }
    }
}

#[async_trait]
impl StepLayer for SqlCapabilityLayer {
    fn applies(&self, req: &StepCall) -> bool {
        req.contract.uses_db()
    }

    async fn call(&self, mut req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let contract = req.handler.contract();
        if contract.writes_db() {
            req.sql = Some(Arc::clone(&self.gateway));
        } else if contract.uses_db() {
            req.sql = Some(Arc::clone(&self.read_only));
        }
        next.run(req).await
    }
}

/// Layer 4: optional DBOS-style durable step memoization via `RunJournal`.
///
/// Only an execution that holds the run's `Fence` journals its steps. A step with effects
/// records `started` before it runs and `failed` if it fails; its stored row is its success.
pub struct JournalLayer {
    journal: Arc<DeferredJournal>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for JournalLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JournalLayer").finish_non_exhaustive()
    }
}

impl JournalLayer {
    /// Saves every step as it finishes (nothing tracks its runs).
    pub fn new(journal: Arc<dyn RunJournal>) -> Self {
        let patience = std::time::Duration::from_millis(RUN_LEASE_MS);
        Self::deferred(
            Arc::new(DeferredJournal::new(journal, patience, Arc::default())),
            Arc::new(SystemClock),
        )
    }

    /// Shares the engine's journal, which defers effect-free steps of the runs it tracks.
    pub(crate) fn deferred(journal: Arc<DeferredJournal>, clock: Arc<dyn Clock>) -> Self {
        Self { journal, clock }
    }

    /// How many earlier generations of the run started this step and may have acted: one that
    /// ended with an error in `settled` did nothing. A run's first generation has none, so a
    /// first run reads nothing for it.
    async fn earlier_starts(
        &self,
        fence: &Fence,
        step_key: &str,
        settled: &[String],
    ) -> Result<u32, BlokError> {
        if fence.generation <= 1 {
            return Ok(0);
        }
        self.journal
            .count_step_starts(&fence.run_id, step_key, settled)
            .await
    }

    /// Records how a start with effects failed. When the host stopped it before the handler was
    /// called, `not_run` says so after `failed`: a later count leaves this start out, whatever
    /// the contract lists (BLOK-261). If that second write is lost the start just stays counted.
    async fn failed(
        &self,
        fence: &Fence,
        step_key: &str,
        error: &BlokError,
        called: bool,
    ) -> Result<(), BlokError> {
        let detail = || Some(error.code.clone());
        self.event(fence, step_key, RunEventKind::Failed, detail())
            .await?;
        if called {
            return Ok(());
        }
        self.event(fence, step_key, RunEventKind::NotRun, detail())
            .await
    }

    /// What stands for the output of a step that reads anew (`rereads`), had read before in this run
    /// and is not asked again: what it read by is gone, or the run only undoes and goes past it to what
    /// it did.
    async fn read_before(
        &self,
        fence: &Fence,
        step_key: &str,
        options: &CallOptions,
        rereads: bool,
    ) -> Result<Option<Value>, BlokError> {
        if !rereads {
            return Ok(None);
        }
        let undoes = options.unwinding.is_some()
            || crate::engine::stopped(options, self.clock.now_ms()).is_err();
        let gone = options.lost_input.clone();
        let gone = gone.or_else(|| undoes.then(|| read_no_more(NOT_READ)));
        if gone.is_some() && self.journal.has_read(fence, step_key).await? {
            return Ok(gone);
        }
        Ok(None)
    }

    /// Runs a step that only reads and whose output is not stored. One that ran before in this run,
    /// and does not return the same now, has lost what it returned: what ended by it stands, and
    /// what would still use it fails (`reads.rs`).
    async fn read(
        &self,
        fence: &Fence,
        step_key: &str,
        req: StepCall,
        next: Next<'_>,
    ) -> Result<StepOutcome, StepFailure> {
        let fail = |error| StepFailure { error, attempts: 0 };
        match next.run(req).await {
            Ok(outcome) => {
                let read = &outcome.output;
                let same = self.journal.reads_the_same(fence, step_key, read).await;
                Ok(if same.map_err(fail)? {
                    outcome
                } else {
                    known(read_no_more("changed since"))
                })
            }
            Err(failed) if failed.error.stops_run() || failed.error.cancels_run() => Err(failed),
            Err(failed) => {
                let before = self.journal.has_read(fence, step_key).await.map_err(fail)?;
                // The engine tries it again as the step says, and only then takes it as lost.
                let error = if before {
                    failed.error.into_reread()
                } else {
                    failed.error
                };
                Err(StepFailure { error, ..failed })
            }
        }
    }

    /// Records that a step with effects starts, and says how often it had. What the run read so far
    /// is stored with it: the effect may change that, and a replay must read the same (BLOK-751). Of a
    /// step with `neverStore` that is its digest, and the way the run went by it (`decisions.rs`).
    async fn started(
        &self,
        fence: &Fence,
        step_key: &str,
        contract: &NodeContract,
    ) -> Result<u32, BlokError> {
        let earlier = self.earlier_starts(fence, step_key, contract.settling_errors());
        let earlier = earlier.await?;
        let started = self.event_of(fence, step_key, RunEventKind::Started, None);
        self.journal.start_step(&started, true).await?;
        Ok(earlier)
    }

    /// Keeps the output of a step that ended. Of one with `neverStore` (`never`), a replay runs what
    /// only reads again, and only knows that what acted did.
    async fn save(
        &self,
        fence: &Fence,
        step_key: &str,
        output: &Value,
        (never, effect_free): (bool, bool),
    ) -> Result<(), BlokError> {
        match (never, effect_free) {
            (true, true) => Ok(()),
            (true, false) => {
                let marker = never_stored(output);
                self.journal.save_step(fence, step_key, &marker).await
            }
            (false, true) => self.journal.defer_step(fence, step_key, output).await,
            (false, false) => self.journal.save_step(fence, step_key, output).await,
        }
    }

    async fn event(
        &self,
        fence: &Fence,
        step_key: &str,
        kind: RunEventKind,
        detail: Option<String>,
    ) -> Result<(), BlokError> {
        self.journal
            .append_event(&self.event_of(fence, step_key, kind, detail))
            .await
    }

    fn event_of(
        &self,
        fence: &Fence,
        step_key: &str,
        kind: RunEventKind,
        detail: Option<String>,
    ) -> RunEvent {
        RunEvent {
            run_id: fence.run_id.clone(),
            generation: fence.generation,
            step_key: step_key.to_owned(),
            kind,
            at_ms: self.clock.now_ms(),
            detail,
        }
    }
}

#[async_trait]
impl StepLayer for JournalLayer {
    fn applies(&self, req: &StepCall) -> bool {
        req.options.fence.is_some() && req.options.key.is_some()
    }

    async fn call(&self, mut req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let (Some(fence), Some(raw_key)) = (req.options.fence.clone(), req.options.key.clone())
        else {
            return next.run(req).await;
        };
        let step_key = match &req.options.step_key_prefix {
            Some(prefix) => format!("{prefix}:{raw_key}"),
            None => raw_key,
        };
        let fail = |error| StepFailure { error, attempts: 0 };
        if let Some(cached) = self
            .journal
            .done_step(&fence, &step_key)
            .await
            .map_err(fail)?
        {
            return Ok(known(cached));
        }
        let contract = req.handler.contract();
        let effect_free = contract.kind == UnitKind::Node && !contract.changes_state()
            || req.options.never_store && runs_again(contract, &req.input);
        let rereads = effect_free && req.options.never_store && !req.options.only_try;
        let before = self.read_before(&fence, &step_key, &req.options, rereads);
        if let Some(gone) = before.await.map_err(fail)? {
            return Ok(known(gone));
        }
        crate::engine::stopped(&req.options, self.clock.now_ms()).map_err(fail)?;
        let needs = step_has_input(&req.options);
        if let Some(stopped) = &req.options.unwinding
            && (!effect_free || needs.is_err())
        {
            return Err(fail(crate::engine::unwound_error(stopped)));
        }
        needs?;
        if rereads {
            return self.read(&fence, &step_key, req, next).await;
        }
        if contract.id == crate::nodes::start::ID {
            // What the child answers is this run's to forget, whenever it comes.
            self.journal.note_secret(&fence.run_id);
        }
        if !effect_free {
            let started = self.started(&fence, &step_key, contract);
            req.options.step_starts = started.await.map_err(fail)?;
        }
        let never = req.options.never_store;
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        req.options.handler_called = Some(Arc::clone(&called));
        let outcome = match next.run(req).await {
            Ok(outcome) => outcome,
            Err(failure) if effect_free || failure.error.stops_run() => return Err(failure),
            Err(failure) => {
                let called = called.load(std::sync::atomic::Ordering::SeqCst);
                return match self.failed(&fence, &step_key, &failure.error, called).await {
                    Ok(()) => Err(failure),
                    Err(error) => Err(StepFailure { error, ..failure }),
                };
            }
        };
        let how = (never, effect_free);
        let saved = self.save(&fence, &step_key, &outcome.output, how).await;
        saved.map_err(|error| StepFailure {
            error,
            attempts: outcome.attempts,
        })?;
        Ok(outcome)
    }
}

/// Layer 4b: cross-runtime-safe step idempotency cache (`S9 §8`: includes `runtime_kind` in key).
pub struct IdempotencyLayer {
    store: Arc<dyn IdempotencyStore>,
    clock: Arc<dyn Clock>,
    default_ttl_ms: Option<u64>,
}

impl std::fmt::Debug for IdempotencyLayer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdempotencyLayer")
            .field("default_ttl_ms", &self.default_ttl_ms)
            .finish_non_exhaustive()
    }
}

impl IdempotencyLayer {
    pub fn new(
        store: Arc<dyn IdempotencyStore>,
        clock: Arc<dyn Clock>,
        default_ttl_ms: Option<u64>,
    ) -> Self {
        Self {
            store,
            clock,
            default_ttl_ms,
        }
    }
}

#[async_trait]
impl StepLayer for IdempotencyLayer {
    fn applies(&self, req: &StepCall) -> bool {
        req.options.idempotency_key.is_some() && !req.options.never_store
    }

    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let Some(idem_key) = req.options.idempotency_key.clone() else {
            return next.run(req).await;
        };
        let workflow = req
            .options
            .parent
            .as_deref()
            .unwrap_or(&req.handler.contract().id)
            .to_owned();
        let step_id = req
            .options
            .key
            .clone()
            .unwrap_or_else(|| req.handler.contract().id.clone());
        let runtime_kind = req
            .options
            .runtime_kind
            .as_deref()
            .unwrap_or("native")
            .to_owned();
        let now = self.clock.now_ms();
        if let Some(cached) = self
            .store
            .get(&workflow, &step_id, &runtime_kind, &idem_key, now)
            .await
            .map_err(|error| StepFailure { error, attempts: 0 })?
        {
            return Ok(StepOutcome {
                output: cached,
                attempts: 0,
            });
        }
        let outcome = next.run(req).await?;
        self.store
            .set(
                &workflow,
                &step_id,
                &runtime_kind,
                &idem_key,
                &outcome.output,
                self.default_ttl_ms,
                self.clock.now_ms(),
            )
            .await
            .map_err(|error| StepFailure {
                error,
                attempts: outcome.attempts,
            })?;
        Ok(outcome)
    }
}

/// Layer 5 (innermost): enforces `timeoutMs` and idempotent retries (`PATTERN.md` steps 4 & 7).
#[derive(Debug, Default, Clone, Copy)]
pub struct RetryTimeoutLayer;

#[async_trait]
impl StepLayer for RetryTimeoutLayer {
    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let max_retries = if req.contract.idempotent {
            req.contract.retries.unwrap_or(0)
        } else {
            0
        };
        // Each run attempt numbers its own block of tries, so no two tries share an attempt.
        let first = (req.options.attempt.max(1) - 1)
            .saturating_mul(max_retries.saturating_add(1))
            .saturating_add(1);
        let starts = req.options.step_starts;
        let out = req.options.stream.clone();
        let sent = || out.as_ref().is_some_and(StreamOut::sent);

        for retry in 0..max_retries {
            let mut result = one_try(req.copy(), &next, first, starts, retry).await;
            let again = match &mut result {
                Ok(outcome) => {
                    outcome.attempts = retry.saturating_add(1);
                    false
                }
                Err(failure) => {
                    failure.attempts = retry.saturating_add(1);
                    failure.error.is_retryable_by_kernel() && !sent()
                }
            };
            if !again {
                return result.map_err(|failure| final_once_sent(failure, sent()));
            }
        }
        // The last try takes the call itself: most nodes have no other, and copy nothing.
        let attempts = max_retries.saturating_add(1);
        match one_try(req, &next, first, starts, max_retries).await {
            Ok(outcome) => Ok(StepOutcome {
                attempts,
                ..outcome
            }),
            Err(failure) => Err(StepFailure {
                attempts,
                ..final_once_sent(failure, sent())
            }),
        }
    }
}

/// The failure of a step whose caller already got a piece is not tried again, now or later: the
/// caller would get the beginning twice.
fn final_once_sent(mut failure: StepFailure, sent: bool) -> StepFailure {
    if sent {
        failure.error = failure.error.with_retryable(false);
    }
    failure
}

/// One try of a step, within its contract's `timeoutMs`.
async fn one_try(
    mut call: StepCall,
    next: &Next<'_>,
    first: u32,
    starts: u32,
    retry: u32,
) -> Result<StepOutcome, StepFailure> {
    call.options.attempt = first.saturating_add(retry);
    call.options.step_starts = starts.saturating_add(retry).saturating_add(1);
    let Some(timeout_ms) = call.contract.timeout_ms else {
        return Next::new(next.layers).run(call).await;
    };
    let contract = Arc::clone(&call.contract);
    let run = Next::new(next.layers).run(call);
    match tokio::time::timeout(Duration::from_millis(timeout_ms), run).await {
        Ok(result) => result,
        Err(_) => Err(StepFailure {
            error: BlokError::timeout(&contract.id),
            attempts: 1,
        }),
    }
}
