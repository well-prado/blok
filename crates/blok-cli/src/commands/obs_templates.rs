//! Rendered templates for opt-in Blok 3 observability modules (Prometheus, Grafana, Loki, Tempo, Alerts).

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

pub fn render_alerts_yml(project_name: &str) -> String {
    format!(
        "groups:\n\
         \x20 - name: blok-{project_name}-alerts\n\
         \x20   rules:\n\
         \x20     - alert: BlokHighErrorRate\n\
         \x20       expr: |\n\
         \x20         sum(rate(blok_workflow_runs_total{{status=\"error\"}}[5m]))\n\
         \x20         / clamp_min(sum(rate(blok_workflow_runs_total[5m])), 1) > 0.05\n\
         \x20       for: 2m\n\
         \x20       labels:\n\
         \x20         severity: critical\n\
         \x20       annotations:\n\
         \x20         summary: \"Blok workflow error rate exceeded 5%\"\n\
         \x20     - alert: BlokHighP95Latency\n\
         \x20       expr: |\n\
         \x20         histogram_quantile(0.95, sum(rate(blok_workflow_duration_ms_bucket[5m])) by (le, workflow)) > 1000\n\
         \x20       for: 5m\n\
         \x20       labels:\n\
         \x20         severity: warning\n\
         \x20       annotations:\n\
         \x20         summary: \"Blok workflow p95 latency exceeded 1000ms\"\n"
    )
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

pub fn render_grafana_overview_dashboard(project_name: &str) -> String {
    format!(
        r#"{{
  "title": "Blok 3 — {project_name} Overview",
  "uid": "blok-overview",
  "schemaVersion": 39,
  "refresh": "5s",
  "panels": [
    {{
      "id": 1,
      "type": "stat",
      "title": "Workflow Runs / sec",
      "gridPos": {{ "x": 0, "y": 0, "w": 8, "h": 6 }},
      "targets": [{{ "expr": "sum(rate(blok_workflow_runs_total[1m]))" }}]
    }},
    {{
      "id": 2,
      "type": "stat",
      "title": "Error Rate (%)",
      "gridPos": {{ "x": 8, "y": 0, "w": 8, "h": 6 }},
      "targets": [{{ "expr": "100 * sum(rate(blok_workflow_runs_total{{status=\"error\"}}[5m])) / clamp_min(sum(rate(blok_workflow_runs_total[5m])), 1)" }}]
    }},
    {{
      "id": 3,
      "type": "timeseries",
      "title": "Workflow p95 Latency (ms)",
      "gridPos": {{ "x": 16, "y": 0, "w": 8, "h": 6 }},
      "targets": [{{ "expr": "histogram_quantile(0.95, sum(rate(blok_workflow_duration_ms_bucket[5m])) by (le, workflow))" }}]
    }},
    {{
      "id": 4,
      "type": "timeseries",
      "title": "Node Calls by Status",
      "gridPos": {{ "x": 0, "y": 6, "w": 12, "h": 8 }},
      "targets": [{{ "expr": "sum by (node, status) (rate(blok_node_calls_total[1m]))" }}]
    }},
    {{
      "id": 5,
      "type": "timeseries",
      "title": "Node Errors by Code",
      "gridPos": {{ "x": 12, "y": 6, "w": 12, "h": 8 }},
      "targets": [{{ "expr": "sum by (node, code) (rate(blok_node_errors_total[5m]))" }}]
    }}
  ]
}}
"#
    )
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
         \x20   image: prom/prometheus:v2.55.1\n\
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
