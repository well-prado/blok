//! Execution context handed to each node call (isolated per invocation, zero shared mutable globals).

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::{BlokError, JsonSchema, NodeContract, Principal};

use crate::kv::KvStore;
use crate::plan::RunPlan;
use crate::ports::{Fence, Logger, NoopSpanSink, SpanSink, SqlGateway};
use crate::streams_source::SourceFeed;
use crate::tx::{OneCommit, TxBlock};

/// Resolved credentials map scoped strictly to one step execution (`handle -> { field -> secret }`).
pub type ResolvedConnections = BTreeMap<String, BTreeMap<String, String>>;

/// Context passed into `NodeHandler::run`.
pub struct NodeContext {
    pub contract: Arc<NodeContract>,
    pub log: Arc<dyn Logger>,
    pub connections: ResolvedConnections,
    pub run_id: Option<String>,
    /// The workflow of the run (not of a sub-workflow the step is in). None outside a run.
    pub workflow_id: Option<String>,
    /// The calling step's key in the run's journal: the same on every replay of that step.
    pub step_key: Option<String>,
    /// The attempt running this step, from 1: it grows on each in-process retry (`retries`) and
    /// each retry of its durable run (ADR 0022), so a step first reached on a retried run starts
    /// above 1.
    pub attempt: u32,
    /// How many times this step's handler has started in its run, this call included: 1 the
    /// first time. Unlike `attempt` it counts this step only, so a step first reached on a retried
    /// run sees 1, and a call that may have reached the outside world (a crash or a timeout after
    /// it began) makes every later one see 2 or more. An effect with no idempotency key at its
    /// receiver is sent only when it is 1.
    pub step_starts: u32,
    /// The project database, only for nodes whose contract declares `effects: ["db"]` (ADR 0020).
    pub sql: Option<Arc<dyn SqlGateway>>,
    /// The host's key-value store, only for nodes whose contract declares `effects: ["kv"]`
    /// (`["kv.read"]`: `get` only; ADR 0050).
    pub kv: Option<Arc<dyn KvStore>>,
    /// Where a node that listens to a broker hands its messages (`stream.source`, ADR 0061): only
    /// while the host runs it as a stream's source.
    pub source: Option<Arc<SourceFeed>>,
    /// Where the node hands its answer in pieces while it works (ADR 0071): only for a node whose
    /// contract declares `writes`, and only while a caller listens.
    pub write: Option<Arc<crate::pieces::PieceWriter>>,
    /// The W3C `traceparent` of the run's execution (ADR 0031): a call to another service sends
    /// it, so that service's run joins this trace as a child. None outside a run.
    pub traceparent: Option<String>,
    /// The instant the handler takes as now (unix ms), when a test bench fixes the clock
    /// (`"now"` in a `<name>.test.json`); None reads the host clock. Handlers see it as `ctx.now`.
    pub now_ms: Option<u64>,
    /// Takes the metrics the node measures itself (`ctx.metrics`, ADR 0072).
    pub metrics: Arc<dyn SpanSink>,
    /// Goes up once the node's run was asked to stop (BLOK-463): a node that looks at it may end
    /// its work early. None where nothing can stop the run.
    pub stop: Option<crate::StopFlag>,
}

impl std::fmt::Debug for NodeContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Deliberately omit secret values from Debug output!
        let handles: Vec<&String> = self.connections.keys().collect();
        f.debug_struct("NodeContext")
            .field("node", &self.contract.id)
            .field("run_id", &self.run_id)
            .field("connection_handles", &handles)
            .field("sql", &self.sql.is_some())
            .field("kv", &self.kv.is_some())
            .finish_non_exhaustive()
    }
}

impl NodeContext {
    pub fn new(contract: impl Into<Arc<NodeContract>>, log: Arc<dyn Logger>) -> Self {
        Self {
            contract: contract.into(),
            log,
            connections: BTreeMap::new(),
            run_id: None,
            workflow_id: None,
            step_key: None,
            attempt: 1,
            step_starts: 1,
            sql: None,
            kv: None,
            source: None,
            write: None,
            traceparent: None,
            now_ms: None,
            metrics: Arc::new(NoopSpanSink),
            stop: None,
        }
    }

    /// Produces a business error if `code` is declared in this node's contract;
    /// otherwise returns an `unexpected` bug error (`PATTERN.md` step 3) that keeps the handler's
    /// message for the server log (HTTP and MCP answer internal errors with a generic text).
    pub fn fail(&self, code: &str, message: impl Into<String>) -> BlokError {
        let message = message.into();
        if !self.contract.declares_error(code) {
            let id = &self.contract.id;
            let why = format!("{id} failed with \"{code}\", which its contract does not declare");
            let full = if message.is_empty() {
                format!("{why}.")
            } else {
                format!("{why}: {message}")
            };
            return BlokError::unexpected(full, id);
        }
        let passing = self.contract.retryable.iter().any(|c| c == code);
        BlokError::business(code, message, &self.contract.id).with_retryable(passing)
    }

    /// Reads a resolved managed connection field (e.g. `ctx.connection("stripe", "apiKey")`).
    pub fn connection(&self, handle: &str, field: &str) -> Option<&str> {
        self.connections
            .get(handle)
            .and_then(|fields| fields.get(field))
            .map(String::as_str)
    }
}

/// Optional call metadata passed across workflow-to-step invocations.
#[derive(Debug, Clone, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct CallOptions {
    pub parent: Option<String>,
    pub key: Option<String>,
    pub run_id: Option<String>,
    pub step_key_prefix: Option<String>,
    pub idempotency_key: Option<String>,
    pub runtime_kind: Option<String>,
    pub connect: BTreeMap<String, String>,
    /// The step's `sealed` connection fields (ADR 0068), still encrypted.
    pub sealed: BTreeMap<String, crate::sealed::SealedFields>,
    pub auth: Option<Principal>,
    /// The plan the run executes; the engine sets it when a workflow run starts or resumes.
    pub plan: Option<Arc<RunPlan>>,
    /// The execution's right to write the run, from its start or claim; none, no journal writes.
    pub fence: Option<Fence>,
    /// The caller retries this run itself, up to this many attempts (a queue job): the claim
    /// never takes it, and a retryable error releases it before the last attempt.
    pub caller_retries: Option<u32>,
    /// The run's key (ADR 0022): starting a run on a key an unfinished run holds fails with
    /// `run_key_busy`.
    pub run_key: Option<String>,
    /// Set for a stream's source (`Engine::call_source`): where it delivers.
    pub source: Option<Arc<SourceFeed>>,
    /// Where the pieces the call writes go while it works (ADR 0071); a step passes it on only
    /// with a `stream`.
    pub stream: Option<crate::pieces::StreamOut>,
    /// The `transaction` block the call runs in, set by the engine (ADR 0027).
    pub transaction: Option<TxBlock>,
    /// A call of a node on its own (`blokctl test`) whose `ctx.sql` writes commit or roll back
    /// with the call, as a durable step's do (ADR 0027 §4), without a journal.
    pub as_step: bool,
    /// The caller waits for the answer and hears when the call fails (an http request): a run
    /// whose one change is one commit on the project database then needs no journal (ADR 0059).
    pub caller_waits: bool,
    /// Whoever starts the run makes up for one a crash cut before its one commit (a cron, a
    /// channel), so that needs no journal though nobody waits for its answer.
    pub made_up: Option<crate::MadeUp>,
    /// The caller hears the error a run ends with, though it waits for no single commit (an agent
    /// calling a tool): an error below 500 is then an answer, not a failure to tell (ADR 0075).
    pub hears_error: bool,
    /// Set by the engine at a run's top level: the step whose failure ends it.
    pub failed_step: Option<crate::engine::FailedStep>,
    /// Set by the engine on such a run: whether its commit is behind.
    pub one_commit: Option<OneCommit>,
    /// The run's attempt (ADR 0022) from 1, 0 when unknown; `RetryTimeoutLayer` turns it into the
    /// step's own attempt, which the handler sees as `NodeContext::attempt`.
    pub attempt: u32,
    /// How many times earlier generations of the run started this step, set by the journal
    /// layer; `RetryTimeoutLayer` adds its tries to it for `NodeContext::step_starts`.
    pub step_starts: u32,
    /// Set by the journal layer and raised when the step's handler is called: a failure that
    /// leaves it down came from the host before the handler ran, so nothing was done (BLOK-261).
    pub handler_called: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The `output` the calling step declares, checked after the contract's.
    pub output: Option<Box<JsonSchema>>,
    /// The step path of the sub-workflow call this call runs inside (ADR 0035); its spans carry
    /// it as `within`, so a trace nests them under that call. None at the run's top level.
    pub within: Option<String>,
    /// The branches taken to get to this call (`Span::branch`), set by the engine.
    pub branch: Option<Arc<str>>,
    /// Set by the engine on a sub-workflow call: where its finished steps' undos go, for the
    /// calling step to take on (ADR 0035).
    pub sub_undos: Option<crate::engine::SubUndos>,
    /// How many sub-workflow calls this call runs inside (0 at the run's top level).
    pub depth: u32,
    /// A fixed instant (unix ms) the handler reads as `ctx.now` instead of the host clock: set by
    /// `blokctl test` from the test file's `"now"`, so a time-dependent node can be tested.
    pub now_ms: Option<u64>,
    /// The run's output answers again (an `Idempotency-Key`, an idempotent tool), so its end does
    /// not take away what the redactor hides in it; the caller does once it kept the answer, with
    /// `Engine::forget_answer`. The engine sets it from `run_key`, when a run resumes too.
    pub answers_again: bool,
    /// Raised when such an output hides something, so `forget_answer` is worth calling.
    pub kept_secret: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// The run that started this run with `run/start@1` (CLOUD-33): the end of this run, at its
    /// top level, signals it.
    pub parent_run: Option<String>,
    /// Set on a claimed `unwinding` run (CLOUD-35): the error that started its unwinding, which
    /// every step with effects it has not finished fails with, so the run only resumes its undos.
    pub unwinding: Option<String>,
    /// What starts the run, as its history shows it: `http`, `cron`, `queue` (see `RunFacts`).
    pub started_by: Option<&'static str>,
    /// Who started the run and what it is about: a resumed run brings its own, and the engine
    /// reads a new one's from its workflow's `tags`.
    pub facts: Option<Arc<crate::run_search::RunFacts>>,
    /// The run's tags that wait for a step (BLOK-476). Undo steps and sub-workflows do not carry it.
    pub late_tags: Option<Arc<crate::run_search::LateTags>>,
    /// Raised once the run was asked to stop (BLOK-416): the next step fails with `run_cancelled`
    /// before it starts, and the one that works sees it as `ctx.signal`. Undo steps do not carry it.
    pub cancel_seen: Option<crate::StopFlag>,
    /// The age its journal gives a run that goes on; none, a new one.
    pub age: Option<Box<crate::engine::RunAge>>,
    /// Set by the engine when the workflow has a `timeout` (BLOK-421): the next step past it fails
    /// with `run_timeout`. Undo steps do not carry it.
    pub ends: Option<Box<crate::engine::RunEnds>>,
    /// Set by the engine on what a step or a workflow with `neverStore` calls (ADR 0083): no value
    /// of it is stored nor logged.
    pub never_store: bool,
    /// Set by the engine when the run's own workflow has `neverStore`: nothing can resume it.
    pub only_try: bool,
    /// Set by the engine on a step of a resumed run whose inputs read an output that was not
    /// stored, with what stands for it: one that did not run before cannot run now.
    pub lost_input: Option<serde_json::Value>,
    /// Set by the engine on the entries of a step's `onError`: what tells their places from the ones
    /// of the workflow (`engine/decisions.rs`).
    pub inside: Option<Arc<str>>,
    /// Set by `Engine::try_out`: the run is somebody trying the workflow out (BLOK-444).
    pub trial: Option<Arc<crate::engine::Trial>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::NoopLogger;

    #[test]
    fn only_a_declared_error_the_contract_lists_as_retryable_is_retried() {
        let mut contract = NodeContract::new("pay/charge@1", JsonSchema::any(), JsonSchema::any());
        contract.errors = vec!["pay_refused".into(), "pay_unreachable".into()];
        contract.retryable = vec!["pay_unreachable".into()];
        let ctx = NodeContext::new(contract, Arc::new(NoopLogger));
        assert!(ctx.fail("pay_unreachable", "down").retryable);
        assert!(!ctx.fail("pay_refused", "no").retryable);
        let undeclared = ctx.fail("pay_other", "?");
        assert_eq!(undeclared.code, "unexpected");
    }
}
