//! Blok execution engine (Clean Architecture Ring 2).
//!
//! Depends ONLY on `blok-domain`. Defines segregated ISP port traits and a composable
//! `StepLayer` middleware pipeline (OCP) with zero transport or storage coupling.

mod ai_usage;
pub mod budget;
mod connection_health;
pub mod context;
mod deferred;
pub mod engine;
pub mod fair_queue;
mod forget;
pub mod freeze;
mod kept_values;
pub mod kv;
pub mod layers;
pub mod live;
mod made_up;
pub mod nodes;
pub mod pieces;
mod plan;
pub mod ports;
pub mod queries;
mod reads;
pub mod redact;
pub mod releases;
mod request_parts;
mod response;
pub mod rest;
mod revocation;
pub mod run_search;
mod run_trace;
pub use connection_health::{ConnectionHealth, Refusal, Spent};
pub use run_trace::fresh_id;
pub mod runtime;
mod sealed;
mod settle;
mod stdlib;
mod stop;
pub use stop::{StopFlag, Stops, stops};
mod stdlib_cron;
mod stdlib_data;
mod stdlib_db;
mod stdlib_files;
mod stdlib_html;
mod stdlib_money;
mod stdlib_text;
mod stdlib_tokens;
pub mod streams;
mod streams_admin;
pub mod streams_move;
pub mod streams_source;
pub mod streams_tier;
pub mod studio_access;
pub mod studio_asks;
pub mod table_look;
pub mod telling;
pub mod templates;
pub mod testkit;
pub mod trace_context;
mod tx;
pub mod wake;

pub use ai_usage::{AiDay, AiLimitState, AiSpent, AiUsage};
pub use context::{CallOptions, NodeContext, ResolvedConnections};
pub use engine::{
    CODE_INPUT_NOT_KEPT, CODE_NEEDS_CONFIRMATION, CODE_UNKNOWN_STEP, CODE_WORKFLOW_PAUSED,
    CRON_MARKS, Engine, EngineBuilder, FAILURE_GAP_MS, FailedStep, Given, MAX_WORKFLOW_DEPTH,
    Outside, PAUSED_QUEUES, PAUSES, Pause, Rerun, RerunAsk, RerunPlan, Stop, StopWhy, SubUndos,
    Trial, Tried, TryAsk, is_try, placeholders,
};
pub use freeze::{BEAT_EVERY, Freeze, Phase, Work, freeze};
pub use kept_values::{KeepValues, StepValues, ValueSizes};
pub use kv::{
    CODE_KV_INVALID, CODE_KV_NOT_A_NUMBER, CODE_KV_UNAVAILABLE, KV_EFFECT, KV_MAX_KEY_BYTES,
    KV_MAX_PUBLISH_BYTES, KV_MAX_VALUE_BYTES, KvCapabilityLayer, KvDeliver, KvOp, KvStore,
};
pub use layers::{
    ConnectionInjectionLayer, IdempotencyLayer, JournalLayer, Next, RetryTimeoutLayer, SpanLayer,
    SqlCapabilityLayer, StepCall, StepFailure, StepLayer, StepOutcome, ValidationLayer,
};
pub use live::{LIVE_CHANNEL, LIVE_WATCH, Live, LiveCursor, LiveNews, LiveState, Numbered, live};
pub use made_up::MadeUp;
pub use nodes::contracts as system_contracts;
pub use nodes::system_node_tests;
pub use pieces::{CODE_CLIENT_CLOSED, PieceWriter, Pieces, StreamOut};
pub use plan::{RunPlan, continuous_problems, idle_workflows, journaled};
pub use ports::{
    BlockJournal, CODE_EXTERNAL_SPANS_UNSUPPORTED, CODE_RUN_KEY_BUSY, CODE_RUN_NEVER_ENDED,
    CODE_RUN_NOT_FOUND, CODE_RUN_RETRYING, CODE_SQL_BUSY, CODE_SQL_CONSTRAINT_FAILED,
    CODE_SQL_EXPECT_FAILED, CODE_SQL_INVALID_VALUE, CODE_WAIT_TIMEOUT, CODE_WRITE_OUTCOME_UNKNOWN,
    CancelledRun, Clock, ConcurrencyLeaseStore, DURATION_BOUNDS_MS, DeadLetter, DeadReason,
    DispatchItem, DispatchStatus, DispatchStore, ExternalSpan, ExternalSql, FAILED_FOR_GOOD,
    FailureEnd, Fence, FixedClock, HttpCall, HttpClient, HttpFault, HttpReply, IdempotencyStore,
    Logger, MemorySecretStore, MetadataRecord, NextAttempt, NodeHandler, NoopLogger, NoopSpanSink,
    NotedFailure, OverdueDeadline, QueueStats, RUN_LEASE_MS, RUN_MAX_ATTEMPTS, RetryOf, RunAbandon,
    RunCancel, RunEvent, RunEventKind, RunFailure, RunJournal, RunLease, RunRecord, RunStatus,
    RunValues, SecretReader, SecretStore, Signal, SignalTarget, SpanSink, SqlExpect, SqlGateway,
    SqlResult, SqlStatement, SqlTransaction, StudioMetadataStore, SystemClock, TraceQuery,
    TraceRun, TraceSpan, TraceStore, UndoEntry, connection_key, duration_bucket, jitter_permille,
    lost_answer, next_attempt, outcome_unknown, run_backoff_base_ms, run_backoff_ms, run_error,
    run_key_busy, run_never_ended,
};
pub use redact::{
    DEFAULT_REDACT_KEYS, REDACTED, Redactor, SEALED_VALUE, TOO_LARGE_VALUE, input_lost_secrets,
    is_sensitive_header, redact_run_input,
};
pub use rest::{Rest, rest};
pub use revocation::{REVOKED_CHANNEL, revoked_id_key, revoked_token_key};
pub use run_search::{
    BATCH_TAG, DeletedRuns, KeptWhy, OpenSteps, PATH_MAX, PathStep, RunCursor, RunFacts, RunPage,
    RunRow, RunSearch, RunState, TAG_VALUE_MAX, hidden_tag, hidden_tags, kept_because, path_of,
    tag_value,
};
pub use runtime::{FakeBinaryProbe, HostBinaryProbe, RuntimeManager, RuntimePlugin};
pub use telling::{LogLevel, Measure, MeasureKind, NodeLine, NodeOrigin};
pub use trace_context::TraceContext;
pub use tx::{OneCommit, TxBlock};
pub use wake::{WAKE_CHANNEL, Wakeups, wakeups};
