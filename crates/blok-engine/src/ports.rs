//! Segregated Port Traits (ISP + DIP) — replaces the monolithic 299-line `RunStore` God Interface.
//!
//! Six independent persistence traits let lightweight callers run with ZERO stores,
//! durable callers plug in only `RunJournal`, and Studio/Blok Cloud plug in `TraceStore`
//! and `StudioMetadataStore`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use blok_domain::{BlokError, FailureKind, NodeContract, Principal, Span};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::NodeContext;
use crate::kept_values::StepValues;
use crate::queries::NamedQuery;
use crate::run_search::{DeletedRuns, PathStep, RunFacts, RunPage, RunRow, RunSearch, RunState};
use crate::telling::{Measure, NodeLine};

/// Core execution port implemented by every leaf node (Native Rust, N-API JS, `PyO3` Python, WASI, or gRPC).
#[async_trait]
pub trait NodeHandler: Send + Sync {
    fn contract(&self) -> &NodeContract;
    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError>;

    /// This node with other named queries, when it runs them: Studio tries a query that is still
    /// being written.
    fn with_queries(
        &self,
        queries: &Arc<BTreeMap<String, NamedQuery>>,
    ) -> Option<Arc<dyn NodeHandler>> {
        let _ = queries;
        None
    }
}

/// Port for resolving managed external connection credentials (`S10`) outside `process.env`.
///
/// `resolve_connection` answers from what the store holds now (the `env` store: values read once
/// at boot). A store that resolves per call (`db`, `cloud`; CLOUD-21) overrides
/// `resolve_for_step`, which the connection layer calls when a step starts, so it can read
/// through its cache, log the read against the step, and fail with a retryable error when the
/// store is out of reach.
#[async_trait]
pub trait SecretStore: Send + Sync {
    fn resolve_connection(&self, name: &str) -> Option<BTreeMap<String, String>>;

    /// The connection `name` for the step `reader` is about to start.
    async fn resolve_for_step(
        &self,
        name: &str,
        reader: &SecretReader,
    ) -> Result<Option<BTreeMap<String, String>>, BlokError> {
        let _ = reader;
        Ok(self.resolve_connection(name))
    }

    /// A step that got `name` failed with `unauthorized`: the service refused what the store
    /// gave. A store that can renew it does so for the next step (BLOK-414).
    async fn refused(&self, name: &str, reader: &SecretReader) {
        let _ = (name, reader);
    }
}

/// Who resolves a connection: the run and step (`ctx.stepKey`) about to start, and its node.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SecretReader {
    pub run_id: Option<String>,
    pub step: Option<String>,
    pub node: String,
}

impl SecretReader {
    /// `<run id>:<step>` as the read log and `X-Blok-Reader` name it; `node:<id>` outside a run.
    pub fn label(&self) -> String {
        match (&self.run_id, &self.step) {
            (Some(run), Some(step)) => format!("{run}:{step}"),
            (Some(run), None) => run.clone(),
            (None, Some(step)) => format!("-:{step}"),
            (None, None) => format!("node:{}", self.node),
        }
    }
}

/// Simple in-memory `SecretStore` (fed from `.blok/connections.secret.json` at boot or in tests).
#[derive(Default, Clone)]
pub struct MemorySecretStore {
    entries: BTreeMap<String, BTreeMap<String, String>>,
}

impl fmt::Debug for MemorySecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&String> = self.entries.keys().collect();
        f.debug_struct("MemorySecretStore")
            .field("connections", &keys)
            .finish()
    }
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, name: impl Into<String>, fields: BTreeMap<String, String>) {
        self.entries.insert(name.into(), fields);
    }

    /// Adds `fields` to connection `name` (the one it already holds under any case, `-` or `_`),
    /// replacing only the fields named.
    pub fn merge(&mut self, name: &str, fields: BTreeMap<String, String>) {
        let key = connection_key(name);
        let name = self
            .entries
            .keys()
            .find(|k| connection_key(k) == key)
            .cloned()
            .unwrap_or_else(|| name.to_owned());
        self.entries.entry(name).or_default().extend(fields);
    }

    /// Each connection it holds with the names of its fields, never a value.
    pub fn field_names(&self) -> BTreeMap<String, Vec<String>> {
        self.entries
            .iter()
            .map(|(name, fields)| (name.clone(), fields.keys().cloned().collect()))
            .collect()
    }

    /// The connection names it holds.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }
}

impl SecretStore for MemorySecretStore {
    fn resolve_connection(&self, name: &str) -> Option<BTreeMap<String, String>> {
        if let Some(found) = self.entries.get(name) {
            return Some(found.clone());
        }
        // `BLOK_CONN_MY_DB__URL` fills `my-db`: an environment variable cannot spell either.
        let key = connection_key(name);
        self.entries
            .iter()
            .find(|(k, _)| connection_key(k) == key)
            .map(|(_, fields)| fields.clone())
    }
}

/// A connection name as an environment variable can spell it: lower case, `-` as `_` (BLOK-59).
pub fn connection_key(name: &str) -> String {
    name.to_ascii_lowercase().replace('-', "_")
}

/// Lifecycle state of a durable workflow run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunStatus {
    Running,
    Waiting,
    Completed,
    Failed,
    Compensated,
    /// Waits its turn on a key an unfinished run holds (`run/start@1` with `onBusy: queue`); the
    /// claim makes it `running` once no open run holds the key (CLOUD-33).
    Queued,
    /// Its undo steps run (CLOUD-35): a claim resumes the unwinding, never the failed step.
    Unwinding,
    /// An undo step failed: the run needs a person, who may abandon it (CLOUD-35).
    Stuck,
    /// A `stuck` or `failed` run a person gave up on, with their reason (CLOUD-35).
    Abandoned,
    /// Stopped by a person or another run before it ended, its finished steps undone (BLOK-416).
    Cancelled,
}

impl RunStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Compensated => "compensated",
            Self::Queued => "queued",
            Self::Unwinding => "unwinding",
            Self::Stuck => "stuck",
            Self::Abandoned => "abandoned",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "running" => Some(Self::Running),
            "waiting" => Some(Self::Waiting),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "compensated" => Some(Self::Compensated),
            "queued" => Some(Self::Queued),
            "unwinding" => Some(Self::Unwinding),
            "stuck" => Some(Self::Stuck),
            "abandoned" => Some(Self::Abandoned),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// Whether the run still has something to do by itself.
    #[must_use]
    pub const fn is_open(self) -> bool {
        matches!(
            self,
            Self::Running | Self::Waiting | Self::Queued | Self::Unwinding
        )
    }

    /// Whether a queue job whose run ended so goes to the dead letters: not when somebody stopped
    /// the run.
    #[must_use]
    pub const fn fails_job(self) -> bool {
        !self.is_open() && !matches!(self, Self::Completed | Self::Cancelled)
    }

    /// Whether nothing is left to do, by the run or a person: a `stuck` run still needs one.
    #[must_use]
    pub const fn has_ended(self) -> bool {
        !self.is_open() && !matches!(self, Self::Stuck)
    }
}

/// Persistent header record for a durable workflow execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRecord {
    pub run_id: String,
    pub workflow_id: String,
    /// The `RunPlan` the run started with; `None` for runs stored before plans existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_hash: Option<String>,
    pub status: RunStatus,
    /// Trigger input: credential headers and cookies only while the run is open and only when its
    /// workflow reads them (`open_run_input`); an ended run's input loses them and every hidden key.
    pub input: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<Principal>,
    pub output: Option<Value>,
    pub error: Option<String>,
    pub wakeup_step_key: Option<String>,
    pub wakeup_at_ms: Option<u64>,
    /// At most one unfinished run holds a key (ADR 0022); signals can name the run by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_key: Option<String>,
    /// The run whose `run/start@1` step started this one (CLOUD-33): its end signals that run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    /// The run this one runs again, with its input (BLOK-417).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_of: Option<RetryOf>,
    /// Who gave the run up and why, once it is `abandoned` (CLOUD-35).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abandoned: Option<RunAbandon>,
    /// Who asked to stop the run and why (BLOK-416): set as soon as it was asked, so a run that
    /// is not `cancelled` yet is still stopping, or ended by itself first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel: Option<RunCancel>,
    /// How long it was suspended by its waits, or in line for its key (BLOK-421).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub waited_ms: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(flatten)]
    pub facts: RunFacts,
    #[serde(flatten)]
    pub lease: RunLease,
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference
const fn is_zero(ms: &u64) -> bool {
    *ms == 0
}

impl RunRecord {
    /// Whether its key is the app's own (`run/start@1`), and not a request's `Idempotency-Key`.
    #[must_use]
    pub const fn holds_business_key(&self) -> bool {
        self.run_key.is_some() && (self.parent_run_id.is_some() || self.retry_of.is_some())
    }

    /// A run the host starts by itself, `by` a trigger, with this `request.body`: any worker may
    /// claim it from `now`. Its tags are read from its input when it first runs.
    pub(crate) fn from_host(
        run_id: String,
        workflow: &str,
        by: &str,
        body: &Value,
        now: u64,
    ) -> Self {
        Self {
            run_id,
            workflow_id: workflow.to_owned(),
            plan_hash: None,
            status: RunStatus::Running,
            input: serde_json::json!({ "body": body }),
            auth: None,
            output: None,
            error: None,
            wakeup_step_key: None,
            wakeup_at_ms: None,
            run_key: None,
            parent_run_id: None,
            retry_of: None,
            abandoned: None,
            cancel: None,
            waited_ms: 0,
            created_at_ms: now,
            updated_at_ms: now,
            facts: RunFacts {
                started_by: Some(by.to_owned()),
                ..RunFacts::default()
            },
            lease: RunLease {
                next_at_ms: Some(now),
                ..RunLease::default()
            },
        }
    }
}

/// The run another one runs again, and who asked (BLOK-417).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryOf {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// A person's giving up on a run (CLOUD-35).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunAbandon {
    pub reason: String,
    /// The principal's subject, when one was signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    pub at_ms: u64,
}

/// A request to stop a run (BLOK-416).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCancel {
    pub reason: String,
    /// The principal's subject, or the run and step of the `run/cancel@1` that asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    pub at_ms: u64,
    /// Whether the steps that finished are undone.
    pub undo: bool,
}

/// A run `cancel_run` reached, as it stands after the request: `unwinding` when a claim ends it,
/// `running` when its holder does. The run named comes back in any status, reached or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelledRun {
    pub run_id: String,
    pub status: RunStatus,
    /// Whether somebody asked to stop it, now or before.
    pub asked: bool,
}

impl CancelledRun {
    /// Whether the run is `cancelled` or on its way there: not one that ended by itself or that
    /// already undoes a failure.
    #[must_use]
    pub const fn stops(&self) -> bool {
        self.asked && (self.status.is_open() || matches!(self.status, RunStatus::Cancelled))
    }

    /// The error for a request to stop a run that ended, or already undoes a failure.
    #[must_use]
    pub fn not_going(&self) -> BlokError {
        BlokError::new(
            "run_already_finished",
            format!(
                "Run \"{}\" is {}: only a run still going forward can be cancelled.",
                self.run_id,
                self.status.as_str()
            ),
            "run/cancel@1",
            blok_domain::ErrorCategory::Conflict,
        )
        .with_http_status(409)
    }
}

/// Who runs a run and until when (ADR 0022): a run is its own queue entry. A worker claims it
/// when `next_at_ms` is past and the lease is empty or expired; the holder renews the lease.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunLease {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Bumped by every claim; the fence of a run's writes from P0-5 on.
    #[serde(default)]
    pub generation: u64,
    /// Attempts since the run last suspended.
    #[serde(default)]
    pub attempt: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_until_ms: Option<u64>,
    /// When a worker may claim the run: its wake-up, or the retry if its holder dies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at_ms: Option<u64>,
}

/// Appended to the journal key of what failed for good (a step, an item, a block, a wait), for its
/// error: it stands while the run is open (BLOK-752). No step name holds a `~`.
pub const FAILED_FOR_GOOD: &str = "~failed";

/// ADR 0022 default length of a run's lease; the holder renews it every third.
pub const RUN_LEASE_MS: u64 = 30_000;

/// ADR 0022 default attempts of a run whose failing step's contract sets no `retries`.
pub const RUN_MAX_ATTEMPTS: u64 = 5;

/// A run (or job) started over and over with no attempt ever recording how it ended (BLOK-250).
pub const CODE_RUN_NEVER_ENDED: &str = "run_never_ended";
/// Attempts a run gets past its allowance, for those cut short by a deploy or a crash.
const LOST_ATTEMPTS: u64 = 5;
/// Attempts its undos then get, before it is left to a person.
const UNWIND_ATTEMPTS: u64 = 3;

/// What to do with a run at its `attempt`th start when its errors allow `max` attempts. An error
/// is counted and ends the run by itself; only an attempt that died without a word (the process
/// was killed, the run's plan is gone) gets past `max`, and would come back forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextAttempt {
    Run,
    /// Start no step with effects any more: undo what finished and fail.
    Unwind,
    /// The undoing died too: end it here.
    GiveUp,
}

pub const fn next_attempt(attempt: u64, max: u64) -> NextAttempt {
    let unwind_after = max.saturating_add(LOST_ATTEMPTS);
    if attempt <= unwind_after {
        NextAttempt::Run
    } else if attempt <= unwind_after.saturating_add(UNWIND_ATTEMPTS) {
        NextAttempt::Unwind
    } else {
        NextAttempt::GiveUp
    }
}

/// The error of a run that [`next_attempt`] stops; `last` is the last one it recorded.
pub fn run_never_ended(id: &str, attempt: u64, last: Option<&str>) -> BlokError {
    let last = last.map_or_else(String::new, |e| format!(" Its last recorded error: {e}"));
    BlokError::new(
        CODE_RUN_NEVER_ENDED,
        format!(
            "\"{id}\" was started {attempt} times and never ended: a step may be killing the process (out of memory).{last}"
        ),
        "engine",
        blok_domain::ErrorCategory::Internal,
    )
    .with_retryable(false)
}

/// Starting a run on a key that an unfinished run holds.
pub const CODE_RUN_KEY_BUSY: &str = "run_key_busy";
/// An `event` wait whose timeout passed before its signal came.
pub const CODE_WAIT_TIMEOUT: &str = "wait_timeout";
/// A signal for a run that does not exist or has finished.
pub const CODE_RUN_NOT_FOUND: &str = "run_not_found";

/// The error for a run started on `key` while an unfinished run holds it.
pub fn run_key_busy(key: &str, node: &str) -> BlokError {
    BlokError::new(
        CODE_RUN_KEY_BUSY,
        format!("An unfinished run holds the key \"{key}\"."),
        node,
        blok_domain::ErrorCategory::Conflict,
    )
    .with_retryable(false)
}

/// Where a signal goes: a run by id, or the unfinished run that holds a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalTarget {
    Run(String),
    Key(String),
}

/// A signal a wait took: its payload and when it arrived.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Signal {
    pub payload: Value,
    pub at_ms: u64,
}

impl SignalTarget {
    /// Whether this is the run's id or its key, open or not.
    #[must_use]
    pub fn names(&self, run: &RunRecord) -> bool {
        match self {
            Self::Run(id) => &run.run_id == id,
            Self::Key(key) => run.run_key.as_ref() == Some(key),
        }
    }

    /// The error for a request to stop a run that is not there.
    pub fn not_cancellable(&self) -> BlokError {
        let message = match self {
            Self::Run(id) => format!("There is no durable run \"{id}\" to cancel."),
            Self::Key(key) => format!("No unfinished run holds the key \"{key}\"."),
        };
        let node = "run/cancel@1";
        BlokError::new(
            CODE_RUN_NOT_FOUND,
            message,
            node,
            blok_domain::ErrorCategory::NotFound,
        )
        .with_http_status(404)
    }

    /// The error for a signal no unfinished run takes.
    pub fn not_found(&self) -> BlokError {
        let (what, id) = match self {
            Self::Run(id) => ("run", id),
            Self::Key(key) => ("run with key", key),
        };
        BlokError::new(
            CODE_RUN_NOT_FOUND,
            format!("No unfinished {what} \"{id}\" to signal."),
            "run/signal",
            blok_domain::ErrorCategory::NotFound,
        )
    }
}

/// The ADR 0022 base backoff of attempt `n`, `min(2^n, 600)` s, in ms; `run_backoff_ms` jitters it.
#[must_use]
pub fn run_backoff_base_ms(attempt: u64) -> u64 {
    if attempt >= 10 {
        600_000
    } else {
        1_000 << attempt
    }
}

/// The ADR 0022 backoff of attempt `n`: `min(2^n, 600) s × random(0.5..1)`, in ms.
#[must_use]
pub fn run_backoff_ms(attempt: u64) -> u64 {
    run_backoff_base_ms(attempt) * jitter_permille() / 1_000
}

/// A random factor in 500..1000 (thousandths), from the hasher keys std seeds per process.
#[must_use]
pub fn jitter_permille() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    500 + std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
        % 500
}

/// Durable compensation entry persisted when a step with `undo` completes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoEntry {
    pub seq: u64,
    pub step_key: String,
    pub payload: Value,
}

/// The right to write a run (ADR 0022): the generation its holder got from the start or the
/// claim. A store refuses a write whose generation is no longer the run's with `lease_lost`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Fence {
    pub run_id: String,
    pub generation: u64,
}

/// What a run's journal records besides step outputs (ADR 0022). A step's success is its step
/// row, which `list_events` returns as `succeeded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunEventKind {
    /// Written before a step with effects runs.
    Started,
    Succeeded,
    Failed,
    UndoStarted,
    UndoFinished,
    UndoFailed,
    /// A step was still unfinished past its `deadline` (CLOUD-34); detail: the due time (ms).
    DeadlineMissed,
    /// A step that missed its deadline finished after all.
    DeadlineResolved,
    /// The host refused the step before its handler was called (a spent budget, a connection
    /// that is missing): this generation's `started` is not a start (BLOK-261). Detail: the code.
    NotRun,
}

impl RunEventKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::UndoStarted => "undo_started",
            Self::UndoFinished => "undo_finished",
            Self::UndoFailed => "undo_failed",
            Self::DeadlineMissed => "deadline_missed",
            Self::DeadlineResolved => "deadline_resolved",
            Self::NotRun => "not_run",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        Some(match raw {
            "started" => Self::Started,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "undo_started" => Self::UndoStarted,
            "undo_finished" => Self::UndoFinished,
            "undo_failed" => Self::UndoFailed,
            "deadline_missed" => Self::DeadlineMissed,
            "deadline_resolved" => Self::DeadlineResolved,
            "not_run" => Self::NotRun,
            _ => return None,
        })
    }
}

/// One entry of a run's append-only history, fenced by its own run and generation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunEvent {
    pub run_id: String,
    pub generation: u64,
    pub step_key: String,
    pub kind: RunEventKind,
    pub at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// A step of an open run past its `deadline`, as `take_overdue_deadlines` hands it out once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OverdueDeadline {
    pub run_id: String,
    pub step_key: String,
    pub due_at_ms: u64,
}

/// A run that failed for good, got stuck or is late, until a worker told the workflows that hear
/// about it (`trigger.runs`, ADR 0075).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunFailure {
    pub run_id: String,
    pub kind: FailureKind,
    pub workflow_id: String,
    /// The key of the step it failed in; empty when none is known.
    pub step: String,
    pub node: String,
    pub code: String,
    /// Without what the project hides.
    pub message: String,
    pub attempt: u64,
    pub started_at_ms: u64,
    pub at_ms: u64,
}

impl RunFailure {
    /// A run has one failure of each kind.
    #[must_use]
    pub fn key(&self) -> (String, FailureKind) {
        (self.run_id.clone(), self.kind)
    }

    /// What failures alike share: the workflow, the kind, the node and the code.
    #[must_use]
    pub fn group(&self) -> (String, FailureKind, String, String) {
        let owned = |text: &String| text.clone();
        let (node, code) = (owned(&self.node), owned(&self.code));
        (owned(&self.workflow_id), self.kind, node, code)
    }
}

/// A failure a worker took to tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotedFailure {
    pub failure: RunFailure,
    /// Its run's, when it kept a journal.
    pub run_status: Option<RunStatus>,
    /// When one like it was last told.
    pub last_told_ms: Option<u64>,
}

/// What became of a failure a worker took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureEnd {
    Told(u64),
    /// To be taken again at this time.
    Later(u64),
    /// The run ended well after all.
    Dropped,
}

/// Segregated Port 1/6: DBOS-style durable workflow run & step memoization journal.
///
/// Every write takes the writer's `Fence` and fails with `lease_lost` when the run has moved to
/// another generation. Step rows are first-write-wins: a second write of a key keeps the first.
#[async_trait]
pub trait RunJournal: Send + Sync {
    /// Creates the run, or reopens it and takes its lease when the lease is free or expired.
    /// Returns the lease as stored: the caller holds the run when it is the owner.
    async fn start_run(&self, record: &RunRecord) -> Result<RunLease, BlokError>;
    async fn get_run(&self, run_id: &str) -> Result<Option<RunRecord>, BlokError>;
    /// Creates a child run (CLOUD-33) unless one with its id exists, which it leaves as it is:
    /// a parent's replay starts no second child. `false` when it existed. A key an open run holds
    /// fails with `run_key_busy`, unless the record is `queued`.
    async fn start_child(&self, record: &RunRecord) -> Result<bool, BlokError> {
        if self.get_run(&record.run_id).await?.is_some() {
            return Ok(false);
        }
        self.start_run(record).await?;
        Ok(true)
    }
    /// Keeps tags a run got from a step that ended (BLOK-476), over the ones it has of the same
    /// names: a step that ran again after a crash may have given another value.
    async fn tag_run(
        &self,
        _run_id: &str,
        _tags: &BTreeMap<String, String>,
    ) -> Result<(), BlokError> {
        Ok(())
    }
    async fn complete_run(
        &self,
        fence: &Fence,
        status: RunStatus,
        output: Option<&Value>,
        error: Option<&str>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError>;
    async fn get_step(&self, run_id: &str, step_key: &str) -> Result<Option<Value>, BlokError>;
    /// The failures that stand (`FAILED_FOR_GOOD`), all of them, and the steps the run finished, as many as fit in `max_bytes`, the oldest first where the store knows their age: what a resumed run
    /// reads at once instead of one by one. One missing here is asked for with `get_step`, so a
    /// store without a cheap way may answer none.
    async fn finished_steps(
        &self,
        _run_id: &str,
        _max_bytes: u64,
    ) -> Result<Vec<(String, Value)>, BlokError> {
        Ok(Vec::new())
    }
    async fn save_step(
        &self,
        fence: &Fence,
        step_key: &str,
        output: &Value,
    ) -> Result<(), BlokError>;
    /// Several steps at once, oldest first (the SQL store writes them in one statement).
    async fn save_steps(&self, fence: &Fence, steps: &[(String, Value)]) -> Result<(), BlokError> {
        for (step_key, output) in steps {
            self.save_step(fence, step_key, output).await?;
        }
        Ok(())
    }
    /// The run's last steps, then its end (on Postgres, one statement). As `complete_run` does, an
    /// end that is not `Completed` takes the run's `FAILED_FOR_GOOD` rows with it, in one commit: a
    /// run started again tries those steps again.
    async fn complete_run_with_steps(
        &self,
        fence: &Fence,
        steps: &[(String, Value)],
        status: RunStatus,
        output: Option<&Value>,
        error: Option<&str>,
        updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        self.save_steps(fence, steps).await?;
        self.complete_run(fence, status, output, error, updated_at_ms)
            .await
    }
    async fn record_undo(
        &self,
        fence: &Fence,
        step_key: &str,
        payload: &Value,
    ) -> Result<(), BlokError>;
    async fn list_undos(&self, run_id: &str) -> Result<Vec<UndoEntry>, BlokError>;
    /// Suspends the run until `wakeup_at_ms` (`None`: until resumed): status `waiting`,
    /// `next_at_ms` the wake-up, lease released, `attempt` back to 0. A compare-and-set: when a
    /// signal named in `events` is waiting for the run, it wakes now (`updated_at_ms`) instead.
    async fn schedule_wakeup(
        &self,
        fence: &Fence,
        step_key: &str,
        wakeup_at_ms: Option<u64>,
        updated_at_ms: u64,
        events: &[String],
    ) -> Result<(), BlokError>;
    /// Claims up to `limit` runs in status `running` or `waiting` whose `next_at_ms` is past and
    /// whose lease is empty or expired, in one statement: sets the owner and the lease until
    /// `now_ms + lease_ms`, bumps `generation` and `attempt`, sets status `running`, and writes the
    /// backoff of the attempt into `next_at_ms`, the retry if this attempt dies without a write.
    async fn claim_runs(
        &self,
        worker: &str,
        now_ms: u64,
        lease_ms: u64,
        limit: u32,
    ) -> Result<Vec<RunRecord>, BlokError>;
    /// Records a signal for an unfinished run and wakes the run if it waits, in one atomic write.
    /// A `dedupe_key` the run already holds is ignored, even once that run has ended: the sender may
    /// have lost the first answer. By key this counts over every run of the key, so a later run never
    /// gets a signal an earlier one took (BLOK-227). Returns the id of the run that has the signal.
    async fn signal(
        &self,
        target: &SignalTarget,
        _name: &str,
        _payload: &Value,
        _dedupe_key: &str,
        _at_ms: u64,
    ) -> Result<String, BlokError> {
        Err(target.not_found())
    }
    /// The signal `name` that wait `step_key` takes: the one it took before, else the oldest
    /// one no wait took, now its own. `None` when there is none.
    async fn take_signal(
        &self,
        _fence: &Fence,
        _name: &str,
        _step_key: &str,
    ) -> Result<Option<Signal>, BlokError> {
        Ok(None)
    }
    /// Drops the lease of a run that will try again, recording the error that stopped this
    /// attempt. `next_at_ms` stays (the retry the claim wrote, or none for a caller's retries),
    /// unless the error asked to wait until `not_before_ms` and that is later (BLOK-262).
    /// A store without it lets the lease expire.
    async fn release_run(
        &self,
        _fence: &Fence,
        _error: &str,
        _updated_at_ms: u64,
        _not_before_ms: Option<u64>,
    ) -> Result<(), BlokError> {
        Ok(())
    }
    /// Replaces the stored input of a run that has ended (completed, failed, compensated or
    /// abandoned) with
    /// `input`, its sensitive values hidden (ADR 0030, addendum); an open run keeps its input,
    /// which a resume reads. Stores that keep nothing at rest may ignore it.
    async fn redact_finished_input(&self, _run_id: &str, _input: &Value) -> Result<(), BlokError> {
        Ok(())
    }
    /// The signals the run's waits took, by the wait's step key: which wait passed, and with what.
    async fn taken_signals(&self, _run_id: &str) -> Result<Vec<(String, Signal)>, BlokError> {
        Ok(Vec::new())
    }
    /// What the run stored besides its input, for `redact_finished`.
    async fn stored_values(&self, _run_id: &str) -> Result<RunValues, BlokError> {
        Ok(RunValues::default())
    }
    /// Replaces the values named in `values` of a run that has ended, and its children's outputs
    /// (BLOK-310). An open run, or an open child, keeps what its replay reads.
    async fn redact_finished(&self, _run_id: &str, _values: &RunValues) -> Result<(), BlokError> {
        Ok(())
    }
    /// Extends the lease of a running run the fence still holds; `false` when it holds none.
    async fn renew_lease(&self, _fence: &Fence, _until_ms: u64) -> Result<bool, BlokError> {
        Ok(false)
    }
    /// Appends an event, insert-or-ignore, fenced by the event's own run and generation.
    async fn append_event(&self, _event: &RunEvent) -> Result<(), BlokError> {
        Ok(())
    }
    /// The deferred `steps`, then the `started` event of the step that may have used them (on
    /// Postgres, one statement). With `flush` false the store may leave them to the next write that
    /// reaches the disk: right for a step whose only effects are writes to this same database, which
    /// a crash that loses the event also loses.
    async fn start_step(
        &self,
        steps: &[(String, Value)],
        event: &RunEvent,
        _flush: bool,
    ) -> Result<(), BlokError> {
        if !steps.is_empty() {
            let fence = Fence {
                run_id: event.run_id.clone(),
                generation: event.generation,
            };
            self.save_steps(&fence, steps).await?;
        }
        self.append_event(event).await
    }
    /// How many generations of the run started step `step_key` and may have acted: its `started`
    /// events, each committed apart from the step (ADR 0022), without those whose generation
    /// recorded a failure named in `settled` (the contract's `nothingDone`, BLOK-259) or that
    /// its handler was never called (`not_run`, BLOK-261). Read from `list_events` unless the
    /// store counts.
    async fn count_step_starts(
        &self,
        run_id: &str,
        step_key: &str,
        settled: &[String],
    ) -> Result<u32, BlokError> {
        let events = self.list_events(run_id).await?;
        let of_step = || events.iter().filter(|e| e.step_key == step_key);
        let did_nothing = |generation: u64| {
            of_step().any(|e| {
                let refused = e.kind == RunEventKind::Failed
                    && e.detail.as_ref().is_some_and(|code| settled.contains(code));
                e.generation == generation && (refused || e.kind == RunEventKind::NotRun)
            })
        };
        let started = of_step()
            .filter(|e| e.kind == RunEventKind::Started && !did_nothing(e.generation))
            .count();
        Ok(u32::try_from(started).unwrap_or(u32::MAX))
    }

    /// The run's events with its stored steps as `succeeded`, oldest first.
    async fn list_events(&self, _run_id: &str) -> Result<Vec<RunEvent>, BlokError> {
        Ok(Vec::new())
    }
    /// Stores a run plan's JSON under its hash; storing it again renews its age once a day
    /// (ADR 0029). A store without plans keeps
    /// today's behaviour: runs replay the workflow loaded now.
    async fn put_plan(
        &self,
        _plan_hash: &str,
        _workflow_id: &str,
        _plan_json: &str,
    ) -> Result<(), BlokError> {
        Ok(())
    }
    async fn get_plan(&self, _plan_hash: &str) -> Result<Option<String>, BlokError> {
        Ok(None)
    }
    /// Moves the run to `unwinding` with the error that started it (CLOUD-35): a claim of it
    /// then resumes its undos instead of running the failed step again. A store without it
    /// keeps the run `running`.
    async fn begin_unwind(
        &self,
        _fence: &Fence,
        _error: &str,
        _updated_at_ms: u64,
    ) -> Result<(), BlokError> {
        Ok(())
    }
    /// Gives up on a `stuck` or `failed` run (CLOUD-35); `false` when the run is not one.
    async fn abandon_run(&self, _run_id: &str, _abandon: &RunAbandon) -> Result<bool, BlokError> {
        Ok(false)
    }
    /// Stops a run and every unfinished run it started, at any depth (BLOK-416), in one atomic
    /// write; the run comes first in the answer, then the ones the request reached now. A run
    /// nobody executes becomes `unwinding` with the error `run_cancelled` and due now, its
    /// generation moved on. A run under way keeps its holder, whose
    /// next `started` event is refused with `run_cancelled`, and whose suspension or release
    /// leaves the run `unwinding` and due. A run that ended, or was asked to stop before, stays as
    /// it is. By key: the unfinished run that holds it, else the first in line for it.
    /// With `once`, `cancel.by` names one request: by key it answers the run it stopped before,
    /// never the next one to hold the key.
    async fn cancel_run(
        &self,
        target: &SignalTarget,
        _cancel: &RunCancel,
        _once: bool,
    ) -> Result<Vec<CancelledRun>, BlokError> {
        Err(target.not_cancellable())
    }
    /// Asks the runs a run started, at any depth, to stop as `cancel_run` does, and not the run
    /// itself: it went past its `timeout` (BLOK-421).
    async fn cancel_children(&self, _run_id: &str, _cancel: &RunCancel) -> Result<(), BlokError> {
        Ok(())
    }
    /// Whether the run `fence` holds was asked to stop.
    async fn cancel_asked(&self, _fence: &Fence) -> Result<bool, BlokError> {
        Ok(false)
    }
    /// Records that step `step_key` is due by `due_at_ms` (CLOUD-34), unless it already is: a
    /// replay keeps the time the run first reached the step. A store without it never alerts.
    async fn open_deadline(
        &self,
        _fence: &Fence,
        _step_key: &str,
        _due_at_ms: u64,
    ) -> Result<(), BlokError> {
        Ok(())
    }
    /// Clears the deadline of a step that finished; `true` when it had alerted already.
    async fn close_deadline(&self, _fence: &Fence, _step_key: &str) -> Result<bool, BlokError> {
        Ok(false)
    }
    /// Marks up to `limit` deadlines of open runs that passed `now_ms` and never alerted as
    /// alerted, and returns them: each alerts once, whichever worker takes it.
    async fn take_overdue_deadlines(
        &self,
        _now_ms: u64,
        _limit: u32,
    ) -> Result<Vec<OverdueDeadline>, BlokError> {
        Ok(Vec::new())
    }
    /// Keeps a failure until a worker tells it (ADR 0075). One not told yet stays as it is; one
    /// told before starts over, as its run failed again.
    async fn note_failure(&self, _failure: &RunFailure) -> Result<(), BlokError> {
        Ok(())
    }
    /// Takes up to `limit` failures due at `now_ms`, oldest first, which no other worker gets
    /// before `until_ms`.
    async fn take_failures(
        &self,
        _now_ms: u64,
        _until_ms: u64,
        _limit: u32,
    ) -> Result<Vec<NotedFailure>, BlokError> {
        Ok(Vec::new())
    }
    async fn settle_failures(
        &self,
        _failures: &[(String, FailureKind)],
        _end: FailureEnd,
    ) -> Result<(), BlokError> {
        Ok(())
    }
}

/// Segregated Port 2/6: cross-runtime-safe idempotency cache (`S9 §8`: includes `runtime_kind` in key).
#[async_trait]
pub trait IdempotencyStore: Send + Sync {
    async fn get(
        &self,
        workflow: &str,
        step_id: &str,
        runtime_kind: &str,
        key: &str,
        now_ms: u64,
    ) -> Result<Option<Value>, BlokError>;

    #[allow(clippy::too_many_arguments)]
    async fn set(
        &self,
        workflow: &str,
        step_id: &str,
        runtime_kind: &str,
        key: &str,
        value: &Value,
        ttl_ms: Option<u64>,
        now_ms: u64,
    ) -> Result<(), BlokError>;

    async fn purge_expired(&self, now_ms: u64) -> Result<u64, BlokError>;
}

/// Segregated Port 3/6: distributed concurrency leases (also powers distributed cron locks).
#[async_trait]
pub trait ConcurrencyLeaseStore: Send + Sync {
    async fn acquire(
        &self,
        scope: &str,
        key: &str,
        limit: u32,
        owner_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<bool, BlokError>;

    async fn release(&self, scope: &str, key: &str, owner_id: &str) -> Result<(), BlokError>;
    async fn purge_expired(&self, now_ms: u64) -> Result<u64, BlokError>;
    async fn active_count(&self, scope: &str, key: &str, now_ms: u64) -> Result<u32, BlokError>;
}

/// What a dead letter keeps of the error its run stored (`[code] (node): message`).
#[must_use]
pub fn run_error(stored: Option<&str>) -> Value {
    let error = crate::engine::unwound_error(stored.unwrap_or("the run did not complete"));
    serde_json::json!({ "code": error.code, "message": error.message })
}

/// Queue dispatch item lifecycle state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DispatchStatus {
    #[default]
    Pending,
    Claimed,
    /// Its run waits (a `wait`, a child run): nobody claims it, and it ends with its run.
    Waiting,
    Completed,
}

impl DispatchStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Claimed => "claimed",
            Self::Waiting => "waiting",
            Self::Completed => "completed",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(Self::Pending),
            "claimed" => Some(Self::Claimed),
            "waiting" => Some(Self::Waiting),
            "completed" => Some(Self::Completed),
            _ => None,
        }
    }
}

/// Outbox / durable worker dispatch item.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchItem {
    pub id: String,
    pub queue: String,
    pub payload: Value,
    pub status: DispatchStatus,
    pub claimed_by: Option<String>,
    pub lease_until_ms: Option<u64>,
    pub attempts: u32,
    pub created_at_ms: u64,
    /// Not claimed before this time (`delay`, `runAt`, or a retry's backoff).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_after_ms: Option<u64>,
    /// 0 to 9, higher first, on a queue with dead letters (ADR 0051).
    #[serde(default)]
    pub priority: i16,
    /// Never handed out after this time; it goes to the dead letters as `expired`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    /// Overrides the queue trigger's `maxAttempts` for this message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u32>,
}

/// Why a message left its queue for the dead letters (ADR 0051).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeadReason {
    /// Its run failed with an error that is not retryable.
    Failed,
    /// Its run failed with a retryable error on its last attempt.
    AttemptsExhausted,
    /// Its `expires_at_ms` passed before a consumer took it.
    Expired,
}

impl DeadReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::AttemptsExhausted => "attempts_exhausted",
            Self::Expired => "expired",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw {
            "failed" => Some(Self::Failed),
            "attempts_exhausted" => Some(Self::AttemptsExhausted),
            "expired" => Some(Self::Expired),
            _ => None,
        }
    }
}

/// A message in `blok_dispatch_dead`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeadLetter {
    pub item: DispatchItem,
    pub reason: DeadReason,
    /// The error the last run ended with (`{code, message}`), none for `expired`.
    pub error: Option<Value>,
    pub dead_at_ms: u64,
}

/// What a queue holds now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueStats {
    pub queue: String,
    /// Pending and due.
    pub ready: u64,
    /// Pending, waiting for `run_after_ms` (delay or backoff).
    pub delayed: u64,
    /// Claimed by a consumer, or waiting with its run.
    pub running: u64,
    pub dead: u64,
    /// Age of the oldest due message, if any.
    pub oldest_ready_ms: Option<u64>,
}

/// Segregated Port 4/6: durable queue / outbox dispatch with leases and heartbeats.
#[async_trait]
pub trait DispatchStore: Send + Sync {
    async fn enqueue(&self, item: &DispatchItem) -> Result<(), BlokError>;
    async fn claim_next(
        &self,
        queue: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<Option<DispatchItem>, BlokError>;
    async fn heartbeat(
        &self,
        id: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<bool, BlokError>;
    async fn release_claim(&self, id: &str, worker_id: &str) -> Result<bool, BlokError>;
    async fn complete(&self, id: &str, worker_id: &str) -> Result<bool, BlokError>;

    /// Queue model 2 (ADR 0051): the due, unexpired message of `queue` with the highest
    /// `priority`, oldest first; on Postgres one `FOR UPDATE SKIP LOCKED` statement.
    async fn claim_ranked(
        &self,
        queue: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
    ) -> Result<Option<DispatchItem>, BlokError>;
    /// Up to `max` messages at once, in the order [`Self::claim_ranked`] would hand them out: fewer
    /// than `max` means the queue has no other one ready. Postgres takes them in one statement.
    async fn claim_ranked_many(
        &self,
        queue: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
        max: usize,
    ) -> Result<Vec<DispatchItem>, BlokError> {
        let mut items = Vec::new();
        while items.len() < max {
            match self.claim_ranked(queue, worker_id, lease_ms, now_ms).await {
                Ok(Some(item)) => items.push(item),
                Ok(None) => break,
                // What is claimed already must run; the next claim meets the error again.
                Err(_) if !items.is_empty() => break,
                Err(error) => return Err(error),
            }
        }
        Ok(items)
    }
    /// Up to `max` messages of a fair queue (ADR 0063), in turns between its groups, lanes and keys
    /// and under their limits, and whether there may be more right now. A store without fair
    /// queues claims by priority.
    async fn claim_fair(
        &self,
        queue: &str,
        worker_id: &str,
        lease_ms: u64,
        now_ms: u64,
        max: usize,
    ) -> Result<(Vec<DispatchItem>, bool), BlokError> {
        let items = self
            .claim_ranked_many(queue, worker_id, lease_ms, now_ms, max)
            .await?;
        let more = items.len() == max;
        Ok((items, more))
    }
    /// Says that a workflow of this app runs the fair queue, and brings the messages queued
    /// before it was fair under its limits.
    async fn adopt_fair(&self, _queue: &str) -> Result<(), BlokError> {
        Ok(())
    }
    /// Gives a claimed message back, not to be claimed before `run_after_ms` (a retry's
    /// backoff), with the error its run ended with.
    async fn retry_later(
        &self,
        id: &str,
        worker_id: &str,
        run_after_ms: u64,
        error: &Value,
    ) -> Result<bool, BlokError>;
    /// Moves a claimed message to the dead letters, in one transaction.
    async fn dead_letter(
        &self,
        id: &str,
        worker_id: &str,
        reason: DeadReason,
        error: &Value,
        now_ms: u64,
    ) -> Result<bool, BlokError>;
    /// Puts a claimed message aside while its run (`job:<id>`) waits: it is not handed out again,
    /// and `settle_waiting` ends it.
    async fn wait_for_run(&self, id: &str, worker_id: &str) -> Result<bool, BlokError>;
    /// Ends the messages of `queue` whose run ended since they were put aside: done when it
    /// completed (or is gone), else a dead letter with the run's error. How many still wait.
    async fn settle_waiting(&self, queue: &str, now_ms: u64) -> Result<u64, BlokError>;
    /// Moves the pending messages of `queue` past their `expires_at_ms` to the dead letters.
    async fn expire(&self, queue: &str, now_ms: u64) -> Result<u64, BlokError>;
    /// The newest dead letters, of one queue or of all.
    async fn dead_letters(
        &self,
        queue: Option<&str>,
        limit: u32,
    ) -> Result<Vec<DeadLetter>, BlokError>;
    /// Puts a dead letter back on its queue as a new message (attempts 0, due now).
    async fn redrive(&self, id: &str, now_ms: u64) -> Result<bool, BlokError>;
    /// Depth of every queue that holds a live or dead message.
    async fn queue_stats(&self, now_ms: u64) -> Result<Vec<QueueStats>, BlokError>;
}

/// Persisted top-level execution summary for Studio / Blok Cloud.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceRun {
    pub run_id: String,
    pub workflow_id: String,
    pub ok: bool,
    pub error_code: Option<String>,
    pub duration_ms: f64,
    pub started_at_ms: u64,
    /// The W3C trace the run belongs to (32 lowercase hex): the incoming `traceparent`'s, else
    /// the one derived from its run id. `None` on runs saved before it was kept (CLOUD-15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    /// The span the run's first execution was a child of (16 lowercase hex): the incoming
    /// `traceparent`'s span, which may belong to an outside service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    #[serde(flatten)]
    pub facts: RunFacts,
}

/// A span an outside (non-BLOK) service sent over OTLP (CLOUD-15), kept by trace id next to the
/// runs' own spans so Studio draws one tree across both.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSpan {
    /// 32 lowercase hex.
    pub trace_id: String,
    /// 16 lowercase hex.
    pub span_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    /// The resource's `service.name`.
    pub service: String,
    pub name: String,
    /// OTLP span kind: 0 unspecified, 1 internal, 2 server, 3 client, 4 producer, 5 consumer.
    pub kind: u8,
    pub start_unix_nano: u64,
    pub end_unix_nano: u64,
    /// OTLP status code: 0 unset, 1 ok, 2 error.
    pub status_code: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    /// The span's attributes, flattened to `key: value`.
    #[serde(default)]
    pub attributes: serde_json::Map<String, Value>,
    /// When this host received it, which retention ages it by.
    pub received_at_ms: u64,
}

/// The code `TraceStore::save_external_spans` answers on a store that keeps no outside spans.
pub const CODE_EXTERNAL_SPANS_UNSUPPORTED: &str = "external_spans_unsupported";

/// Persisted execution span linked to a `TraceRun`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceSpan {
    pub run_id: String,
    pub span: Span,
    pub recorded_at_ms: u64,
    /// What the app keeps of the call's values (`keepValues`), its secrets already hidden. The
    /// Studio API's v1 answers them; the span's own JSON does not carry them.
    #[serde(skip)]
    pub values: Option<Box<StepValues>>,
}

/// Upper bounds of the duration buckets, in milliseconds: fine below 100 ms for p99 of fast
/// steps, wide enough above for a PSP call that hangs for 30 s. From 250 ms to 5 s, where a limit
/// on the p95 usually sits, no bound is more than half above the one before it: a percentile is
/// spread evenly inside its bucket, and a wide one put it far too high (BLOK-526). `/metrics` and
/// the table `blok_run_durations` use the same ones.
pub const DURATION_BOUNDS_MS: [f64; 19] = [
    1.0, 2.5, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 350.0, 500.0, 750.0, 1_000.0, 1_500.0, 2_000.0,
    2_500.0, 3_500.0, 5_000.0, 10_000.0, 30_000.0,
];

/// The bucket `ms` falls in: the first whose bound it does not pass, or the one after them all.
pub fn duration_bucket(ms: f64) -> usize {
    DURATION_BOUNDS_MS
        .iter()
        .position(|bound| ms <= *bound)
        .unwrap_or(DURATION_BOUNDS_MS.len())
}

/// Query filter for `TraceStore::query_runs`.
#[derive(Debug, Clone, Default)]
pub struct TraceQuery {
    pub workflow_id: Option<String>,
    pub ok: Option<bool>,
    /// One run by id: a run that needed no journal is found only here.
    pub run_id: Option<String>,
    /// The runs of one W3C trace (`TraceRun::trace_id`).
    pub trace_id: Option<String>,
    pub limit: u32,
}

/// Segregated Port 5/6: trace & span storage for Studio / observability.
#[async_trait]
pub trait TraceStore: Send + Sync {
    async fn save_run(&self, run: &TraceRun) -> Result<(), BlokError>;
    async fn save_span(&self, span: &TraceSpan) -> Result<(), BlokError>;
    /// Saves a run that was never journaled, with all its spans: nothing else is ever saved under
    /// its id, so a store can write it at once, and may leave out some when they come too fast.
    async fn save_whole_run(&self, run: TraceRun, spans: Vec<TraceSpan>) -> Result<(), BlokError> {
        crate::run_trace::save_apart(self, &run, &spans).await
    }
    async fn query_runs(&self, query: &TraceQuery) -> Result<Vec<TraceRun>, BlokError>;
    async fn get_spans(&self, run_id: &str) -> Result<Vec<TraceSpan>, BlokError>;
    /// The runs `search` finds, newest first, with their state now: the ones with a journal and
    /// the ones only this history has (BLOK-423). A store that cannot search refuses with
    /// `run_search_unsupported`, as it does the three below.
    async fn search_runs(&self, search: &RunSearch) -> Result<RunPage, BlokError> {
        let _ = search;
        Err(no_run_search())
    }
    /// How many runs `search` finds in each state, whatever its page and limit.
    async fn count_runs(&self, search: &RunSearch) -> Result<BTreeMap<RunState, u64>, BlokError> {
        let _ = search;
        Err(no_run_search())
    }
    /// The steps each of `runs` did, by its id, for the small drawing of its path in a list.
    async fn run_paths(
        &self,
        runs: &[RunRow],
    ) -> Result<BTreeMap<String, Vec<PathStep>>, BlokError> {
        let _ = runs;
        Err(no_run_search())
    }
    /// Deletes the runs named, with all that was kept of them: only the ended ones that nothing
    /// may still ask for (`KeptWhy`).
    async fn delete_runs(&self, run_ids: &[String], now_ms: u64) -> Result<DeletedRuns, BlokError> {
        let _ = (run_ids, now_ms);
        Err(no_run_search())
    }
    /// Keeps spans an outside service sent (CLOUD-15); one already kept (same trace and span id)
    /// stays as it was. A store that keeps none refuses with `external_spans_unsupported`.
    async fn save_external_spans(&self, spans: &[ExternalSpan]) -> Result<(), BlokError> {
        let _ = spans;
        Err(BlokError::new(
            CODE_EXTERNAL_SPANS_UNSUPPORTED,
            "This trace store keeps no spans from outside services.",
            "trace_store",
            blok_domain::ErrorCategory::Configuration,
        ))
    }
    /// The outside spans of one trace, oldest first, at most `limit`.
    async fn external_spans(
        &self,
        trace_id: &str,
        limit: u32,
    ) -> Result<Vec<ExternalSpan>, BlokError> {
        let _ = (trace_id, limit);
        Ok(Vec::new())
    }
    /// Writes what an adapter queued in memory (call before the process exits); a store that
    /// writes on every call has nothing to do.
    async fn flush(&self) -> Result<(), BlokError> {
        Ok(())
    }
}

fn no_run_search() -> BlokError {
    BlokError::new(
        "run_search_unsupported",
        "This trace store does not search runs.",
        "trace_store",
        blok_domain::ErrorCategory::Configuration,
    )
}

/// Scoped key-value metadata document for Studio (dashboards, saved filters, samples, webhooks).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetadataRecord {
    pub namespace: String,
    pub key: String,
    pub value: Value,
    pub updated_at_ms: u64,
}

/// Segregated Port 6/6: Studio metadata store (unified across dashboards, filters, samples, webhooks).
#[async_trait]
pub trait StudioMetadataStore: Send + Sync {
    async fn put(&self, record: &MetadataRecord) -> Result<(), BlokError>;
    async fn get(&self, namespace: &str, key: &str) -> Result<Option<MetadataRecord>, BlokError>;
    async fn list(&self, namespace: &str) -> Result<Vec<MetadataRecord>, BlokError>;
    async fn delete(&self, namespace: &str, key: &str) -> Result<bool, BlokError>;
    /// Writes `record` where there is none; whether it did.
    async fn put_new(&self, record: &MetadataRecord) -> Result<bool, BlokError> {
        let none = self.get(&record.namespace, &record.key).await?.is_none();
        if none {
            self.put(record).await?;
        }
        Ok(none)
    }
    /// Writes `record` over one that still has the value `was`; whether it did.
    async fn replace(&self, was: &Value, record: &MetadataRecord) -> Result<bool, BlokError> {
        let now = self.get(&record.namespace, &record.key).await?;
        let same = now.is_some_and(|now| now.value == *was);
        if same {
            self.put(record).await?;
        }
        Ok(same)
    }

    /// [`Self::replace`] as a statement of the project database, which `expect`s to do it, when
    /// that is where this store keeps its records.
    fn replacing(&self, was: &Value, record: &MetadataRecord) -> Option<SqlStatement> {
        let _ = (was, record);
        None
    }

    /// A number that changes each time a workflow is paused or resumed on any replica, or `None`
    /// while this process cannot be sure to hear of it.
    fn pauses_heard(&self) -> Option<u64> {
        None
    }
}

/// The code of a `ctx.sql` list whose statement touched other than its `expect`ed rows: the whole
/// list rolled back, and retrying it changes nothing (ADR 0027).
pub const CODE_SQL_EXPECT_FAILED: &str = "sql_expect_failed";
/// A `ctx.sql` call the database could not take now (no connection free in time, the connection
/// lost, a deadlock or serialization victim): passing, so a durable run retries the step when the
/// handler lets it through, declared or not (BLOK-170).
pub const CODE_SQL_BUSY: &str = "sql_busy";
/// A statement broke a constraint (NOT NULL, UNIQUE, a foreign key, CHECK): the same statement
/// fails the same way every time, so it is an answer (a route maps it, `400` or `409`), never a
/// retry.
pub const CODE_SQL_CONSTRAINT_FAILED: &str = "sql_constraint_failed";
/// The database went away while a run's one commit was on its way (ADR 0059): it may have landed.
pub const CODE_WRITE_OUTCOME_UNKNOWN: &str = "write_outcome_unknown";

/// Marks `err` as a statement or commit whose answer never came, so it may have landed.
#[must_use]
pub fn lost_answer(err: BlokError) -> BlokError {
    err.with_details(serde_json::json!({ "outcome": "unknown" }))
}

/// Whether a store marked `err` with [`lost_answer`].
pub fn outcome_unknown(err: &BlokError) -> bool {
    let details = err.extra.as_ref().and_then(|extra| extra.details.as_ref());
    details.is_some_and(|details| details["outcome"] == "unknown")
}
/// A statement got a value it cannot take (SQLSTATE class 22: a day the calendar has not, a number
/// out of range): the caller's input, never retried; a route maps it to 400.
pub const CODE_SQL_INVALID_VALUE: &str = "sql_invalid_value";

/// One parameterized statement a node runs on the project database (`$1, $2, …` placeholders).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SqlStatement {
    pub sql: String,
    #[serde(default)]
    pub params: Vec<Value>,
    /// The rows the statement must touch, or its whole list rolls back (`sql_expect_failed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect: Option<SqlExpect>,
}

/// `"expect": { "rows": n }`: the statement changed (`INSERT`, `UPDATE`, `DELETE`) or returned
/// (`SELECT`, `RETURNING`) exactly `n` rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SqlExpect {
    pub rows: u64,
}

/// The code of a durable run that stopped without ending: it will still finish on a later attempt
/// (a claim of the run, or its caller's retry), so its caller must not start it again. The details
/// carry `runId` and the `cause` code (ADR 0027).
pub const CODE_RUN_RETRYING: &str = "run_retrying";

/// What a run stored besides its input, by step key (a signal by its dedupe key, a child by its
/// run id). To redact, only the values that change.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunValues {
    pub output: Option<Value>,
    pub steps: Vec<(String, Value)>,
    pub undos: Vec<(String, Value)>,
    pub signals: Vec<(String, Value)>,
    /// The outputs of the completed runs this run's steps started (`run/start@1`).
    pub children: Vec<(String, Value)>,
}

impl RunValues {
    /// These values with the output alone.
    pub(crate) fn output(output: Option<Value>) -> Self {
        Self {
            output,
            ..Self::default()
        }
    }
}

/// The journal writes of a `transaction` block, or of a lone step that writes the database, which
/// commit with its database writes (ADR 0027). `marker` (key, value) is written first and only
/// once: a block's `<prefix>:__committed` with `true`, or the lone step's own output. Then each
/// step's output, undo and event.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BlockJournal {
    pub marker: (String, Value),
    pub steps: Vec<(String, Value)>,
    pub undos: Vec<(String, Value)>,
    pub events: Vec<RunEvent>,
}

/// One database transaction a workflow `transaction` block holds from its start to its end
/// (ADR 0027): every `ctx.sql` list its steps run joins it.
#[async_trait]
pub trait SqlTransaction: Send + Sync {
    /// Runs one list inside the transaction as one unit: a list that fails leaves nothing behind
    /// and the transaction goes on. `read_only` refuses writes (`db.read` nodes).
    async fn run(
        &self,
        statements: &[SqlStatement],
        read_only: bool,
    ) -> Result<Vec<SqlResult>, BlokError>;

    /// Writes `journal` for the run `fence` holds, then commits. A block someone already
    /// committed, or a lost fence, rolls back with `lease_lost`.
    async fn commit(&self, journal: Option<(&Fence, &BlockJournal)>) -> Result<(), BlokError>;

    /// Undoes everything the block wrote.
    async fn rollback(&self) -> Result<(), BlokError>;

    /// Sends `payload` to a realtime channel when the transaction commits (ADR 0064).
    async fn publish(&self, channel: &str, payload: &Value) -> Result<(), BlokError> {
        let _ = (channel, payload);
        Err(publish_unavailable())
    }
}

/// Rows (column name → JSON value) and affected row count of one `SqlStatement`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlResult {
    pub rows: Vec<serde_json::Map<String, Value>>,
    pub rows_affected: u64,
}

/// Port: the host's database, lent to nodes that declare `effects: ["db"]` (ADR 0020), so a
/// handler runs SQL without holding the database credential or a driver.
#[async_trait]
pub trait SqlGateway: Send + Sync {
    /// Runs `statements` in order; more than one run in a single transaction.
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError>;

    /// Runs one statement that ends in its `RETURNING` list, without waiting for its commit to
    /// reach the disk: a crash of the database may lose what it wrote in the last fraction of a
    /// second. For a count nobody was promised, outside any transaction.
    async fn run_unflushed(&self, statement: &SqlStatement) -> Result<SqlResult, BlokError> {
        let mut done = self.run(std::slice::from_ref(statement)).await?;
        Ok(done.pop().unwrap_or_default())
    }

    /// Runs `statements` as `run` does, where the database refuses any write (`db.read` nodes).
    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError>;

    /// Opens the transaction of a workflow `transaction` block (ADR 0027).
    async fn begin(&self) -> Result<Arc<dyn SqlTransaction>, BlokError> {
        Err(BlokError::new(
            "sql_transaction_unavailable",
            "This database cannot hold a transaction block.",
            "sql",
            blok_domain::ErrorCategory::Configuration,
        ))
    }

    /// Sends `payload` to a realtime channel, on every replica (ADR 0064).
    async fn publish(&self, channel: &str, payload: &Value) -> Result<(), BlokError> {
        let _ = (channel, payload);
        Err(publish_unavailable())
    }

    /// The address of the store this gateway runs on. A decorator (timing, tracing) returns its
    /// inner gateway's: the engine compares it with the journal's to commit a step's writes with
    /// its journal row (ADR 0027 §4), and one that doesn't silently loses that.
    fn store_addr(&self) -> *const () {
        std::ptr::from_ref(self).cast()
    }
}

fn publish_unavailable() -> BlokError {
    BlokError::new(
        "realtime_unavailable",
        "This database cannot publish to realtime channels.",
        "sql",
        blok_domain::ErrorCategory::Configuration,
    )
}

/// One outbound request of `http/request@1`; the adapter (reqwest, in `blok-server`) encodes
/// `query` into the URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpCall {
    pub method: String,
    pub url: String,
    pub query: Vec<(String, String)>,
    /// Keys of the step's connection, sent in the query too, in place of a pair of the same name.
    /// No fault may show them.
    pub secret_query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    /// Names of the headers that came from the step's connection: a redirect to another host does
    /// not take them along.
    pub secret_headers: Vec<String>,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: u64,
    /// Answers a redirect as it came instead of following it.
    pub keep_redirect: bool,
    /// The most bytes of the answer's body to read, under the adapter's own limit.
    pub max_bytes: Option<u64>,
}

/// A response, whatever its status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpReply {
    pub status: u16,
    /// Lowercase names; a repeated header keeps each value.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Why no response came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpFault {
    /// The request never left (a bad URL, DNS, a refused connection): the receiver did nothing.
    NotSent(String),
    /// It may have reached the receiver (a timeout, a reset, a body that could not be read).
    Lost(String),
    /// The host refused to send it: the address is inside the server's own network (loopback,
    /// a private range, cloud metadata) and the project did not name it as one of its services.
    Refused(String),
    /// The answer's body passed the call's `max_bytes`; reading stopped there.
    TooLarge(u64),
}

/// Segregated Port: outbound HTTP, so the engine never links an HTTP client.
/// Databases other than the project's, for `db/query@1` and `db/write@1` steps that bind a `db`
/// connection (`{ "url": "postgres://..." }` or `mysql://...`): one pool per URL, kept by the host,
/// and never given BLOK's own tables (ADR 0032).
#[async_trait]
pub trait ExternalSql: Send + Sync {
    async fn gateway(&self, url: &str) -> Result<Arc<dyn SqlGateway>, BlokError>;
}

#[async_trait]
pub trait HttpClient: Send + Sync {
    async fn send(&self, call: HttpCall) -> Result<HttpReply, HttpFault>;
}

/// Segregated Port: telemetry span collector.
pub trait SpanSink: Send + Sync {
    fn record(&self, span: Span);

    /// Takes a value a node measured itself (`ctx.metrics`). `Some`: why it was left out, the
    /// first time that happens to its name. A sink that keeps no metrics takes it in silence.
    fn measure(&self, _measure: Measure) -> Option<String> {
        None
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSpanSink;

impl SpanSink for NoopSpanSink {
    fn record(&self, _span: Span) {}
}

/// Segregated Port: structured runtime logger.
pub trait Logger: Send + Sync {
    fn info(&self, message: &str);
    fn error(&self, message: &str);

    /// Writes a node's line with the run it comes from, or gives it back when this logger has no
    /// place for one.
    fn line(&self, line: NodeLine) -> Option<NodeLine> {
        Some(line)
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct NoopLogger;

impl Logger for NoopLogger {
    fn info(&self, _message: &str) {}
    fn error(&self, _message: &str) {}
}

/// Segregated Port: deterministic clock for tests, TTLs, wakeups, and signature age verification.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> u64;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }
}

/// Deterministic controllable clock for unit and crash-replay tests.
#[derive(Debug)]
pub struct FixedClock {
    now_ms: AtomicU64,
}

impl FixedClock {
    pub const fn new(initial_ms: u64) -> Self {
        Self {
            now_ms: AtomicU64::new(initial_ms),
        }
    }

    pub fn set_ms(&self, ms: u64) {
        self.now_ms.store(ms, Ordering::SeqCst);
    }

    pub fn advance_ms(&self, delta_ms: u64) -> u64 {
        self.now_ms.fetch_add(delta_ms, Ordering::SeqCst) + delta_ms
    }
}

impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        self.now_ms.load(Ordering::SeqCst)
    }
}
