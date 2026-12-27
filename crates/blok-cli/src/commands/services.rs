//! A project made of services (ADR 0038): the root `blok.json` lists them in `services`, each a
//! BLOK app in its own folder. `blokctl check` checks each one, `blokctl dev` runs them all, one
//! port each, every one told where the others answer (`BLOK_SERVICE_<NAME>_URL`), and
//! `blokctl cloud deploy` publishes one app per service in the same group.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory, Workflow};
use blok_engine::HostBinaryProbe;
use serde_json::Value;

use super::dev::DevOptions;
use crate::project::{BlokProjectConfig, ProjectService, service_url_var};

/// A service of the project that lives in a folder of its own.
#[derive(Debug, Clone)]
pub struct LocalService {
    pub name: String,
    pub dir: PathBuf,
    pub spec: ProjectService,
}

/// The services of the root at `project_dir` that have a `path`; empty for an ordinary app or a
/// folder with no readable `blok.json`.
pub fn local_services(project_dir: &Path) -> Vec<LocalService> {
    let Ok(project) = BlokProjectConfig::load(project_dir) else {
        return Vec::new();
    };
    project
        .services
        .iter()
        .filter_map(|(name, spec)| {
            let path = spec.path.as_deref()?;
            Some(LocalService {
                name: name.clone(),
                dir: project_dir.join(path),
                spec: spec.clone(),
            })
        })
        .collect()
}

fn services_error(problems: &[String]) -> BlokError {
    BlokError::new(
        "services_check_failed",
        problems.join("\n"),
        "cli.services",
        ErrorCategory::Validation,
    )
}

/// The `service` every `http/request@1` step names as plain text (not a `${}` template), with
/// the step's workflow, walking conditions, branches and `onError` alike.
pub fn named_services(workflows: &[(String, Workflow)]) -> Vec<(String, String)> {
    fn walk(value: &Value, workflow: &str, out: &mut Vec<(String, String)>) {
        match value {
            Value::Object(map) => {
                let calls_http = map.get("node").and_then(Value::as_str) == Some("http/request@1");
                let service = map
                    .get("inputs")
                    .and_then(|i| i.get("service"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.contains("${"));
                if let (true, Some(service)) = (calls_http, service) {
                    out.push((workflow.to_owned(), service.to_owned()));
                }
                map.values().for_each(|v| walk(v, workflow, out));
            }
            Value::Array(items) => items.iter().for_each(|v| walk(v, workflow, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for (id, workflow) in workflows {
        if let Ok(value) = serde_json::to_value(workflow) {
            walk(&value, id, &mut out);
        }
    }
    out
}

/// Steps that call a service by a name neither the app nor its project knows.
pub fn unknown_service_calls(workflows: &[(String, Workflow)], known: &[String]) -> Vec<String> {
    named_services(workflows)
        .into_iter()
        .filter(|(_, name)| !known.iter().any(|k| k == name))
        .map(|(workflow, name)| {
            format!("{workflow}: http/request@1 calls service \"{name}\", which is not in blok.json services")
        })
        .collect()
}

/// `blokctl check` at a root with services: the `services` entries, then each service's own
/// check, with the names of its siblings known to its `http/request@1` steps.
pub async fn check_services(
    project_dir: &Path,
    db: Option<&str>,
) -> Result<Option<String>, BlokError> {
    let services = local_services(project_dir);
    if services.is_empty() {
        return Ok(None);
    }
    let root = BlokProjectConfig::load(project_dir)?;
    let problems = root.service_problems(project_dir);
    if !problems.is_empty() {
        return Err(services_error(&problems));
    }
    let names: Vec<String> = root.services.keys().cloned().collect();
    let mut out = String::new();
    let mut failed = Vec::new();
    for service in &services {
        let result = Box::pin(check_one(&service.dir, &names, db)).await;
        match result {
            Ok(note) => {
                let _ = writeln!(out, "[{}] {}", service.name, note.trim_end());
            }
            Err(e) => failed.push(format!("[{}] {}", service.name, e.message)),
        }
    }
    if !failed.is_empty() {
        return Err(services_error(&failed));
    }
    let _ = writeln!(out, "Check OK: {} service(s).", services.len());
    Ok(Some(out))
}

async fn check_one(dir: &Path, siblings: &[String], db: Option<&str>) -> Result<String, BlokError> {
    let loaded = crate::project::load_project_units(dir)?;
    let unknown = unknown_calls(dir, &loaded, siblings)?;
    if !unknown.is_empty() {
        return Err(services_error(&unknown));
    }
    crate::commands::workflow::cmd_check_with(dir, db).await
}

/// The calls of a service in `dir` to one that is neither its sibling nor in its own blok.json.
pub(crate) fn unknown_calls(
    dir: &Path,
    loaded: &crate::project::LoadedProject,
    siblings: &[String],
) -> Result<Vec<String>, BlokError> {
    let project = BlokProjectConfig::load(dir)?;
    let mut known: Vec<String> = siblings.to_vec();
    known.extend(project.services.keys().cloned());
    Ok(unknown_service_calls(&loaded.workflows, &known))
}

/// The port each service runs on in `blokctl dev`: its own `port`, else the next one from
/// `base` that no other service claims.
pub fn dev_ports(services: &[LocalService], base: u16) -> Vec<u16> {
    let claimed: Vec<u16> = services.iter().filter_map(|s| s.spec.port).collect();
    let mut next = base;
    services
        .iter()
        .map(|s| {
            s.spec.port.unwrap_or_else(|| {
                while claimed.contains(&next) {
                    next = next.saturating_add(1);
                }
                let port = next;
                next = next.saturating_add(1);
                port
            })
        })
        .collect()
}

/// The variables every service gets in `blokctl dev`: where each service answers.
pub fn dev_env(services: &[LocalService], ports: &[u16], host: &str) -> BTreeMap<String, String> {
    let host = if host == "0.0.0.0" { "127.0.0.1" } else { host };
    services
        .iter()
        .zip(ports)
        .map(|(s, port)| (service_url_var(&s.name), format!("http://{host}:{port}")))
        .collect()
}

/// What `blokctl dev` at a services root passes on to each service's own `blokctl dev`.
#[derive(Debug, Clone)]
pub struct DevServicesOptions {
    pub host: String,
    pub port: u16,
    pub memory: bool,
    pub workers: bool,
    /// Open the Studio of the first service in the browser; each one prints the link of its own.
    pub open: bool,
}

/// `blokctl dev`: every service of a project of services (ADR 0038), else the app itself.
pub(crate) async fn dev_project(
    dir: &Path,
    opts: &DevOptions,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let services = DevServicesOptions {
        host: opts.host.clone(),
        port: opts.port,
        memory: opts.memory,
        workers: opts.workers,
        open: opts.open,
    };
    if let Some(out) = dev_services(dir, &services).await? {
        return Ok(out);
    }
    super::dev::cmd_dev(dir, opts, probe).await
}

/// `blokctl dev` at a root with services: one `blokctl dev` per service, until Ctrl-C or until
/// one of them stops, which stops the others.
pub async fn dev_services(
    project_dir: &Path,
    opts: &DevServicesOptions,
) -> Result<Option<String>, BlokError> {
    let services = local_services(project_dir);
    if services.is_empty() {
        return Ok(None);
    }
    let root = BlokProjectConfig::load(project_dir)?;
    let problems = root.service_problems(project_dir);
    if !problems.is_empty() {
        return Err(services_error(&problems));
    }
    let exe = std::env::current_exe().map_err(|e| {
        BlokError::unexpected(format!("cannot find blokctl itself: {e}"), "cli.services")
    })?;
    let ports = dev_ports(&services, opts.port);
    let urls = dev_env(&services, &ports, &opts.host);
    let tracing = root.observability.otlp_endpoint.clone();
    let mut children = Vec::new();
    for (service, port) in services.iter().zip(&ports) {
        let mut cmd = tokio::process::Command::new(&exe);
        cmd.arg("dev")
            .args(["--host", &opts.host, "--port", &port.to_string()])
            .current_dir(&service.dir)
            .envs(&urls)
            .env("OTEL_SERVICE_NAME", &service.name)
            .kill_on_drop(true);
        if opts.memory {
            cmd.arg("--memory");
        }
        if opts.workers {
            cmd.arg("--workers");
        }
        if opts.open && children.is_empty() {
            cmd.arg("--open");
        }
        if let Some(endpoint) = &tracing {
            cmd.env("BLOK_OBSERVABILITY", "tracing")
                .env("OTEL_EXPORTER_OTLP_ENDPOINT", endpoint);
        }
        let child = cmd.spawn().map_err(|e| {
            BlokError::unexpected(
                format!("could not start service {}: {e}", service.name),
                "cli.services",
            )
        })?;
        eprintln!(
            "blok dev: {} on http://{}:{port} ({})",
            service.name,
            opts.host,
            service.dir.display()
        );
        children.push((service.name.clone(), child));
    }
    let stopped = wait_any(&mut children).await;
    for (_, child) in &mut children {
        let _ = child.kill().await;
    }
    Ok(Some(match stopped {
        Some(name) => format!("Service {name} stopped; the others were stopped with it.\n"),
        None => "Stopped every service.\n".to_owned(),
    }))
}

/// Waits for Ctrl-C or SIGTERM (None) or the first child to exit (its name).
async fn wait_any(children: &mut [(String, tokio::process::Child)]) -> Option<String> {
    let first_exit = async {
        loop {
            for (name, child) in children.iter_mut() {
                if !matches!(child.try_wait(), Ok(None)) {
                    return name.clone();
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    };
    tokio::select! {
        name = first_exit => Some(name),
        () = stop_signal() => None,
    }
}

/// Ctrl-C, or SIGTERM on Unix: either stops every service, never leaving one running alone.
async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(name: &str, port: Option<u16>) -> LocalService {
        LocalService {
            name: name.to_owned(),
            dir: PathBuf::from(name),
            spec: ProjectService {
                path: Some(name.to_owned()),
                port,
                ..ProjectService::default()
            },
        }
    }

    #[test]
    fn each_service_gets_its_port_and_every_service_knows_the_others() {
        let services = [
            service("api", None),
            service("payments-api", Some(3000)),
            service("mail", None),
        ];
        let ports = dev_ports(&services, 3000);
        assert_eq!(ports, vec![3001, 3000, 3002]);
        let env = dev_env(&services, &ports, "0.0.0.0");
        assert_eq!(
            env["BLOK_SERVICE_PAYMENTS_API_URL"],
            "http://127.0.0.1:3000"
        );
        assert_eq!(env["BLOK_SERVICE_API_URL"], "http://127.0.0.1:3001");
    }

    #[test]
    fn a_step_calling_a_service_nobody_declared_is_reported() {
        let wf: Workflow = serde_json::from_value(serde_json::json!({
            "name": "checkout", "version": "1.0.0", "steps": [
                { "name": "pay", "node": "http/request@1", "inputs": { "service": "payments", "path": "/charges" } },
                { "conditions": [ { "if": "true", "steps": [
                    { "name": "mail", "node": "http/request@1", "inputs": { "service": "mailer" } } ] } ] },
                { "name": "dyn", "node": "http/request@1", "inputs": { "service": "${request.body.to}" } }
            ] }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let workflows = vec![("workflows/checkout@1".to_owned(), wf)];
        let found = unknown_service_calls(&workflows, &["payments".to_owned()]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("\"mailer\""));
    }

    #[test]
    fn service_entries_are_checked_for_names_and_folders() {
        let dir = std::env::temp_dir().join(format!("blok-services-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("services/api")).unwrap_or_default();
        std::fs::write(dir.join("services/api/blok.json"), "{}").unwrap_or_default();
        let project: BlokProjectConfig = serde_json::from_value(serde_json::json!({
            "name": "shop", "version": "1.0.0",
            "services": {
                "api": { "path": "services/api", "public": true },
                "Pay": { "path": "../elsewhere" },
                "mail": { "path": "services/mail" },
                "psp": { "url": "https://psp.test" },
                "lost": {}
            }
        }))
        .unwrap_or_else(|e| unreachable!("{e}"));
        let problems = project.service_problems(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with("services.Pay: a name"))
        );
        assert!(problems.iter().any(|p| p.contains("../elsewhere")));
        assert!(
            problems
                .iter()
                .any(|p| p.contains("services/mail/blok.json"))
        );
        assert!(problems.iter().any(|p| p.starts_with("services.lost")));
        let urls = project.service_urls([(
            "BLOK_SERVICE_API_URL".to_owned(),
            "http://ca-api".to_owned(),
        )]);
        assert_eq!(urls["API"], "http://ca-api");
        assert_eq!(urls["PSP"], "https://psp.test");
    }
}
