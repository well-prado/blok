//! Blok execution engine (Clean Architecture Ring 2).
//!
//! Depends ONLY on `blok-domain`. Defines segregated ISP port traits and a composable
//! `StepLayer` middleware pipeline (OCP) with zero transport or storage coupling.

pub mod context;
mod deferred;
pub mod engine;
pub mod layers;
mod plan;
pub mod ports;
pub mod redact;
mod run_trace;
pub mod runtime;
pub mod signal;

pub use context::{CallOptions, NodeContext, ResolvedConnections};
pub use engine::{Engine, EngineBuilder};
pub use layers::{
    ConnectionInjectionLayer, IdempotencyLayer, JournalLayer, Next, RetryTimeoutLayer, SpanLayer,
    SqlCapabilityLayer, StepCall, StepLayer, StepOutcome, ValidationLayer,
};
pub use plan::RunPlan;
pub use ports::{
    CODE_RUN_KEY_BUSY, CODE_RUN_NOT_FOUND, CODE_WAIT_TIMEOUT, Clock, ConcurrencyLeaseStore,
    DispatchItem, DispatchStatus, DispatchStore, Fence, FixedClock, IdempotencyStore, Logger,
    MemorySecretStore, MetadataRecord, NodeHandler, NoopLogger, NoopSpanSink, RUN_LEASE_MS,
    RUN_MAX_ATTEMPTS, RunEvent, RunEventKind, RunJournal, RunLease, RunRecord, RunStatus,
    SecretStore, Signal, SignalTarget, SpanSink, SqlGateway, SqlResult, SqlStatement,
    StudioMetadataStore, SystemClock, TraceQuery, TraceRun, TraceSpan, TraceStore, UndoEntry,
    jitter_permille, run_backoff_base_ms, run_backoff_ms, run_key_busy,
};
pub use redact::{REDACTED, is_sensitive_header, redact_run_input};
pub use runtime::{FakeBinaryProbe, HostBinaryProbe, RuntimeManager, RuntimePlugin};
pub use signal::{SIGNAL_NODE, signal_contract, system_contracts};
