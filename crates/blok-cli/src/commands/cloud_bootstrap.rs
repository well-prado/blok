//! `blokctl cloud bootstrap` (CLOUD-56): BLOK Cloud hosting itself on a machine you own.
//!
//! 1. Starts `blokctl serve --workers` of the control-plane folder on a free loopback port with
//!    `DATABASE_URL=<db>`, and waits for its `/ready`.
//! 2. Signs in to it with the operator's API token (`--token` or `BLOK_CLOUD_TOKEN`, made on the
//!    Tokens page of a panel on that same database).
//! 3. Creates the first host (`POST /v1/hosts`, every role) and waits until it is `ready`.
//! 4. Deploys the control plane itself there as a hosts app (`POST /v1/host-apps`, then
//!    `POST /v1/host-apps/:app/deploys { image }`) and waits until `GET /v1/host-apps/:app`
//!    shows a healthy instance.
//! 5. Sends `SIGTERM` to the local serve (always, on failure too) and prints the URL.
//!
//! The deployed instance shares the database, so it resumes every durable run the local one left
//! (the host's SSH bootstrap included): the hand-over needs nothing more than the drain.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use blok_domain::BlokError;
use serde_json::{Value, json};

use super::cloud_api::{Api, cloud_error};
use super::cloud_hosts::{HostAdd, add_host, segment};
use crate::project::cli_io;

/// The control plane's image when `--image` is not given.
pub const DEFAULT_IMAGE: &str = "ghcr.io/well-prado/blok-cloud:latest";
/// The hosts app the control plane becomes.
pub const DEFAULT_APP: &str = "blok-cloud";
const READY_TIMEOUT: Duration = Duration::from_mins(3);
const HOST_TIMEOUT: Duration = Duration::from_mins(15);
const HEALTHY_TIMEOUT: Duration = Duration::from_mins(20);
const POLL: Duration = Duration::from_secs(3);
/// How long the local serve gets to drain after `SIGTERM` before it is killed.
const DRAIN: Duration = Duration::from_secs(30);

/// `blokctl cloud bootstrap`.
#[derive(Clone)]
pub struct Bootstrap {
    pub db: String,
    pub host: String,
    pub ssh_port: u16,
    pub ssh_key: PathBuf,
    pub control_plane: PathBuf,
    pub image: String,
    pub token: String,
    pub app: String,
}

// Never prints the database URL (it holds a password) or the token.
impl std::fmt::Debug for Bootstrap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bootstrap")
            .field("host", &self.host)
            .field("control_plane", &self.control_plane)
            .field("image", &self.image)
            .field("app", &self.app)
            .finish_non_exhaustive()
    }
}

/// `user@address` (user `root` when there is no `@`).
pub fn parse_target(target: &str) -> Result<(String, String), BlokError> {
    let (user, address) = target.rsplit_once('@').unwrap_or(("root", target));
    if user.is_empty() || address.is_empty() || address.contains(char::is_whitespace) {
        return Err(cloud_error(format!(
            "--host {target:?} is not user@address"
        )));
    }
    Ok((user.to_owned(), address.to_owned()))
}

/// The token: `--token`, else `BLOK_CLOUD_TOKEN`.
pub fn token(explicit: Option<String>) -> Result<String, BlokError> {
    explicit
        .or_else(|| std::env::var("BLOK_CLOUD_TOKEN").ok())
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| {
            cloud_error("bootstrap needs an operator API token").with_remediation(
                "make one on the Tokens page of a panel on the same database, then pass --token or set BLOK_CLOUD_TOKEN",
            )
        })
}

/// The database: `--db`, else `DATABASE_URL`; only Postgres (the instance on the host shares it).
pub fn database(explicit: Option<String>) -> Result<String, BlokError> {
    let db = explicit
        .or_else(|| std::env::var("DATABASE_URL").ok())
        .unwrap_or_default();
    if db.starts_with("postgres://") || db.starts_with("postgresql://") {
        return Ok(db);
    }
    Err(
        cloud_error("bootstrap needs the control plane's Postgres database")
            .with_remediation("pass --db postgres://user:password@host/db (or set DATABASE_URL)"),
    )
}

/// The first host: every role.
pub fn first_host(opts: &Bootstrap) -> Result<HostAdd, BlokError> {
    let (ssh_user, address) = parse_target(&opts.host)?;
    Ok(HostAdd {
        name: address.replace(['.', ':'], "-"),
        address,
        ssh_user,
        ssh_port: opts.ssh_port,
        ssh_key: Some(opts.ssh_key.clone()),
        roles: Vec::new(),
        team: None,
    })
}

/// The body of `POST /v1/host-apps` for the control plane itself: one instance, the shared
/// database in its environment.
pub fn self_app_body(app: &str, db: &str) -> Value {
    json!({
        "name": app,
        "instances_min": 1,
        "instances_max": 1,
        "env": { "DATABASE_URL": db },
    })
}

/// A free loopback port.
pub fn free_port() -> Result<u16, BlokError> {
    let listener =
        std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| cli_io("find a free port", &e))?;
    let port = listener
        .local_addr()
        .map_err(|e| cli_io("find a free port", &e))?
        .port();
    Ok(port)
}

/// `blokctl serve --workers --port <port>` in the control-plane folder, with `DATABASE_URL`, in a
/// process group of its own, its output in `log`.
pub fn serve_command(
    exe: &Path,
    dir: &Path,
    port: u16,
    db: &str,
    log: &Path,
) -> Result<tokio::process::Command, BlokError> {
    let out =
        std::fs::File::create(log).map_err(|e| cli_io(&format!("create {}", log.display()), &e))?;
    let err = out
        .try_clone()
        .map_err(|e| cli_io(&format!("open {}", log.display()), &e))?;
    let mut cmd = tokio::process::Command::new(exe);
    cmd.args(["serve", "--workers", "--port", &port.to_string()])
        .current_dir(dir)
        .env("DATABASE_URL", db)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    Ok(cmd)
}

/// Waits until `GET <url>/ready` answers 2xx.
pub async fn wait_ready(url: &str, timeout: Duration) -> Result<(), BlokError> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| cloud_error(format!("http client: {e}")))?;
    let start = Instant::now();
    while start.elapsed() < timeout {
        let ready = http.get(format!("{url}/ready")).send().await;
        if ready.is_ok_and(|r| r.status().is_success()) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(cloud_error(format!(
        "the local control plane did not answer {url}/ready within {} s",
        timeout.as_secs()
    )))
}

/// Polls `path` until `done` says the answer is final (`Ok(Some(v))`) or failed (`Err`).
pub async fn poll<T>(
    api: &mut Api,
    path: &str,
    what: &str,
    (timeout, every): (Duration, Duration),
    done: impl Fn(&Value) -> Result<Option<T>, BlokError>,
) -> Result<T, BlokError> {
    let start = Instant::now();
    loop {
        let answer = api.get(path, what).await?;
        if let Some(value) = done(&answer)? {
            return Ok(value);
        }
        if start.elapsed() >= timeout {
            return Err(cloud_error(format!(
                "{what}: not done after {} s",
                timeout.as_secs()
            )));
        }
        tokio::time::sleep(every).await;
    }
}

/// A host is done once `ready`; `failed`, `lost` and `removed` end the bootstrap.
pub fn host_ready(host: &Value) -> Result<Option<String>, BlokError> {
    let host = host.get("host").unwrap_or(host);
    match host["state"].as_str() {
        Some("ready") => Ok(Some(host["id"].as_str().unwrap_or_default().to_owned())),
        Some(state @ ("failed" | "lost" | "removed")) => Err(cloud_error(format!(
            "the host is {state}: {}",
            host["error"]
                .as_str()
                .unwrap_or("see the control plane's runs")
        ))),
        _ => Ok(None),
    }
}

/// An app is done once one instance is `healthy`; the answer is its URL.
pub fn app_healthy(app: &Value) -> Result<Option<String>, BlokError> {
    let app = app.get("app").unwrap_or(app);
    let healthy = app["instances"]
        .as_array()
        .is_some_and(|list| list.iter().any(|i| i["state"].as_str() == Some("healthy")));
    if !healthy {
        return Ok(None);
    }
    let url = app["url"].as_str().unwrap_or("(no URL yet: add a domain)");
    Ok(Some(url.to_owned()))
}

/// Steps 3 and 4 against a signed-in control plane: the first host, then the control plane on it.
pub async fn hand_over(
    api: &mut Api,
    opts: &Bootstrap,
    timing: [(Duration, Duration); 2],
) -> Result<String, BlokError> {
    let host = add_host(api, &first_host(opts)?).await?;
    let id = host["id"]
        .as_str()
        .ok_or_else(|| cloud_error("the control plane's host has no id"))?
        .to_owned();
    eprintln!("Host {id} added: installing it over SSH (a few minutes)...");
    let host_path = format!("/v1/hosts/{}", segment(&id)?);
    poll(api, &host_path, "install the host", timing[0], host_ready).await?;
    let app = segment(&opts.app)?;
    api.post(
        "/v1/host-apps",
        &self_app_body(app, &opts.db),
        "create the control plane's app",
    )
    .await?;
    api.post(
        &format!("/v1/host-apps/{app}/deploys"),
        &json!({ "image": opts.image }),
        "deploy the control plane",
    )
    .await?;
    eprintln!("Deploying {} as {app} on {id}...", opts.image);
    let path = format!("/v1/host-apps/{app}");
    poll(
        api,
        &path,
        "start the control plane on the host",
        timing[1],
        app_healthy,
    )
    .await
}

/// `blokctl cloud bootstrap`.
pub async fn cmd_cloud_bootstrap(opts: &Bootstrap) -> Result<String, BlokError> {
    if !opts.control_plane.join("blok.json").is_file() {
        return Err(cloud_error(format!(
            "{} is not the control-plane folder (no blok.json)",
            opts.control_plane.display()
        )));
    }
    let exe = std::env::current_exe().map_err(|e| cli_io("find blokctl", &e))?;
    let port = free_port()?;
    let log = std::env::temp_dir().join(format!("blok-cloud-bootstrap-{port}.log"));
    let mut cmd = serve_command(&exe, &opts.control_plane, port, &opts.db, &log)?;
    let child = cmd.spawn().map_err(|e| cli_io("start blokctl serve", &e))?;
    let url = format!("http://127.0.0.1:{port}");
    eprintln!("Local control plane on {url} (log: {})", log.display());
    let result = async {
        wait_ready(&url, READY_TIMEOUT).await?;
        let mut api = Api::with_token(&url, &opts.token).await?;
        hand_over(
            &mut api,
            opts,
            [(HOST_TIMEOUT, POLL), (HEALTHY_TIMEOUT, POLL)],
        )
        .await
    }
    .await;
    eprintln!("Stopping the local control plane (SIGTERM)...");
    terminate(child, DRAIN).await;
    if result.is_err() {
        eprintln!("The local control plane's log: {}", log.display());
    }
    let app_url = result?;
    Ok(format!(
        "BLOK Cloud runs on its own host now: {app_url}\n\
         Sign in there (`blokctl cloud login --url {app_url}`); it resumes every run the local one left.\n"
    ))
}

/// `SIGTERM` to the child's process group, then a kill once `grace` has passed.
#[cfg_attr(not(unix), allow(unused_variables))]
pub async fn terminate(mut child: tokio::process::Child, grace: Duration) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let sent = std::process::Command::new("kill")
            .args(["-TERM", "--", &format!("-{pid}")])
            .status();
        if sent.is_ok_and(|s| s.success())
            && tokio::time::timeout(grace, child.wait()).await.is_ok()
        {
            return;
        }
    }
    let _ = child.kill().await;
}

#[cfg(test)]
mod tests;
