//! BLOK's own edge in front of apps (plan P1-7, CLOUD-46) and its upgrade without downtime
//! (CLOUD-49): `blokctl edge --config edge.json` serves several apps from one process, and the
//! `"edge"` section of `blok.json` makes `blokctl serve` listen on :443 and :80 in front of
//! itself. TLS, routing and draining are `blok-router`'s; this module reads the configuration,
//! swaps it when the file changes, and reports the edge's state.

pub mod acme;
pub mod admin;
pub mod certinfo;
pub mod config;
pub mod gates;
pub mod runtime;
pub mod status;

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use blok_domain::{BlokError, ErrorCategory};
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub use config::{AdminAddr, EdgePlan, load_edge_file, plan_project_edge};
pub use runtime::{Edge, EdgeMode, WATCH_EVERY, spawn_watch};

fn edge_error(code: &str, message: impl Into<String>) -> BlokError {
    BlokError::new(code, message, "cli.edge", ErrorCategory::Configuration)
}

/// `blokctl edge --config <file> [--check]`: serves the file's routes until SIGTERM or Ctrl-C,
/// then drains; with `--check`, only reads and checks the file.
pub async fn cmd_edge(config: &Path, check_only: bool) -> Result<String, BlokError> {
    let plan = load_edge_file(config).map_err(|why| edge_error("edge_config_invalid", why))?;
    if check_only {
        return Ok(describe(&plan, config));
    }
    let (stop_tx, stop) = watch::channel(false);
    let edge = Edge::new(
        plan.clone(),
        EdgeMode::Standalone,
        Some(config.to_path_buf()),
    )
    .map_err(|why| edge_error("edge_config_invalid", why))?;
    let mut tasks = edge
        .listen(&stop)
        .map_err(|why| edge_error("edge_bind_failed", why))?;
    if let Some(addr) = &plan.admin {
        let token = std::env::var(admin::ADMIN_TOKEN_ENV).ok();
        let task = admin::spawn_admin(Arc::clone(&edge), addr, token, stop.clone())
            .map_err(|why| edge_error("edge_bind_failed", why))?;
        tasks.push(task);
    }
    let watch = spawn_watch(Arc::clone(&edge), config.to_path_buf(), WATCH_EVERY, stop);
    eprint!("{}", describe(&plan, config));
    crate::commands::dev::shutdown_signal().await;
    eprintln!(
        "[edge] stopping: no new connections, draining for up to {:?}",
        plan.drain
    );
    let _ = stop_tx.send(true);
    for task in tasks {
        let _ = task.await;
    }
    let _ = watch.await;
    Ok("BLOK edge stopped gracefully.\n".to_owned())
}

/// What the edge serves, for people.
fn describe(plan: &EdgePlan, source: &Path) -> String {
    let mut out = format!("BLOK edge: {} is valid\n", source.display());
    let addr = |a: Option<SocketAddr>| a.map_or_else(|| "off".to_owned(), |a| a.to_string());
    let _ = writeln!(
        out,
        "  Listen:  https {}, http {}, admin {}",
        addr(plan.https),
        addr(plan.http),
        plan.admin
            .as_ref()
            .map_or_else(|| "off".to_owned(), ToString::to_string)
    );
    for route in &plan.routes {
        let ups: Vec<String> = route
            .upstreams
            .iter()
            .map(|u| u.authority().to_string())
            .collect();
        let statics = route
            .options
            .static_dir
            .as_ref()
            .map(|d| format!(" + static {}", d.display()))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  Route:   {} -> {}{statics}",
            if plan.behind_proxy {
                "every host".to_owned()
            } else {
                route.hosts.join(", ")
            },
            if ups.is_empty() && statics.is_empty() {
                "nothing running (503)".to_owned()
            } else {
                ups.join(", ")
            }
        );
    }
    for gate in &plan.gates {
        let _ = writeln!(
            out,
            "  Gate:    {} -> {}",
            gate.listen,
            gate.instance.authority()
        );
    }
    describe_certs(&mut out, plan);
    if let Some(acme) = &plan.acme {
        let _ = writeln!(
            out,
            "  ACME:    {} at {} for {}",
            acme.email,
            acme::directory(acme),
            plan.uncovered_hosts().join(", ")
        );
    }
    out
}

fn describe_certs(out: &mut String, plan: &EdgePlan) {
    for cert in &plan.certs {
        let until = cert.not_after.map(|t| t.to_rfc3339()).unwrap_or_default();
        let _ = writeln!(
            out,
            "  Cert:    {} ({}) until {until}",
            cert.cert_file.display(),
            cert.entry.hosts.join(", ")
        );
    }
    for cert in &plan.skipped_certs {
        let _ = writeln!(
            out,
            "  Skipped: the certificate for {}: {}",
            cert.hosts.join(", "),
            cert.why
        );
    }
}

/// The edge `blokctl serve` runs in front of the app when `blok.json` has `"edge"`.
#[derive(Debug)]
pub struct ServeEdge {
    pub edge: Arc<Edge>,
    /// Where the app must listen when the edge took its address (`"behindProxy"`).
    pub app: Option<SocketAddr>,
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl ServeEdge {
    /// Stops accepting and waits for the listeners to drain.
    pub async fn stop(self) {
        let _ = self.stop.send(true);
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

/// The address the edge reaches an app on that listens on `host:port`: loopback for a wildcard.
pub fn loopback_upstream(host: &str, port: u16) -> String {
    let ip = match host.parse::<IpAddr>() {
        Ok(ip) if !ip.is_unspecified() => ip,
        Ok(IpAddr::V6(_)) => IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
        _ => IpAddr::V4(Ipv4Addr::LOCALHOST),
    };
    SocketAddr::new(ip, port).to_string()
}

/// Starts the edge of `blok.json`'s `"edge"` for an app on `host:port`; `None` without one.
pub fn start_for_serve(
    project_dir: &Path,
    raw: Option<&Value>,
    host: &str,
    port: u16,
) -> Result<Option<ServeEdge>, BlokError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let invalid = |why: String| edge_error("edge_config_invalid", why);
    let mut plan =
        plan_project_edge(raw, project_dir, &loopback_upstream(host, port)).map_err(invalid)?;
    let mut app = None;
    if plan.behind_proxy {
        let address = format!("{host}:{port}");
        let taken = address
            .parse()
            .map_err(|_| invalid(format!("behindProxy: --host {host:?} is not an IP address")))?;
        let free = free_loopback().map_err(|e| edge_error("edge_bind_failed", e.to_string()))?;
        plan = plan_project_edge(raw, project_dir, &free.to_string()).map_err(invalid)?;
        plan.http = Some(taken);
        app = Some(free);
    }
    let edge = Edge::new(
        plan.clone(),
        EdgeMode::Serve,
        Some(project_dir.join("blok.json")),
    )
    .map_err(|why| edge_error("edge_config_invalid", why))?;
    let (stop, rx) = watch::channel(false);
    let tasks = edge
        .listen(&rx)
        .map_err(|why| edge_error("edge_bind_failed", why))?;
    eprint!("{}", describe(&plan, &project_dir.join("blok.json")));
    Ok(Some(ServeEdge {
        edge,
        app,
        stop,
        tasks,
    }))
}

/// A loopback port nothing listens on now.
fn free_loopback() -> std::io::Result<SocketAddr> {
    std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()
}

#[async_trait::async_trait]
impl blok_server::studio_api::edge::EdgeStatus for Edge {
    async fn status(&self) -> Value {
        Edge::status(self).await
    }
}

/// `blokctl check`: the `"edge"` section of `blok.json` (domains, ACME email, certificate files
/// that exist and parse). A problem fails the check; a host no certificate covers is a note.
pub fn check_report(project_dir: &Path, problems: &mut Vec<String>) -> String {
    let Some(raw) = read_edge_section(project_dir) else {
        return String::new();
    };
    match plan_project_edge(&raw, project_dir, "127.0.0.1:8080") {
        Err(why) => {
            problems.push(format!("blok.json edge: {why}"));
            String::new()
        }
        Ok(plan) => {
            let uncovered = plan.uncovered_hosts();
            if uncovered.is_empty() || plan.acme.is_some() {
                return String::new();
            }
            format!(
                "\nEdge: no certificate covers {}; add one to edge.certs (or edge.acme once ACME is available), \
                 else TLS handshakes for it fail.\n",
                uncovered.join(", ")
            )
        }
    }
}

/// `blok.json`'s `"edge"`, read raw so a malformed section is reported by the edge check.
fn read_edge_section(project_dir: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(project_dir.join("blok.json")).ok()?;
    let doc: Value = serde_json::from_str(&text).ok()?;
    doc.get("edge").cloned()
}

/// The `edge.json` path given on the command line, relative to the project's folder.
pub fn config_path(dir: &Path, config: &Path) -> PathBuf {
    if config.is_absolute() {
        config.to_path_buf()
    } else {
        dir.join(config)
    }
}
