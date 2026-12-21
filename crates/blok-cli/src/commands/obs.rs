//! `blokctl obs list|add|remove|status` — Laravel-style opt-in modular observability packages.
//!
//! New Blok projects start minimal (zero Prometheus/Grafana/Loki/Tempo bloat). Developers opt into
//! only the observability layers their app needs via `blokctl obs add <module>`.

pub mod alerting;
pub mod wire;

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;

use crate::commands::obs_templates::{
    GRAFANA_DASHBOARD_PROVIDER_YML, TEMPO_YML, render_alerts_yml, render_docker_compose,
    render_grafana_datasources, render_grafana_overview_dashboard, render_prometheus_yml,
};
use crate::project::{BlokProjectConfig, cli_io, write_project_file};

/// Descriptor for one opt-in observability module.
#[derive(Debug, Clone, Copy)]
pub struct ObsModuleSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub deps: &'static [&'static str],
}

pub const OBS_MODULES: &[ObsModuleSpec] = &[
    ObsModuleSpec {
        id: "metrics",
        label: "Prometheus Metrics",
        description: "GET /metrics: runs by outcome and code, run/step latency histograms, retries, durable runs, journal lag, ctx.sql, pool, trace writer.",
        deps: &[],
    },
    ObsModuleSpec {
        id: "logging",
        label: "Structured JSON Logging",
        description: "NDJSON logs to stderr with the request's trace_id (Grafana Loki / Promtail / CloudWatch ready).",
        deps: &[],
    },
    ObsModuleSpec {
        id: "tracing",
        label: "OTLP Distributed Tracing",
        description: "OTLP/HTTP export: a run is one trace, a span per step; honors the incoming W3C traceparent.",
        deps: &[],
    },
    ObsModuleSpec {
        id: "alerting",
        label: "Alert Rules",
        description: "Payment-gateway alert rules (errors, p99, retries, stuck runs, journal lag, lost telemetry): Prometheus rules, or with --backend blok evaluated by BLOK and delivered through the mail, notifications or webhooks blocks.",
        deps: &["metrics"],
    },
    ObsModuleSpec {
        id: "dashboards",
        label: "Grafana Dashboards",
        description: "Grafana dashboard (rates, errors by code, p50/p95/p99, retries, durable runs, pool) + datasources.",
        deps: &["metrics"],
    },
    ObsModuleSpec {
        id: "stack",
        label: "Local Observability Stack",
        description: "Docker Compose stack (--tier lite: Prometheus+Grafana | --tier full: +Loki+Tempo).",
        deps: &["metrics", "dashboards"],
    },
];

/// `blokctl obs list` — lists all modular observability packages and installation status.
pub fn cmd_obs_list(project_dir: &Path) -> String {
    let installed = BlokProjectConfig::load(project_dir)
        .map(|p| p.observability.modules)
        .unwrap_or_default();
    let mut out = String::from("Modular Blok Observability Packages (opt-in):\n");
    for m in OBS_MODULES {
        let tag = if installed.contains(m.id) {
            "[INSTALLED]"
        } else {
            "[available]"
        };
        let deps = if m.deps.is_empty() {
            String::new()
        } else {
            format!(" (requires: {})", m.deps.join(", "))
        };
        let _ = writeln!(
            &mut out,
            "  {tag} {:<12} {:<26}{deps}\n             {}",
            m.id, m.label, m.description
        );
    }
    out
}

/// `blokctl obs add <module> [--tier lite|full] [--otlp-endpoint <url>] [--port <scrape-port>]`.
pub fn cmd_obs_add(
    project_dir: &Path,
    module_id: &str,
    tier: &str,
    otlp_endpoint: Option<&str>,
    scrape_port: u16,
) -> Result<String, BlokError> {
    let alerts = AlertsOptions {
        backend: "prometheus",
        notify: &[],
    };
    cmd_obs_add_with(
        project_dir,
        module_id,
        tier,
        otlp_endpoint,
        scrape_port,
        &alerts,
    )
}

/// Where `alerting` rules run: `prometheus` (rules for a Prometheus server) or `blok` (BLOK
/// evaluates `alerts/rules.json`; `notify` as `mail:<address>`, `notifications:<user>`,
/// `webhooks:<url>`).
#[derive(Debug, Clone, Copy)]
pub struct AlertsOptions<'a> {
    pub backend: &'a str,
    pub notify: &'a [String],
}

/// `blokctl obs add ... [--backend prometheus|blok] [--notify <via>:<target>]...`.
pub fn cmd_obs_add_with(
    project_dir: &Path,
    module_id: &str,
    tier: &str,
    otlp_endpoint: Option<&str>,
    scrape_port: u16,
    alerts: &AlertsOptions<'_>,
) -> Result<String, BlokError> {
    let spec = find_module(module_id)?;
    let full_tier = parse_tier(tier)?;
    let blok_alerts = parse_backend(spec.id, alerts)?;
    let mut written = Vec::new();
    let mut notes = String::new();
    if let Some(targets) = &blok_alerts {
        let name = BlokProjectConfig::load(project_dir)?.name;
        notes = alerting::scaffold_blok_alerting(project_dir, &name, targets, &mut written)?;
    }
    let mut project = BlokProjectConfig::load(project_dir)?;
    if blok_alerts.is_some() && vias_exclusive(project_dir) {
        // Its steps each run for one `via` only: none follows another's effect.
        let allow = project
            .verify_allow
            .entry(blok_alerting::DEFAULT_NOTIFY_WORKFLOW.to_owned())
            .or_default();
        if !allow.iter().any(|r| r == "no-undo") {
            allow.push("no-undo".to_owned());
        }
    }

    let mut to_enable: Vec<&str> = spec.deps.to_vec();
    to_enable.push(spec.id);
    if spec.id == "stack" && full_tier {
        to_enable.extend_from_slice(&["logging", "tracing", "alerting"]);
    }
    for id in &to_enable {
        project.observability.modules.insert((*id).to_owned());
    }
    if spec.id == "stack" {
        project.observability.stack_tier = Some(if full_tier { "full" } else { "lite" }.to_owned());
    }
    if let Some(ep) = otlp_endpoint {
        project.observability.otlp_endpoint = Some(ep.to_owned());
    } else if to_enable.contains(&"tracing") && project.observability.otlp_endpoint.is_none() {
        project.observability.otlp_endpoint = Some("http://127.0.0.1:4318".to_owned());
    }

    scaffold_enabled_obs_files(project_dir, &project, scrape_port, &mut written)?;
    project.save(project_dir)?;

    let mut out = format!(
        "Enabled observability module \"{}\" in blok.json (active: {}).\n",
        spec.id,
        project
            .observability
            .modules
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", ")
    );
    for rel in &written {
        let _ = writeln!(&mut out, "  - {rel}");
    }
    out.push_str(&notes);
    if blok_alerts.is_some() {
        out.push_str(
            "\nBLOK evaluates alerts/rules.json under `blokctl serve` and starts workflows/alerts/notify@1 for each notification.\n",
        );
    }
    if spec.id == "stack" {
        out.push_str(
            "\nStart the stack with:\n  docker compose -f observability/docker-compose.yml up -d\n  Grafana:    http://localhost:3001\n  Prometheus: http://localhost:9090\n",
        );
    }
    Ok(out)
}

/// `blokctl obs remove <module>` — disables a module in `blok.json` and removes its generated files.
pub fn cmd_obs_remove(project_dir: &Path, module_id: &str) -> Result<String, BlokError> {
    let spec = find_module(module_id)?;
    let mut project = BlokProjectConfig::load(project_dir)?;
    let removed = project.observability.modules.remove(spec.id);
    if spec.id == "stack" {
        project.observability.stack_tier = None;
        remove_if_exists(&project_dir.join("observability/docker-compose.yml"));
        remove_if_exists(&project_dir.join("observability/prometheus.yml"));
        remove_if_exists(&project_dir.join("observability/tempo.yaml"));
    } else if spec.id == "alerting" {
        let _ = std::fs::remove_dir_all(project_dir.join("observability/alerts"));
    } else if spec.id == "dashboards" {
        let _ = std::fs::remove_dir_all(project_dir.join("observability/grafana"));
    } else if spec.id == "tracing" {
        project.observability.otlp_endpoint = None;
    }
    project.save(project_dir)?;
    if removed {
        Ok(format!(
            "Removed observability module \"{}\" from blok.json.\n",
            spec.id
        ))
    } else {
        Ok(format!(
            "Observability module \"{}\" was not enabled.\n",
            spec.id
        ))
    }
}

/// `blokctl obs status` — displays active observability layers and configured endpoints.
pub fn cmd_obs_status(project_dir: &Path) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    if project.observability.modules.is_empty() {
        return Ok(
            "Observability: minimal (no extra modules installed).\nRun `blokctl obs list` to see optional packages.\n"
                .to_owned(),
        );
    }
    let mut out = format!("Observability status for \"{}\":\n", project.name);
    for m in &project.observability.modules {
        let _ = writeln!(&mut out, "  [ACTIVE] {m}");
    }
    if project.observability.has("metrics") {
        out.push_str("  Endpoint: GET /metrics (Prometheus text 0.0.4)\n");
    }
    out.push_str("  Probes:   GET /health (alive), GET /ready (database and workers usable)\n");
    if let Some(ep) = &project.observability.otlp_endpoint {
        let _ = writeln!(&mut out, "  OTLP:     {ep}/v1/traces");
    }
    if let Some(tier) = &project.observability.stack_tier {
        let _ = writeln!(
            &mut out,
            "  Stack:    observability/docker-compose.yml (tier: {tier})"
        );
    }
    Ok(out)
}

fn scaffold_enabled_obs_files(
    project_dir: &Path,
    project: &BlokProjectConfig,
    scrape_port: u16,
    written: &mut Vec<String>,
) -> Result<(), BlokError> {
    let full = project.observability.stack_tier.as_deref() == Some("full");
    // An app with alerts/rules.json has BLOK evaluate its rules (`--backend blok`).
    let prometheus_alerts = project.observability.has("alerting")
        && !project_dir.join(blok_alerting::RULES_FILE).is_file();
    if prometheus_alerts {
        write_project_file(
            project_dir,
            "observability/alerts/blok-alerts.yml",
            &render_alerts_yml(&project.name),
            written,
        )?;
    }
    if project.observability.has("dashboards") {
        write_project_file(
            project_dir,
            "observability/grafana/provisioning/datasources/datasources.yml",
            &render_grafana_datasources(full),
            written,
        )?;
        write_project_file(
            project_dir,
            "observability/grafana/provisioning/dashboards/dashboards.yml",
            GRAFANA_DASHBOARD_PROVIDER_YML,
            written,
        )?;
        write_project_file(
            project_dir,
            "observability/grafana/dashboards/blok-overview.json",
            &render_grafana_overview_dashboard(&project.name),
            written,
        )?;
    }
    if project.observability.has("stack") {
        let alerts_dir = project_dir.join("observability/alerts");
        std::fs::create_dir_all(&alerts_dir).map_err(|e| cli_io("mkdir alerts", &e))?;
        write_project_file(
            project_dir,
            "observability/prometheus.yml",
            &render_prometheus_yml(&project.name, scrape_port, prometheus_alerts),
            written,
        )?;
        write_project_file(
            project_dir,
            "observability/docker-compose.yml",
            &render_docker_compose(full),
            written,
        )?;
        if full {
            write_project_file(project_dir, "observability/tempo.yaml", TEMPO_YML, written)?;
        }
    }
    Ok(())
}

/// Whether the notify workflow has more than one step (its steps exclude each other by `via`).
fn vias_exclusive(project_dir: &Path) -> bool {
    std::fs::read_to_string(project_dir.join(alerting::NOTIFY_WORKFLOW_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|wf| wf["steps"].as_array().map(Vec::len))
        .is_some_and(|n| n > 1)
}

/// The targets for `--backend blok` (`None`: Prometheus), refusing options that do not apply.
fn parse_backend(
    module: &str,
    alerts: &AlertsOptions<'_>,
) -> Result<Option<Vec<blok_alerting::NotifyTarget>>, BlokError> {
    let err = |m: &str| Err(BlokError::invalid_input(m, "cli.obs"));
    match alerts.backend.trim().to_ascii_lowercase().as_str() {
        "prometheus" if alerts.notify.is_empty() => Ok(None),
        "prometheus" => err("--notify needs --backend blok"),
        "blok" if module == "alerting" => alerts
            .notify
            .iter()
            .map(|raw| alerting::parse_notify(raw))
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        "blok" => err("--backend blok is for `blokctl obs add alerting`"),
        other => err(&format!(
            "Invalid --backend \"{other}\": expected `prometheus` or `blok`."
        )),
    }
}

fn find_module(raw: &str) -> Result<&'static ObsModuleSpec, BlokError> {
    let q = raw.trim().to_ascii_lowercase();
    OBS_MODULES.iter().find(|m| m.id == q).ok_or_else(|| {
        let names: Vec<&str> = OBS_MODULES.iter().map(|m| m.id).collect();
        BlokError::invalid_input(
            format!(
                "Unknown observability module \"{raw}\". Available: {}.",
                names.join(", ")
            ),
            "cli.obs",
        )
    })
}

fn parse_tier(raw: &str) -> Result<bool, BlokError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "lite" => Ok(false),
        "full" => Ok(true),
        other => Err(BlokError::invalid_input(
            format!("Invalid --tier \"{other}\": expected `lite` or `full`."),
            "cli.obs",
        )),
    }
}

fn remove_if_exists(path: &Path) {
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
}
