//! BLOK alerting (ADR 0047, CLOUD-16): alert rules with `for`, `keepFiringFor`, labels and
//! templated annotations, silences, and delivery through the app's `@blok/mail`,
//! `@blok/notifications` and `@blok/webhooks` blocks, evaluated inside BLOK.
//!
//! The crate does no I/O of its own. Three traits connect it:
//!
//! - [`QueryEngine`] evaluates a rule's `PromQL` at an instant (`blok-promql` over `blok-tsdb`);
//! - [`AlertStore`] keeps alerts and silences (`blok-store-sql` in the project database,
//!   [`MemoryAlertStore`] in tests);
//! - [`Notifier`] receives each notification; [`WorkflowNotifier`] starts the app's notify
//!   workflow (`workflows/alerts/notify@1`) through a [`RunStarter`].
//!
//! [`AlertManager::tick`] is one pass: due groups evaluated, notifications delivered, alerts stored.
#![forbid(unsafe_code)]

mod alert;
mod duration;
mod evaluator;
mod format;
mod labels;
mod manager;
mod matcher;
mod notify;
mod rules;
mod schema;
mod silence;
mod store;
mod template;

pub use alert::{Alert, AlertState, AlertView, RuleHealth};
pub use duration::parse_duration_ms;
pub use evaluator::{
    Evaluation, Evaluator, MISSING, QueryEngine, RESOLVED_RETENTION_MS, Sample, alert_views,
};
pub use format::{go_float, humanize, humanize_1024, humanize_duration, humanize_percentage};
pub use labels::{ALERTNAME, Labels, METRIC_NAME, fingerprint, valid_label_name};
pub use manager::{AlertManager, SILENCE_RETENTION_MS, TickReport, put_silence};
pub use matcher::{CompiledMatcher, MatchOp, Matcher};
pub use notify::{
    NOTIFICATION_CHANNELS, Notification, NotificationStatus, Notifier, NotifyTarget, RunStarter,
    Via, WorkflowNotifier,
};
pub use rules::{
    CompiledGroup, CompiledRule, DEFAULT_INTERVAL_MS, DEFAULT_NOTIFY_WORKFLOW,
    DEFAULT_REPEAT_INTERVAL_MS, Defaults, Rule, RuleError, RuleFile, RuleGroup, RuleSet,
    SEVERITIES, load_rules, rule_errors_to_blok,
};
pub use schema::{RULES_FILE, RULES_SCHEMA_NAME, rules_schema_v1};
pub use silence::{ActiveSilences, Silence, SilenceState};
pub use store::{AlertStore, MemoryAlertStore};
pub use template::{Template, TemplateData};
