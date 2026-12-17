//! Blok execution engine (Clean Architecture Ring 2).
//!
//! Depends ONLY on `blok-domain`. Defines segregated ISP port traits and a composable
//! `StepLayer` middleware pipeline (OCP) with zero transport or storage coupling.

pub mod context;
mod deferred;
pub mod engine;
mod enqueue;
pub mod layers;
mod plan;
pub mod ports;
pub mod redact;
mod response;
mod run_trace;
pub mod runtime;
pub mod signal;
mod tx;

pub use context::{CallOptions, NodeContext, ResolvedConnections};
pub use engine::{Engine, EngineBuilder};
pub use enqueue::{ENQUEUE_NODE, enqueue_contract};
pub use layers::{
    ConnectionInjectionLayer, IdempotencyLayer, JournalLayer, Next, RetryTimeoutLayer, SpanLayer,
    SqlCapabilityLayer, StepCall, StepLayer, StepOutcome, ValidationLayer,
};
pub use plan::RunPlan;
pub use ports::{
    BlockJournal, CODE_RUN_KEY_BUSY, CODE_RUN_NOT_FOUND, CODE_RUN_RETRYING, CODE_SQL_EXPECT_FAILED,
    CODE_WAIT_TIMEOUT, Clock, ConcurrencyLeaseStore, DispatchItem, DispatchStatus, DispatchStore,
    Fence, FixedClock, IdempotencyStore, Logger, MemorySecretStore, MetadataRecord, NodeHandler,
    NoopLogger, NoopSpanSink, RUN_LEASE_MS, RUN_MAX_ATTEMPTS, RunEvent, RunEventKind, RunJournal,
    RunLease, RunRecord, RunStatus, SecretStore, Signal, SignalTarget, SpanSink, SqlExpect,
    SqlGateway, SqlResult, SqlStatement, SqlTransaction, StudioMetadataStore, SystemClock,
    TraceQuery, TraceRun, TraceSpan, TraceStore, UndoEntry, jitter_permille, run_backoff_base_ms,
    run_backoff_ms, run_key_busy,
};
pub use redact::{DEFAULT_REDACT_KEYS, REDACTED, Redactor, is_sensitive_header, redact_run_input};
pub use runtime::{FakeBinaryProbe, HostBinaryProbe, RuntimeManager, RuntimePlugin};
pub use signal::{SIGNAL_NODE, signal_contract, system_contracts};
pub use tx::TxBlock;
