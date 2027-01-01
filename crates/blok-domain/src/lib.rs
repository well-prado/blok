//! Pure Blok domain model (Clean Architecture Ring 1).
//!
//! Zero I/O, zero async runtime, zero environment access. Single source of truth
//! shared by `blok-engine`, `blok-http`, `blok-proto`, `blok-cli`, `blok-napi`,
//! `blok-pyo3`, `blok-server`, and the Rust SDK.

pub mod access;
mod ai;
pub mod capability;
mod channel_trigger;
pub mod checker;
pub mod contract;
pub mod cron;
pub mod diff;
pub mod error;
pub mod expr;
pub mod family;
mod found;
mod guard;
pub mod http_cors;
pub mod http_error_body;
pub mod http_form;
mod http_frames;
pub mod http_guard;
mod http_lines;
mod http_live;
mod http_refused;
mod http_stream;
pub mod ids;
pub mod ir;
pub mod mcp;
mod named_limit;
pub mod never_store;
mod problem;
pub mod property;
pub mod property_balance;
pub mod property_gen;
mod release_trigger;
pub mod response;
pub mod run_tags;
mod run_timeout;
mod runs_trigger;
pub mod runtime;
pub mod schema;
pub mod schema_format;
pub mod schemas;
mod sealed;
pub mod shape;
pub mod verify;
mod workflow_keys;

pub use access::{ACCESS_STEP, AccessRule, access_step, apply_access};
pub use ai::{AiConfig, AiLimit, AiPrice, AiTokens, reports_ai_usage};
pub use capability::{
    CapabilityAssessment, CapabilityClassification, CapabilityDeterminism, CapabilityEffect,
    CapabilityIdempotency, CapabilityManifestV1, CapabilityMaturity, CapabilityResourceBounds,
    WasiComponentArtifact, WasiComponentLimits, WasiComponentManifestV1, WasiComponentWorld,
};
pub use channel_trigger::ChannelTrigger;
pub use checker::{
    CheckResult, MAX_NESTED_WORKFLOW_CALLS, NodeShape, Recheck, ShapeParts, SocketAsked,
    WorkflowShape, check_workflow, check_workflows, find_problems, recheck_workflows,
    referenced_units, route_params, unfit_access_rule, unfit_channel_rule, unfit_socket_connect,
    unfit_socket_disconnect, unfit_socket_event, unfit_verifier,
};
pub use contract::{
    AuthMode, AuthPolicy, ConnectionRequirement, DB_READ, DB_TOUCH, KV_READ, NEXT_AT, NodeContract,
    NodeProof, NodeUses, PROVERS, Principal, STREAM_SOURCE, Span, UnitKind, Verifier,
};
pub use cron::{
    ClockChange, Schedule, ScheduleError, next_run, next_run_with, parse_schedule, parse_time_zone,
    previous_run,
};
pub use error::{
    ACCOUNT_CODES, BlokError, CODE_LEASE_LOST, CODE_RUN_CANCELLED, CODE_RUN_TIMEOUT,
    CODE_WORKFLOW_SUSPENDED, CONNECTIONS_NODE, ErrorCategory, ErrorSeverity,
};
pub use expr::{
    Condition, ConditionExpr, ConditionOp, ConditionRhs, Lookup, Scope, TemplatePart,
    eval_condition, parse_condition, parse_path, parse_template, path_text, read_path, render_json,
    render_string, render_with_nulls,
};
pub use family::{
    COMMON_ERRORS, Interface, builtin_interfaces, implements_problems, resolve_providers,
    standard_findings,
};
pub use found::{found, worth};
pub use http_cors::{CorsOfPrefix, HttpCors, cors_for};
pub use http_error_body::{
    ErrorBody, ErrorBodyOfPrefix, ErrorCause, ErrorFacts, RenderedError, error_body_for,
};
pub use http_form::{FormLook, HttpForm};
pub use http_frames::{FramePrefix, HttpFrames};
pub use http_guard::{
    ConnectionBudget, HttpIdempotency, HttpRateLimit, IDEMPOTENCY_TTL_MS, RateLimitBy,
};
pub use http_lines::{HttpLines, MAX_BODY_BYTES};
pub use http_live::{HttpLive, LiveAs};
pub use http_refused::HttpRefused;
pub use http_stream::{HttpStream, StepStream, StreamAs};
pub use ids::{ErrorCode, Sha256Digest, StepName, UnitId};
pub use ir::{
    Branch, Catch, CronTrigger, Entry, FailEntry, HttpAlias, HttpMethod, HttpTrigger, McpTrigger,
    OnTimeout, OrderedInputs, QueueTrigger, SignatureConfig, SignatureEncoding, SignatureScheme,
    Step, StreamRetention, StreamSource, StreamStart, StreamTrigger, TransactionEntry, Trigger,
    WaitEntry, WaitSpec, Workflow, parse_duration_ms, parse_rfc3339_ms, tool_input, tool_name,
    workflow_id,
};
pub use mcp::{MCP_PATH, McpServerConfig, McpSwitch, ToolAnnotations};
pub use named_limit::{
    Allowance, Bucket, NamedLimit, RateLimitClaim, Refill, limit_for, limit_problems,
};
pub use problem::{Lines, Problem, Severity, pointer_in_file};
pub use property::{
    Answer, ErrorPolicy, NodeProperty, PropExpr, PropScope, Verdict, eval_bool, eval_property,
    judge, parse_guard, parse_property, validate_properties,
};
pub use property_balance::{Balance, balance};
pub use property_gen::{Rng, generate, shrink};
pub use release_trigger::ReleaseTrigger;
pub use response::{Cookie, HttpResponse, PageProps, SameSite};
pub use run_timeout::{RunLimits, RunLimitsMs, RunTimeout};
pub use runs_trigger::{FailureKind, RunsTrigger};
pub use runtime::{
    BinaryCheckOutcome, EnabledRuntimeConfig, HostBinaryRequirement, HostOs, InstallHints,
    ProjectReadinessReport, ProjectRuntimeConfig, RUNTIME_BUN, RUNTIME_CSHARP, RUNTIME_DART,
    RUNTIME_DENO, RUNTIME_ELIXIR, RUNTIME_GO, RUNTIME_JAVA, RUNTIME_KOTLIN, RUNTIME_NATIVE,
    RUNTIME_NODEJS, RUNTIME_PHP, RUNTIME_PYTHON3, RUNTIME_RUBY, RUNTIME_RUST, RUNTIME_SWIFT,
    RUNTIME_WASI, RequirementReport, RuntimePluginSpec, RuntimeProbeReport, RuntimeTransport,
    builtin_runtime_catalog, extract_semver_triple, normalize_runtime_id, version_meets_min,
};
pub use schema::{
    JsonSchema, bad_patterns, coerce_form_fields, coerce_request, coerce_text_fields, dig_json,
    format_json_value, normalize_json_in_place, normalize_json_value, required_paths,
    unchecked_keywords, validate_and_apply_defaults, validate_fields,
};
pub use schemas::http_trigger_schema;
pub use sealed::Sealed;
pub use shape::{ConnectionShape, FieldShape, NodeTypes, ObjectShape, Shape};
pub use verify::{
    Finding, RULE_BLOCKED_STREAM, RULE_KEPT_WRITES, RULE_MONEY_GUARD, RULE_NO_UNDO,
    RULE_UNREACHABLE, RULE_WAIT_FOREVER, outside_effects, reads_only, verify_workflow,
    verify_workflows,
};
pub use workflow_keys::{UnknownKey, nearest, unknown_keys};
