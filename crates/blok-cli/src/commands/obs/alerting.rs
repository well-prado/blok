//! `blokctl obs add alerting --backend blok` (CLOUD-16): alert rules BLOK evaluates itself
//! (`alerts/rules.json`, `blok-alerting`) instead of Prometheus rules, delivered by the
//! `workflows/alerts/notify@1` workflow through the `@blok/mail`, `@blok/notifications` and
//! `@blok/webhooks` blocks, which it ejects when the app lacks them.

use std::fmt::Write as _;
use std::path::Path;

use blok_alerting::{
    DEFAULT_NOTIFY_WORKFLOW, Defaults, NotifyTarget, RULES_FILE, RULES_SCHEMA_NAME, Rule, RuleFile,
    RuleGroup, Via, rule_errors_to_blok,
};
use blok_domain::BlokError;
use serde_json::{Value, json};

use crate::commands::marketplace::cmd_add_block;
use crate::project::{BlokProjectConfig, write_project_file};

/// Where the notify workflow lives (its id is [`DEFAULT_NOTIFY_WORKFLOW`]).
pub const NOTIFY_WORKFLOW_FILE: &str = "workflows/v1/alerts/notify/notify.json";

/// `(alert, expr, for, severity, summary)`.
type BlokRule = (
    &'static str,
    &'static str,
    Option<&'static str>,
    &'static str,
    &'static str,
);

/// The payment-gateway rules of `observability/alerts/blok-alerts.yml` (ADR 0031), the same
/// expressions and thresholds, as BLOK rule groups. `__PROJECT__` is the app's name.
const BLOK_RULES: &[(&str, &[BlokRule])] = &[
    (
        "runs",
        &[
            (
                "BlokWorkflowErrorRate",
                "sum by (workflow) (rate(blok_workflow_runs_total{status=\"error\"}[5m])) / sum by (workflow) (rate(blok_workflow_runs_total{status=~\"ok|error\"}[5m])) > 0.02 and sum by (workflow) (increase(blok_workflow_runs_total{status=\"error\"}[5m])) >= 3",
                Some("5m"),
                "critical",
                "{{ $labels.workflow }}: {{ $value | humanizePercentage }} of runs fail",
            ),
            (
                "BlokWorkflowP99Latency",
                "histogram_quantile(0.99, sum by (le, workflow) (rate(blok_workflow_duration_ms_bucket[5m]))) > 2000",
                Some("10m"),
                "warning",
                "{{ $labels.workflow }}: p99 {{ $value | humanize }} ms",
            ),
            (
                "BlokStepP99Latency",
                "histogram_quantile(0.99, sum by (le, workflow, step) (rate(blok_step_duration_ms_bucket[5m]))) > 5000",
                Some("10m"),
                "warning",
                "{{ $labels.workflow }}/{{ $labels.step }}: p99 {{ $value | humanize }} ms",
            ),
            (
                "BlokStepRetries",
                "sum by (workflow, step) (rate(blok_step_retries_total[5m])) > 0.2",
                Some("10m"),
                "warning",
                "{{ $labels.workflow }}/{{ $labels.step }} retries {{ $value | humanize }}/s",
            ),
        ],
    ),
    (
        "durable",
        &[
            (
                "BlokJournalDown",
                "blok_journal_up == 0",
                Some("1m"),
                "critical",
                "The durable journal does not answer",
            ),
            (
                "BlokJournalLag",
                "max by (workflow) (blok_durable_run_due_lag_seconds) > 60",
                Some("2m"),
                "critical",
                "{{ $labels.workflow }}: a due run waits {{ $value | humanize }} s to be claimed",
            ),
            (
                "BlokOrphanedRuns",
                "sum by (workflow) (blok_durable_runs_orphaned) > 0",
                Some("5m"),
                "critical",
                "{{ $labels.workflow }}: {{ $value }} runs held by a dead process",
            ),
            (
                "BlokStuckRunningRun",
                "max by (workflow) (blok_durable_run_oldest_age_seconds{status=\"running\"}) > 900",
                Some("5m"),
                "warning",
                "{{ $labels.workflow }}: a run has been running for {{ $value | humanizeDuration }}",
            ),
            (
                "BlokDurableRunsRetrying",
                "sum by (workflow) (blok_durable_runs_retrying) > 0",
                Some("15m"),
                "warning",
                "{{ $labels.workflow }}: {{ $value }} runs keep retrying",
            ),
        ],
    ),
    (
        "capacity",
        &[
            (
                "BlokTargetDown",
                "up{job=\"__PROJECT__\"} == 0",
                Some("1m"),
                "critical",
                "{{ $labels.instance }} is not scraped",
            ),
            (
                "BlokDbPoolSaturated",
                "sum by (instance) (blok_db_pool_connections{state=\"busy\"}) / sum by (instance) (blok_db_pool_max_connections) > 0.9",
                Some("5m"),
                "warning",
                "{{ $labels.instance }}: Postgres pool {{ $value | humanizePercentage }} busy",
            ),
            (
                "BlokSqlP99Latency",
                "histogram_quantile(0.99, sum by (le) (rate(blok_sql_duration_ms_bucket[5m]))) > 250",
                Some("10m"),
                "warning",
                "ctx.sql p99 {{ $value | humanize }} ms (pool wait included)",
            ),
        ],
    ),
    (
        "telemetry",
        &[
            (
                "BlokRunHistoryLost",
                "increase(blok_trace_writer_rows_dropped_total[5m]) + increase(blok_trace_writer_rows_failed_total[5m]) > 0",
                None,
                "warning",
                "{{ $value }} run-history rows were lost in 5 min",
            ),
            (
                "BlokTraceWriterBacklog",
                "blok_trace_writer_queued > 10000",
                Some("5m"),
                "warning",
                "{{ $value }} run-history rows wait for the writer",
            ),
            (
                "BlokOtlpSpansLost",
                "increase(blok_otlp_spans_dropped_total[5m]) + increase(blok_otlp_spans_failed_total[5m]) > 0",
                None,
                "warning",
                "{{ $value }} trace spans did not reach the collector in 5 min",
            ),
        ],
    ),
];

/// `--notify mail:oncall@example.com`, `notifications:<user id>` or `webhooks:https://...`.
pub fn parse_notify(raw: &str) -> Result<NotifyTarget, BlokError> {
    let bad = || {
        BlokError::invalid_input(
            format!(
                "--notify \"{raw}\": expected mail:<address>, notifications:<user id> or webhooks:<https url>"
            ),
            "cli.obs",
        )
    };
    let (via, target) = raw.split_once(':').ok_or_else(bad)?;
    let via = match via.trim() {
        "mail" => Via::Mail,
        "notifications" => Via::Notifications,
        "webhooks" => Via::Webhooks,
        _ => return Err(bad()),
    };
    let target = target.trim().to_owned();
    let (to, url) = match via {
        Via::Webhooks => (None, Some(target)),
        Via::Mail | Via::Notifications => (Some(target), None),
    };
    let notify = NotifyTarget {
        via,
        to,
        url,
        channels: None,
        workflow: None,
        send_resolved: None,
    };
    notify
        .resolve(DEFAULT_NOTIFY_WORKFLOW)
        .map_err(|m| BlokError::invalid_input(format!("--notify \"{raw}\": {m}"), "cli.obs"))?;
    Ok(notify)
}

/// `alerts/rules.json` with the BLOK overview rules, as blok.json `observability.alerts` changes
/// them, delivered to `notify`.
pub fn render_rules_json(
    project: &BlokProjectConfig,
    notify: &[NotifyTarget],
) -> Result<String, BlokError> {
    let (project_name, tuning) = (project.name.as_str(), &project.observability.alerts);
    let names: Vec<&str> = BLOK_RULES
        .iter()
        .flat_map(|(_, rules)| rules.iter().map(|rule| rule.0))
        .collect();
    tuning.check(&names)?;
    let groups = BLOK_RULES
        .iter()
        .map(|(group, rules)| RuleGroup {
            name: (*group).to_owned(),
            interval: None,
            notify: None,
            rules: rules
                .iter()
                .map(|(alert, expr, for_, severity, summary)| Rule {
                    alert: (*alert).to_owned(),
                    expr: tuning.expr(expr).replace("__PROJECT__", project_name),
                    for_: for_.map(str::to_owned),
                    keep_firing_for: None,
                    severity: Some(tuning.severity(alert, severity).to_owned()),
                    labels: blok_alerting::Labels::default(),
                    annotations: [("summary".to_owned(), (*summary).to_owned())].into(),
                    repeat_interval: None,
                    notify: None,
                })
                .collect(),
        })
        .collect();
    let file = RuleFile {
        schema: Some(blok_domain::schemas::schema_id_v1(RULES_SCHEMA_NAME)),
        defaults: Defaults {
            interval: Some("15s".to_owned()),
            repeat_interval: Some("4h".to_owned()),
            workflow: None,
            notify: notify.to_vec(),
            external_labels: [("app".to_owned(), project_name.to_owned())].into(),
        },
        groups,
    };
    file.compile()
        .map_err(|errors| rule_errors_to_blok(RULES_FILE, &errors))?;
    let text = serde_json::to_string_pretty(&file)
        .map_err(|e| BlokError::invalid_input(e.to_string(), "cli.obs"))?;
    Ok(format!("{text}\n"))
}

/// The step that delivers through one block, run only for notifications of that `via`.
fn via_step(via: Via) -> Value {
    let when = format!("${{request.body.via}} == '{}'", via.as_str());
    match via {
        Via::Mail => json!({
            "name": "mail",
            "node": "mail/send-template@1",
            "if": when,
            "inputs": {
                "to": "${request.body.to}",
                "template": "alerts/alert",
                "subject": "${request.body.subject}"
            },
            "connect": { "mail": "mail" }
        }),
        Via::Notifications => json!({
            "name": "notification",
            "node": "workflows/notifications/notify@1",
            "if": when,
            "inputs": {
                "userId": "${request.body.to}",
                "type": "alert",
                "title": "${request.body.subject}",
                "body": "${request.body.text}",
                "data": "${request.body.labels}",
                "channels": "${request.body.channels}",
                "idempotencyKey": "${request.body.id}"
            }
        }),
        Via::Webhooks => json!({
            "name": "webhook",
            "node": "webhooks/deliver@1",
            "if": when,
            "inputs": {
                "url": "${request.body.url}",
                "event": "alert.${request.body.status}",
                "payload": "${request.body}"
            },
            "connect": { "webhooks": "webhooks" }
        }),
    }
}

/// `workflows/alerts/notify@1`: one step per block in `vias`.
pub fn render_notify_workflow(vias: &[Via]) -> String {
    let names: Vec<&str> = vias.iter().map(|v| v.block()).collect();
    let doc = json!({
        "$schema": "../../../../.blok/project-workflow.schema.json",
        "name": "alerts/notify",
        "description": format!(
            "Delivers one alert notification (CLOUD-16). `blokctl serve` starts a run of it for every firing or resolved alert of alerts/rules.json and each of its `notify` targets, with request.body = {{ id, status, alert, severity, summary, subject, text, labels, annotations, value, startsAt, endsAt, via, to, url, channels }}; the step of the target's `via` sends it with {}. Add steps (a chat connector, an SMS provider) and `notify` entries with `\"workflow\"` to route alerts elsewhere.",
            names.join(", ")
        ),
        "version": "1.0.0",
        "steps": vias.iter().map(|v| via_step(*v)).collect::<Vec<_>>(),
        "result": { "id": "${request.body.id}", "via": "${request.body.via}" }
    });
    format!(
        "{}\n",
        serde_json::to_string_pretty(&doc).unwrap_or_default()
    )
}

/// Writes the BLOK alerting files: `alerts/rules.json` (kept when it exists: it is the app's),
/// the notify workflow, and the blocks it needs. Returns notes for the command's output.
pub fn scaffold_blok_alerting(
    project_dir: &Path,
    project: &BlokProjectConfig,
    notify: &[NotifyTarget],
    written: &mut Vec<String>,
) -> Result<String, BlokError> {
    let mut vias: Vec<Via> = notify.iter().map(|t| t.via).collect();
    if vias.is_empty() {
        vias = vec![Via::Mail, Via::Notifications, Via::Webhooks];
    }
    vias.sort_by_key(|v| v.as_str());
    vias.dedup();
    let mut notes = String::new();
    for via in &vias {
        let block = via.block();
        let slug = block.trim_start_matches("@blok/");
        if project_dir
            .join(format!("blocks/{slug}.block.json"))
            .is_file()
        {
            continue;
        }
        let adapter = if *via == Via::Mail { "resend" } else { "sql" };
        notes.push_str(&cmd_add_block(project_dir, block, adapter, false)?);
    }
    write_project_file(
        project_dir,
        NOTIFY_WORKFLOW_FILE,
        &render_notify_workflow(&vias),
        written,
    )?;
    if project_dir.join(RULES_FILE).is_file() {
        let _ = writeln!(notes, "{RULES_FILE} exists: left as it is.");
    } else {
        write_project_file(
            project_dir,
            RULES_FILE,
            &render_rules_json(project, notify)?,
            written,
        )?;
    }
    if notify.is_empty() {
        let _ = writeln!(
            notes,
            "No --notify target: alerts show in Studio but go nowhere until {RULES_FILE} has `defaults.notify` (e.g. {{ \"via\": \"mail\", \"to\": \"oncall@example.com\" }})."
        );
    }
    Ok(notes)
}
