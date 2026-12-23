//! Rendered templates for opt-in Blok 3 observability modules (Prometheus, Grafana, Loki, Tempo, Alerts).

use std::fmt::Write as _;

use blok_domain::BlokError;

use crate::project::AlertTuning;

pub fn render_prometheus_yml(project_name: &str, scrape_port: u16, with_alerts: bool) -> String {
    let rules = if with_alerts {
        "rule_files:\n  - /etc/prometheus/alerts/*.yml\n\n"
    } else {
        ""
    };
    format!(
        "global:\n\
         \x20 scrape_interval: 5s\n\
         \x20 evaluation_interval: 15s\n\n\
         {rules}\
         scrape_configs:\n\
         \x20 - job_name: \"{project_name}\"\n\
         \x20   metrics_path: /metrics\n\
         \x20   static_configs:\n\
         \x20     - targets: [\"host.docker.internal:{scrape_port}\"]\n"
    )
}

/// Alert rules for a payment gateway (ADR 0031): errors, latency, retries, stuck durable runs,
/// journal lag, saturation, and telemetry that went missing. Thresholds are starting points.
const ALERTS_YML: &str = r#"groups:
  - name: blok-__PROJECT__-runs
    rules:
      - alert: BlokWorkflowErrorRate
        # Suspended runs (a `wait`) are not failures; business codes can be excluded with code!~"...".
        expr: |
          sum by (workflow) (rate(blok_workflow_runs_total{status="error"}[5m]))
            / sum by (workflow) (rate(blok_workflow_runs_total{status=~"ok|error"}[5m])) > 0.02
          and sum by (workflow) (increase(blok_workflow_runs_total{status="error"}[5m])) >= 3
        for: 5m
        labels: { severity: critical }
        annotations:
          summary: "{{ $labels.workflow }}: {{ $value | humanizePercentage }} of runs fail"
      - alert: BlokWorkflowP99Latency
        expr: |
          histogram_quantile(0.99, sum by (le, workflow) (rate(blok_workflow_duration_ms_bucket[5m]))) > 2000
        for: 10m
        labels: { severity: warning }
        annotations:
          summary: "{{ $labels.workflow }}: p99 {{ $value | humanize }} ms"
      - alert: BlokStepP99Latency
        # A PSP call that slows down shows here first.
        expr: |
          histogram_quantile(0.99, sum by (le, workflow, step) (rate(blok_step_duration_ms_bucket[5m]))) > 5000
        for: 10m
        labels: { severity: warning }
        annotations:
          summary: "{{ $labels.workflow }}/{{ $labels.step }}: p99 {{ $value | humanize }} ms"
      - alert: BlokStepRetries
        expr: sum by (workflow, step) (rate(blok_step_retries_total[5m])) > 0.2
        for: 10m
        labels: { severity: warning }
        annotations:
          summary: "{{ $labels.workflow }}/{{ $labels.step }} retries {{ $value | humanize }}/s"
  - name: blok-__PROJECT__-durable
    rules:
      - alert: BlokJournalDown
        expr: blok_journal_up == 0
        for: 1m
        labels: { severity: critical }
        annotations:
          summary: "The durable journal does not answer"
      - alert: BlokJournalLag
        # Due runs nobody claims: workers are off (serve without --workers) or saturated.
        expr: max by (workflow) (blok_durable_run_due_lag_seconds) > 60
        for: 2m
        labels: { severity: critical }
        annotations:
          summary: "{{ $labels.workflow }}: a due run waits {{ $value | humanize }} s to be claimed"
      - alert: BlokOrphanedRuns
        # A process died holding runs and no other one took them over.
        expr: sum by (workflow) (blok_durable_runs_orphaned) > 0
        for: 5m
        labels: { severity: critical }
        annotations:
          summary: "{{ $labels.workflow }}: {{ $value }} runs held by a dead process"
      - alert: BlokStuckRunningRun
        expr: max by (workflow) (blok_durable_run_oldest_age_seconds{status="running"}) > 900
        for: 5m
        labels: { severity: warning }
        annotations:
          summary: "{{ $labels.workflow }}: a run has been running for {{ $value | humanizeDuration }}"
      - alert: BlokDurableRunsRetrying
        expr: sum by (workflow) (blok_durable_runs_retrying) > 0
        for: 15m
        labels: { severity: warning }
        annotations:
          summary: "{{ $labels.workflow }}: {{ $value }} runs keep retrying"
  - name: blok-__PROJECT__-capacity
    rules:
      - alert: BlokTargetDown
        expr: up{job="__PROJECT__"} == 0
        for: 1m
        labels: { severity: critical }
        annotations:
          summary: "{{ $labels.instance }} is not scraped"
      - alert: BlokDbPoolSaturated
        expr: |
          sum by (instance) (blok_db_pool_connections{state="busy"})
            / sum by (instance) (blok_db_pool_max_connections) > 0.9
        for: 5m
        labels: { severity: warning }
        annotations:
          summary: "{{ $labels.instance }}: Postgres pool {{ $value | humanizePercentage }} busy"
      - alert: BlokSqlP99Latency
        expr: |
          histogram_quantile(0.99, sum by (le) (rate(blok_sql_duration_ms_bucket[5m]))) > 250
        for: 10m
        labels: { severity: warning }
        annotations:
          summary: "ctx.sql p99 {{ $value | humanize }} ms (pool wait included)"
  - name: blok-__PROJECT__-telemetry
    rules:
      - alert: BlokRunHistoryLost
        expr: |
          increase(blok_trace_writer_rows_dropped_total[5m])
            + increase(blok_trace_writer_rows_failed_total[5m]) > 0
        labels: { severity: warning }
        annotations:
          summary: "{{ $value }} run-history rows were lost in 5 min"
      - alert: BlokTraceWriterBacklog
        expr: blok_trace_writer_queued > 10000
        for: 5m
        labels: { severity: warning }
        annotations:
          summary: "{{ $value }} run-history rows wait for the writer"
      - alert: BlokOtlpSpansLost
        expr: |
          increase(blok_otlp_spans_dropped_total[5m]) + increase(blok_otlp_spans_failed_total[5m]) > 0
        labels: { severity: warning }
        annotations:
          summary: "{{ $value }} trace spans did not reach the collector in 5 min"
"#;

/// The Prometheus rules as `tuning` (blok.json `observability.alerts`) changes them.
pub fn render_alerts_yml(project_name: &str, tuning: &AlertTuning) -> Result<String, BlokError> {
    let rule = |line: &'static str| line.trim().strip_prefix("- alert: ");
    let names: Vec<&str> = ALERTS_YML.lines().filter_map(rule).collect();
    tuning.check(&names)?;
    let mut out = String::with_capacity(ALERTS_YML.len());
    let mut alert = "";
    for line in ALERTS_YML.lines() {
        alert = rule(line).unwrap_or(alert);
        let usual = line
            .split_once("labels: { severity: ")
            .and_then(|(indent, rest)| Some((indent, rest.strip_suffix(" }")?)));
        match usual {
            Some((indent, usual)) => {
                let severity = tuning.severity(alert, usual);
                let _ = write!(out, "{indent}labels: {{ severity: {severity} }}");
            }
            None => out.push_str(&tuning.expr(line)),
        }
        out.push('\n');
    }
    Ok(out.replace("__PROJECT__", project_name))
}

pub fn render_grafana_datasources(full: bool) -> String {
    let mut doc = String::from(
        "apiVersion: 1\n\
         datasources:\n\
         \x20 - name: Prometheus\n\
         \x20   type: prometheus\n\
         \x20   access: proxy\n\
         \x20   url: http://prometheus:9090\n\
         \x20   isDefault: true\n",
    );
    if full {
        doc.push_str(
            "\x20 - name: Loki\n\
             \x20   type: loki\n\
             \x20   access: proxy\n\
             \x20   url: http://loki:3100\n\
             \x20 - name: Tempo\n\
             \x20   type: tempo\n\
             \x20   access: proxy\n\
             \x20   url: http://tempo:3200\n",
        );
    }
    doc
}

pub const GRAFANA_DASHBOARD_PROVIDER_YML: &str = "apiVersion: 1\n\
providers:\n\
\x20 - name: Blok 3\n\
\x20   type: file\n\
\x20   disableDeletion: false\n\
\x20   editable: true\n\
\x20   options:\n\
\x20     path: /var/lib/grafana/dashboards\n";

/// One dashboard panel: kind, title, grid position (x, y, w, h), unit and `(query, legend)` pairs.
type Panel<'a> = (
    &'a str,
    &'a str,
    [u32; 4],
    &'a str,
    &'a [(&'a str, &'a str)],
);

/// The payment-gateway dashboard (ADR 0031): rates, errors by code, latency percentiles, retries,
/// durable runs, the database and the telemetry pipeline itself.
const DASHBOARD_PANELS: &[Panel<'static>] = &[
    (
        "stat",
        "Runs / s",
        [0, 0, 4, 4],
        "reqps",
        &[(
            r#"sum(rate(blok_workflow_runs_total{status=~"ok|error"}[1m]))"#,
            "",
        )],
    ),
    (
        "stat",
        "Error rate",
        [4, 0, 4, 4],
        "percentunit",
        &[(
            r#"sum(rate(blok_workflow_runs_total{status="error"}[5m])) / sum(rate(blok_workflow_runs_total{status=~"ok|error"}[5m]))"#,
            "",
        )],
    ),
    (
        "stat",
        "p99 (ms)",
        [8, 0, 4, 4],
        "ms",
        &[(
            "histogram_quantile(0.99, sum by (le) (rate(blok_workflow_duration_ms_bucket[5m])))",
            "",
        )],
    ),
    (
        "stat",
        "Durable runs waiting",
        [12, 0, 4, 4],
        "short",
        &[(r#"sum(blok_durable_runs{status="waiting"})"#, "")],
    ),
    (
        "stat",
        "Journal lag (s)",
        [16, 0, 4, 4],
        "s",
        &[("max(blok_durable_run_due_lag_seconds) or vector(0)", "")],
    ),
    (
        "stat",
        "Orphaned runs",
        [20, 0, 4, 4],
        "short",
        &[("sum(blok_durable_runs_orphaned) or vector(0)", "")],
    ),
    (
        "timeseries",
        "Runs by outcome",
        [0, 4, 12, 8],
        "reqps",
        &[(
            "sum by (workflow, status) (rate(blok_workflow_runs_total[1m]))",
            "{{workflow}} {{status}}",
        )],
    ),
    (
        "timeseries",
        "Errors by code",
        [12, 4, 12, 8],
        "reqps",
        &[(
            r#"sum by (workflow, code) (rate(blok_workflow_runs_total{status="error"}[5m]))"#,
            "{{workflow}} {{code}}",
        )],
    ),
    (
        "timeseries",
        "Workflow latency (ms)",
        [0, 12, 12, 8],
        "ms",
        &[
            (
                "histogram_quantile(0.5, sum by (le, workflow) (rate(blok_workflow_duration_ms_bucket[5m])))",
                "p50 {{workflow}}",
            ),
            (
                "histogram_quantile(0.95, sum by (le, workflow) (rate(blok_workflow_duration_ms_bucket[5m])))",
                "p95 {{workflow}}",
            ),
            (
                "histogram_quantile(0.99, sum by (le, workflow) (rate(blok_workflow_duration_ms_bucket[5m])))",
                "p99 {{workflow}}",
            ),
        ],
    ),
    (
        "timeseries",
        "Step p99 (ms)",
        [12, 12, 12, 8],
        "ms",
        &[(
            "histogram_quantile(0.99, sum by (le, workflow, step) (rate(blok_step_duration_ms_bucket[5m])))",
            "{{workflow}}/{{step}}",
        )],
    ),
    (
        "timeseries",
        "Step retries / s",
        [0, 20, 8, 8],
        "short",
        &[(
            "sum by (workflow, step) (rate(blok_step_retries_total[5m]))",
            "{{workflow}}/{{step}}",
        )],
    ),
    (
        "timeseries",
        "Node errors by code",
        [8, 20, 8, 8],
        "short",
        &[(
            "sum by (node, code) (rate(blok_node_errors_total[5m]))",
            "{{node}} {{code}}",
        )],
    ),
    (
        "timeseries",
        "Durable runs",
        [16, 20, 8, 8],
        "short",
        &[
            ("sum by (status) (blok_durable_runs)", "{{status}}"),
            ("sum(blok_durable_runs_due)", "due"),
            ("sum(blok_durable_runs_retrying)", "retrying"),
        ],
    ),
    (
        "timeseries",
        "Oldest unfinished run (s)",
        [0, 28, 8, 8],
        "s",
        &[(
            "max by (workflow, status) (blok_durable_run_oldest_age_seconds)",
            "{{workflow}} {{status}}",
        )],
    ),
    (
        "timeseries",
        "ctx.sql p99 (ms) and pool",
        [8, 28, 8, 8],
        "short",
        &[
            (
                "histogram_quantile(0.99, sum by (le, op) (rate(blok_sql_duration_ms_bucket[5m])))",
                "p99 {{op}} ms",
            ),
            (
                r#"sum(blok_db_pool_connections{state="busy"})"#,
                "pool busy",
            ),
            ("sum(blok_db_pool_max_connections)", "pool max"),
        ],
    ),
    (
        "timeseries",
        "Telemetry pipeline",
        [16, 28, 8, 8],
        "short",
        &[
            ("sum(blok_trace_writer_queued)", "run-history queued"),
            (
                "sum(rate(blok_trace_writer_rows_dropped_total[5m]) + rate(blok_trace_writer_rows_failed_total[5m]))",
                "run-history lost/s",
            ),
            (
                "sum(rate(blok_otlp_spans_dropped_total[5m]) + rate(blok_otlp_spans_failed_total[5m]))",
                "spans lost/s",
            ),
            ("sum(blok_http_requests_in_flight)", "HTTP in flight"),
        ],
    ),
];

pub fn render_grafana_overview_dashboard(project_name: &str) -> String {
    let panels: Vec<serde_json::Value> = DASHBOARD_PANELS
        .iter()
        .zip(1_u32..)
        .map(|(&(kind, title, [x, y, w, h], unit, queries), id)| {
            let targets: Vec<serde_json::Value> = queries
                .iter()
                .zip('A'..)
                .map(|(&(expr, legend), ref_id)| {
                    serde_json::json!({ "expr": expr, "legendFormat": legend, "refId": ref_id.to_string() })
                })
                .collect();
            serde_json::json!({
                "id": id,
                "type": kind,
                "title": title,
                "gridPos": { "x": x, "y": y, "w": w, "h": h },
                "fieldConfig": { "defaults": { "unit": unit }, "overrides": [] },
                "targets": targets,
            })
        })
        .collect();
    let dashboard = serde_json::json!({
        "title": format!("Blok 3 — {project_name}"),
        "uid": "blok-overview",
        "schemaVersion": 39,
        "refresh": "10s",
        "time": { "from": "now-1h", "to": "now" },
        "panels": panels,
    });
    serde_json::to_string_pretty(&dashboard).unwrap_or_default() + "\n"
}

/// The same overview in the BLOK dashboard format (`dashboards/blok-overview.json`), drawn by
/// Studio without Grafana (CLOUD-12): the Grafana dashboard through the importer, so the two
/// keep the same panels.
pub fn render_blok_overview_dashboard(project_name: &str) -> String {
    let grafana: serde_json::Value =
        serde_json::from_str(&render_grafana_overview_dashboard(project_name)).unwrap_or_default();
    let dashboard = crate::commands::obs::grafana_import::import_grafana(&grafana)
        .map(|imported| imported.dashboard)
        .unwrap_or_default();
    serde_json::to_string_pretty(&dashboard).unwrap_or_default() + "\n"
}

pub const TEMPO_YML: &str = "server:\n\
\x20 http_listen_port: 3200\n\
distributor:\n\
\x20 receivers:\n\
\x20   otlp:\n\
\x20     protocols:\n\
\x20       http:\n\
\x20         endpoint: 0.0.0.0:4318\n\
storage:\n\
\x20 trace:\n\
\x20   backend: local\n\
\x20   local:\n\
\x20     path: /tmp/tempo/blocks\n";

pub fn render_docker_compose(full: bool) -> String {
    let mut doc = String::from(
        "# Opt-in Blok 3 Observability Stack — run: docker compose -f observability/docker-compose.yml up -d\n\
         services:\n\
         \x20 prometheus:\n\
         \x20   image: prom/prometheus:v3.17.0\n\
         \x20   ports:\n\
         \x20     - \"9090:9090\"\n\
         \x20   extra_hosts:\n\
         \x20     - \"host.docker.internal:host-gateway\"\n\
         \x20   volumes:\n\
         \x20     - ./prometheus.yml:/etc/prometheus/prometheus.yml:ro\n\
         \x20     - ./alerts:/etc/prometheus/alerts:ro\n\n\
         \x20 grafana:\n\
         \x20   image: grafana/grafana:11.3.0\n\
         \x20   ports:\n\
         \x20     - \"3001:3000\"\n\
         \x20   environment:\n\
         \x20     - GF_AUTH_ANONYMOUS_ENABLED=true\n\
         \x20     - GF_AUTH_ANONYMOUS_ORG_ROLE=Admin\n\
         \x20   volumes:\n\
         \x20     - ./grafana/provisioning:/etc/grafana/provisioning:ro\n\
         \x20     - ./grafana/dashboards:/var/lib/grafana/dashboards:ro\n",
    );
    if full {
        doc.push_str(
            "\n\
             \x20 loki:\n\
             \x20   image: grafana/loki:3.2.1\n\
             \x20   ports:\n\
             \x20     - \"3100:3100\"\n\n\
             \x20 tempo:\n\
             \x20   image: grafana/tempo:2.6.1\n\
             \x20   command: [\"-config.file=/etc/tempo.yaml\"]\n\
             \x20   ports:\n\
             \x20     - \"3200:3200\"\n\
             \x20     - \"4318:4318\"\n\
             \x20   volumes:\n\
             \x20     - ./tempo.yaml:/etc/tempo.yaml:ro\n",
        );
    }
    doc
}

#[allow(unknown_lints, clippy::assert_is_empty)]
#[cfg(test)]
mod tests {
    use super::*;

    /// Every family `blok-server` and `blokctl serve` emit (ADR 0031).
    const EMITTED: &[&str] = &[
        "blok_process_uptime_seconds",
        "blok_http_requests_in_flight",
        "blok_metrics_collectors_timed_out",
        "blok_workflow_runs_total",
        "blok_workflow_duration_ms",
        "blok_step_duration_ms",
        "blok_step_retries_total",
        "blok_node_calls_total",
        "blok_node_errors_total",
        "blok_sql_duration_ms",
        "blok_journal_up",
        "blok_durable_runs",
        "blok_durable_runs_due",
        "blok_durable_runs_orphaned",
        "blok_durable_runs_retrying",
        "blok_durable_run_oldest_age_seconds",
        "blok_durable_run_due_lag_seconds",
        "blok_trace_writer_queued",
        "blok_trace_writer_rows_written_total",
        "blok_trace_writer_rows_dropped_total",
        "blok_trace_writer_rows_failed_total",
        "blok_trace_writer_runs_left_out_total",
        "blok_db_pool_connections",
        "blok_db_pool_max_connections",
        "blok_otlp_spans_exported_total",
        "blok_otlp_spans_dropped_total",
        "blok_otlp_spans_failed_total",
    ];

    fn referenced(text: &str) -> Vec<String> {
        let mut names = Vec::new();
        for (idx, _) in text.match_indices("blok_") {
            let name: String = text[idx..]
                .chars()
                .take_while(|c| c.is_ascii_lowercase() || *c == '_' || c.is_ascii_digit())
                .collect();
            let family = ["_bucket", "_sum", "_count"]
                .iter()
                .find_map(|suffix| name.strip_suffix(suffix))
                .unwrap_or(&name)
                .to_owned();
            names.push(family);
        }
        names
    }

    #[test]
    fn alerts_and_dashboard_only_query_families_the_server_emits() {
        let alerts = render_alerts_yml("gw", &AlertTuning::default()).unwrap();
        assert_eq!(alerts, ALERTS_YML.replace("__PROJECT__", "gw"));
        let dashboard = render_grafana_overview_dashboard("gw");
        for text in [&alerts, &dashboard] {
            for name in referenced(text) {
                assert!(EMITTED.contains(&name.as_str()), "{name} is not emitted");
            }
        }
        assert!(alerts.contains("up{job=\"gw\"}"));
        let parsed: serde_json::Value = serde_json::from_str(&dashboard).unwrap();
        assert_eq!(
            parsed["panels"].as_array().unwrap().len(),
            DASHBOARD_PANELS.len()
        );
    }

    #[test]
    fn blok_json_leaves_business_codes_out_and_changes_a_severity() {
        let tuning: AlertTuning = serde_json::from_value(serde_json::json!({
            "ignoreCodes": ["card_declined", "not_found"],
            "severity": { "BlokStepRetries": "info" },
        }))
        .unwrap();
        let text = render_alerts_yml("gw", &tuning).unwrap();
        let left_out = r#"{status="error",code!~"card_declined|not_found"}[5m]"#;
        assert_eq!(text.matches(left_out).count(), 2, "{text}");
        assert_eq!(text.matches("severity: info").count(), 1);
        for wrong in [
            serde_json::json!({ "severity": { "BlokStepRetry": "info" } }),
            serde_json::json!({ "severity": { "BlokStepRetries": "a b" } }),
            serde_json::json!({ "ignoreCodes": ["a\"} or vector(1)"] }),
        ] {
            let wrong: AlertTuning = serde_json::from_value(wrong).unwrap();
            assert!(render_alerts_yml("gw", &wrong).is_err(), "{wrong:?}");
        }
    }

    /// Studio's importer tests read the committed copy of the Grafana overview: it must stay
    /// what `obs add dashboards` writes (`BLOK_BLESS_FIXTURES=1` rewrites it).
    #[test]
    fn the_blok_overview_is_the_grafana_overview_imported_with_no_warning() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/grafana-import/blok-overview.grafana.json");
        let grafana = render_grafana_overview_dashboard("gw");
        if std::env::var_os("BLOK_BLESS_FIXTURES").is_some() {
            std::fs::write(&fixture, &grafana).unwrap();
        }
        assert_eq!(std::fs::read_to_string(&fixture).unwrap(), grafana);
        let value: serde_json::Value = serde_json::from_str(&grafana).unwrap();
        let imported = crate::commands::obs::grafana_import::import_grafana(&value).unwrap();
        assert!(imported.warnings.is_empty(), "{:?}", imported.warnings);
        let blok: serde_json::Value =
            serde_json::from_str(&render_blok_overview_dashboard("gw")).unwrap();
        assert_eq!(blok, imported.dashboard);
        let panels = blok["panels"].as_array().unwrap();
        assert_eq!(panels.len(), DASHBOARD_PANELS.len());
        assert!(
            panels
                .iter()
                .all(|p| p["queries"].as_array().is_some_and(|q| !q.is_empty()))
        );
        let journal_lag = panels
            .iter()
            .find(|p| p["title"] == "Journal lag (s)")
            .unwrap();
        assert_eq!(
            journal_lag["queries"][0]["expr"],
            "max(blok_durable_run_due_lag_seconds)"
        );
        assert_eq!(journal_lag["noValue"], "0");
    }
}
