//! `blokctl obs list|add|remove|status` — Laravel-style opt-in modular observability packages.
//!
//! New Blok projects start minimal (zero Prometheus/Grafana/Loki/Tempo bloat). Developers opt into
//! only the observability layers their app needs via `blokctl obs add <module>`.

pub mod alerting;
pub mod app_metrics;
pub mod backend;
pub mod grafana_import;
pub mod wire;

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;

use crate::commands::obs_templates::{
    GRAFANA_DASHBOARD_PROVIDER_YML, TEMPO_YML, render_alerts_yml, render_blok_overview_dashboard,
    render_docker_compose, render_grafana_datasources, render_grafana_overview_dashboard,
    render_prometheus_yml,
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
        label: "Dashboards",
        description: "The BLOK overview (rates, errors by code, p50/p95/p99, retries, durable runs, pool): Grafana dashboard + datasources, or --backend blok for dashboards/blok-overview.json drawn by Studio.",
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
    obs_add(
        project_dir,
        module_id,
        tier,
        otlp_endpoint,
        scrape_port,
        &alerts,
        None,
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
    obs_add(
        project_dir,
        module_id,
        tier,
        otlp_endpoint,
        scrape_port,
        alerts,
        None,
    )
}

/// `obs add` with `--backend`: for `metrics`, `prometheus` (the default) or `blok` (the app keeps
/// its own series); for `logging`, `stderr` (the default) or `blok` (the app keeps its own
/// lines); for `dashboards`, `grafana` (the default: Grafana JSON under
/// `observability/grafana/`) or `blok` (`dashboards/blok-overview.json`, drawn by Studio).
pub fn cmd_obs_add_with_backend(
    project_dir: &Path,
    module_id: &str,
    tier: &str,
    otlp_endpoint: Option<&str>,
    scrape_port: u16,
    backend: Option<&str>,
) -> Result<String, BlokError> {
    let alerts = AlertsOptions {
        backend: "prometheus",
        notify: &[],
    };
    obs_add(
        project_dir,
        module_id,
        tier,
        otlp_endpoint,
        scrape_port,
        &alerts,
        backend,
    )
}

fn obs_add(
    project_dir: &Path,
    module_id: &str,
    tier: &str,
    otlp_endpoint: Option<&str>,
    scrape_port: u16,
    alerts: &AlertsOptions<'_>,
    backend: Option<&str>,
) -> Result<String, BlokError> {
    let spec = find_module(module_id)?;
    let full_tier = parse_tier(tier)?;
    let blok_alerts = parse_backend(spec.id, alerts)?;
    let mut written = Vec::new();
    let notes = scaffold_alerts(project_dir, blok_alerts.as_deref(), &mut written)?;
    let mut project = BlokProjectConfig::load(project_dir)?;
    if blok_alerts.is_some() && vias_exclusive(project_dir) {
        allow_notify_no_undo(&mut project);
    }
    if let Some(raw) = backend {
        set_backend(&mut project, spec.id, raw)?;
    }
    if blok_alerts.is_some() {
        // The rules are evaluated over the series the app keeps.
        project.observability.metrics_backend = Some("blok".to_owned());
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
    out.push_str(&next_steps(&project, spec.id, blok_alerts.is_some()));
    Ok(out)
}

/// What `obs add` says after the files it wrote.
fn next_steps(project: &BlokProjectConfig, module: &str, blok_alerts: bool) -> String {
    let mut out = String::new();
    if blok_alerts {
        out.push_str(
            "\nBLOK evaluates alerts/rules.json under `blokctl serve --workers` over the metrics the app keeps, and starts workflows/alerts/notify@1 for each notification.\n",
        );
    }
    if module == "dashboards" && project.observability.dashboards_backend.as_deref() == Some("blok")
    {
        out.push_str(
            "\nOpen Studio (blokctl dev, /__blok/dashboards) to see dashboards/blok-overview.json. Its panels query the app's metrics backend: blokctl obs add metrics --backend blok.\n",
        );
    }
    if kept_by_blok(project, module) {
        out.push_str(
            "\nWhat the app keeps is in .blok/observability/. In production put that folder on a volume, or point BLOK_OBSERVABILITY_DIR at one: without it a redeploy starts empty.\n",
        );
    }
    if module == "stack" {
        out.push_str(
            "\nStart the stack with:\n  docker compose -f observability/docker-compose.yml up -d\n  Grafana:    http://localhost:3001\n  Prometheus: http://localhost:9090\n",
        );
    }
    out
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
        remove_if_exists(&project_dir.join("dashboards/blok-overview.json"));
        project.observability.dashboards_backend = None;
    } else if spec.id == "metrics" {
        project.observability.metrics_backend = None;
    } else if spec.id == "logging" {
        project.observability.logging_backend = None;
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
    if project.observability.keeps_metrics() {
        out.push_str(
            "  Metrics:  kept by the app, read in Studio (GET /__blok/api/metrics/query)\n",
        );
    }
    if project.observability.keeps_logs() {
        out.push_str("  Logs:     kept by the app, read in Studio (GET /__blok/api/logs/search)\n");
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
            &render_alerts_yml(&project.name, &project.observability.alerts)?,
            written,
        )?;
    }
    if project.observability.has("dashboards") {
        scaffold_dashboards(project_dir, project, full, written)?;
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

/// With `--backend blok`, writes `alerts/rules.json` and the notify workflow; returns notes.
fn scaffold_alerts(
    project_dir: &Path,
    targets: Option<&[blok_alerting::NotifyTarget]>,
    written: &mut Vec<String>,
) -> Result<String, BlokError> {
    let Some(targets) = targets else {
        return Ok(String::new());
    };
    let project = BlokProjectConfig::load(project_dir)?;
    alerting::scaffold_blok_alerting(project_dir, &project, targets, written)
}

/// Its steps each run for one `via` only: none follows another's effect.
fn allow_notify_no_undo(project: &mut BlokProjectConfig) {
    let allow = project
        .verify_allow
        .entry(blok_alerting::DEFAULT_NOTIFY_WORKFLOW.to_owned())
        .or_default();
    if !allow.iter().any(|r| r == "no-undo") {
        allow.push("no-undo".to_owned());
    }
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

/// The BLOK overview: `dashboards/blok-overview.json` for Studio (`--backend blok`), and the
/// Grafana files when Grafana shows it (the default backend, or the stack's Grafana).
fn scaffold_dashboards(
    project_dir: &Path,
    project: &BlokProjectConfig,
    full: bool,
    written: &mut Vec<String>,
) -> Result<(), BlokError> {
    let blok_dashboards = project.observability.dashboards_backend.as_deref() == Some("blok");
    if blok_dashboards {
        write_project_file(
            project_dir,
            "dashboards/blok-overview.json",
            &render_blok_overview_dashboard(&project.name),
            written,
        )?;
    }
    // The stack's Grafana needs its dashboards whatever the backend.
    if !blok_dashboards || project.observability.has("stack") {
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
    Ok(())
}

/// `blokctl obs import-grafana <file> [--out dashboards/<name>.json] [--force]`: converts a
/// Grafana dashboard into a BLOK dashboard Studio draws (CLOUD-13).
pub fn cmd_obs_import_grafana(
    project_dir: &Path,
    file: &Path,
    out: Option<&str>,
    force: bool,
) -> Result<String, BlokError> {
    let source = project_dir.join(file);
    let text =
        std::fs::read_to_string(&source).map_err(|e| cli_io("read Grafana dashboard", &e))?;
    let value: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
        BlokError::invalid_input(format!("{} is not JSON: {e}", file.display()), "cli.obs")
    })?;
    let imported = grafana_import::import_grafana(&value)
        .map_err(|why| BlokError::invalid_input(why, "cli.obs"))?;
    let title = imported.dashboard["title"].as_str().unwrap_or("dashboard");
    let rel = out.map_or_else(
        || {
            format!(
                "dashboards/{}.json",
                grafana_import::dashboard_file_stem(title)
            )
        },
        str::to_owned,
    );
    if project_dir.join(&rel).exists() && !force {
        return Err(BlokError::invalid_input(
            format!(
                "{rel} already exists; pass --force to replace it or --out to write elsewhere."
            ),
            "cli.obs",
        ));
    }
    let body = serde_json::to_string_pretty(&imported.dashboard)
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.obs"))?;
    let mut written = Vec::new();
    write_project_file(project_dir, &rel, &format!("{body}\n"), &mut written)?;
    let panels = imported.dashboard["panels"].as_array().map_or(0, Vec::len);
    let mut report = format!("Wrote {rel}: \"{title}\", {panels} panels.\n");
    if imported.warnings.is_empty() {
        report.push_str("Every panel converted.\n");
    } else {
        let _ = writeln!(&mut report, "{} warnings:", imported.warnings.len());
        for w in &imported.warnings {
            let _ = writeln!(&mut report, "  - {w}");
        }
    }
    report.push_str("Studio shows it under Dashboards (blokctl dev, /__blok/dashboards).\n");
    Ok(report)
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

/// Writes `--backend` into `blok.json`: `blok`, or the module's default (stored as absent).
fn set_backend(project: &mut BlokProjectConfig, module: &str, raw: &str) -> Result<(), BlokError> {
    let obs = &mut project.observability;
    let (slot, default) = match module {
        "dashboards" => (&mut obs.dashboards_backend, "grafana"),
        "metrics" => (&mut obs.metrics_backend, "prometheus"),
        "logging" => (&mut obs.logging_backend, "stderr"),
        _ => {
            return Err(BlokError::invalid_input(
                format!(
                    "--backend applies to `metrics`, `logging`, `dashboards` and `alerting`, not `{module}`."
                ),
                "cli.obs",
            ));
        }
    };
    *slot = match raw.trim().to_ascii_lowercase().as_str() {
        "blok" => Some("blok".to_owned()),
        other if other == default => None,
        other => {
            return Err(BlokError::invalid_input(
                format!("Invalid --backend \"{other}\": expected `{default}` or `blok`."),
                "cli.obs",
            ));
        }
    };
    Ok(())
}

/// Whether the module just added has the app keep files of its own.
fn kept_by_blok(project: &BlokProjectConfig, module: &str) -> bool {
    match module {
        "metrics" | "alerting" => project.observability.keeps_metrics(),
        "logging" => project.observability.keeps_logs(),
        _ => false,
    }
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
