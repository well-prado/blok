//! `blokctl cloud bootstrap` (CLOUD-56): BLOK Cloud hosting itself on a machine you own.
//!
//! 1. Starts `blokctl serve --workers` of the control-plane folder on a free loopback port with
//!    `DATABASE_URL=<db>`, and waits for its `/ready`.
//! 2. On an empty database (a new install), makes the owner's account (`--email`) and a one-day API
//!    token; the install's `root-key` and `jwt` secrets are made too when the folder has none
//!    ([`secrets`]). On a database in use, signs in with `--token` (or `BLOK_CLOUD_TOKEN`), or with
//!    `--email` and `BLOK_CLOUD_OWNER_PASSWORD`.
//! 3. Creates the first host (`POST /v1/hosts`, every role) and waits until it is `ready`.
//! 4. Deploys the control plane itself there as a hosts app (`POST /v1/host-apps`, then
//!    `POST /v1/host-apps/:app/deploys { image }`) and waits until `GET /v1/host-apps/:app`
//!    shows a healthy instance.
//! 5. Sends `SIGTERM` to the local serve (always, on failure too).
//!
//! The deployed instance shares the database, so it resumes every durable run the local one left
//! (the host's SSH bootstrap included): the hand-over needs nothing more than the drain.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use blok_domain::BlokError;
use serde_json::{Value, json};

use self::secrets::Secrets;
use super::cloud_api::{Api, cloud_error};
use super::cloud_hosts::{HostAdd, add_host, host_list, segment};
use crate::project::cli_io;

mod secrets;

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

/// Who runs the bootstrap: an API token, or the owner's account (made on a new install).
#[derive(Clone)]
#[allow(missing_debug_implementations)] // it holds a token or a password
pub enum Operator {
    Token(String),
    Owner {
        email: String,
        /// `BLOK_CLOUD_OWNER_PASSWORD`; without it a new install's owner gets a random one.
        password: Option<String>,
    },
}

/// `blokctl cloud bootstrap`.
#[derive(Clone)]
pub struct Bootstrap {
    pub db: String,
    pub host: String,
    pub ssh_port: u16,
    pub ssh_key: PathBuf,
    pub control_plane: PathBuf,
    pub image: String,
    pub operator: Operator,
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

/// `--token` (else `BLOK_CLOUD_TOKEN`), or the owner's `--email`.
pub fn operator(token: Option<String>, email: Option<String>) -> Result<Operator, BlokError> {
    let set = |v: String| Some(v.trim().to_owned()).filter(|v| !v.is_empty());
    let var = |name: &str| std::env::var(name).ok();
    if let Some(token) = token.or_else(|| var("BLOK_CLOUD_TOKEN")).and_then(set) {
        return Ok(Operator::Token(token));
    }
    let Some(email) = email.and_then(set) else {
        return Err(cloud_error("bootstrap needs an operator").with_remediation(
            "a new install: pass --email, the owner's account to make. A database in use: pass --token (or set BLOK_CLOUD_TOKEN) with an API token from its panel",
        ));
    };
    Ok(Operator::Owner {
        email,
        password: var("BLOK_CLOUD_OWNER_PASSWORD").filter(|p| !p.is_empty()),
    })
}

/// The API token the bootstrap works with, on a control plane that `first_run` says is new or not.
pub async fn sign_in(url: &str, operator: &Operator, first_run: bool) -> Result<String, BlokError> {
    let (email, password) = match operator {
        Operator::Token(token) => return Ok(token.clone()),
        Operator::Owner { email, password } => (email, password),
    };
    if !first_run {
        let password = password.as_ref().ok_or_else(|| {
            cloud_error("this database already has an owner").with_remediation(
                "set BLOK_CLOUD_OWNER_PASSWORD to sign in as --email, or pass --token",
            )
        })?;
        let owner = json!({ "email": email, "password": password });
        return Api::operator_token(url, "/auth/login", &owner).await;
    }
    let made = match password {
        Some(password) => password.clone(),
        None => secrets::random()?,
    };
    let owner = json!({ "email": email, "password": made });
    let token = Api::operator_token(url, "/auth/signup", &owner).await?;
    eprintln!("Made the owner's account {email}.");
    if password.is_none() {
        eprintln!("Its password, shown only now: {made}");
    }
    Ok(token)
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
        no_ssh: false,
        roles: Vec::new(),
        team: None,
    })
}

/// Settings of the control plane the instance on the host gets too, when set here.
const FORWARDED: [&str; 4] = [
    "BLOK_PUBLIC_URL",
    "BLOK_CLOUD_ACME_EMAIL",
    "BLOK_CLOUD_ACME_DIRECTORY",
    "BLOK_CLOUD_AGENT_RELEASE",
];

/// The body of `POST /v1/host-apps` for the control plane itself: one instance, with the shared
/// database, the install's secrets and the settings `var` answers in its environment.
pub fn self_app_body(
    app: &str,
    db: &str,
    secrets: &Secrets,
    var: impl Fn(&str) -> Option<String>,
) -> Value {
    let mut env = serde_json::Map::new();
    env.insert("DATABASE_URL".into(), db.into());
    for (name, value) in secrets.env() {
        env.insert(name.into(), value.into());
    }
    for name in FORWARDED {
        if let Some(value) = var(name).filter(|v| !v.is_empty()) {
            env.insert(name.into(), value.into());
        }
    }
    json!({ "name": app, "instances_min": 1, "instances_max": 1, "env": env })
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

/// `blokctl serve --workers --port <port>` in the control-plane folder, with `DATABASE_URL` and the
/// install's secrets, in a process group of its own, its output in `log`.
pub fn serve_command(
    exe: &Path,
    dir: &Path,
    port: u16,
    db: &str,
    secrets: &Secrets,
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
        .envs(secrets.env())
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

/// An app is done once one of its instances answers its health path.
pub fn app_healthy(answer: &Value) -> Result<Option<()>, BlokError> {
    let healthy = answer["blueprint"]["instances"]
        .as_array()
        .is_some_and(|list| list.iter().any(|i| i["health"] == "healthy"));
    Ok(healthy.then_some(()))
}

/// The first host: added, or the one of that name when an earlier bootstrap got that far.
async fn ensure_host(api: &mut Api, opts: &Bootstrap) -> Result<Value, BlokError> {
    let first = first_host(opts)?;
    match add_host(api, &first).await {
        Err(e) if e.code == "conflict" => {
            let answer = api.get("/v1/hosts", "list the hosts").await?;
            let mut hosts = host_list(&answer).into_iter();
            hosts
                .find(|h| {
                    h["name"] == first.name.as_str() && h["address"] == first.address.as_str()
                })
                .ok_or(e)
        }
        other => other,
    }
}

/// Steps 3 and 4 against a signed-in control plane: the first host, then the control plane on it.
/// Run again after a failure, it takes up the host and the app the last run made.
pub async fn hand_over(
    api: &mut Api,
    opts: &Bootstrap,
    secrets: &Secrets,
    timing: [(Duration, Duration); 2],
) -> Result<(), BlokError> {
    let host = ensure_host(api, opts).await?;
    let id = host["id"]
        .as_str()
        .ok_or_else(|| cloud_error("the control plane's host has no id"))?
        .to_owned();
    eprintln!("Host {id} added: installing it over SSH (a few minutes)...");
    let host_path = format!("/v1/hosts/{}", segment(&id)?);
    poll(api, &host_path, "install the host", timing[0], host_ready).await?;
    let app = segment(&opts.app)?;
    let mut body = self_app_body(app, &opts.db, secrets, |name| std::env::var(name).ok());
    body["team_id"] = host["team_id"].clone();
    match api
        .post("/v1/host-apps", &body, "create the control plane's app")
        .await
    {
        Err(e) if e.code != "name_taken" => return Err(e),
        _ => {}
    }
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

/// Ctrl+C or `SIGTERM`.
async fn interrupted() {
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

/// `blokctl cloud bootstrap`.
pub async fn cmd_cloud_bootstrap(opts: &Bootstrap) -> Result<String, BlokError> {
    if !opts.control_plane.join("blok.json").is_file() {
        return Err(cloud_error(format!(
            "{} is not the control-plane folder (no blok.json)",
            opts.control_plane.display()
        )));
    }
    let exe = std::env::current_exe().map_err(|e| cli_io("find blokctl", &e))?;
    let secrets = Secrets::load_or_make(&opts.control_plane)?;
    let port = free_port()?;
    let log = std::env::temp_dir().join(format!("blok-cloud-bootstrap-{port}.log"));
    let mut cmd = serve_command(&exe, &opts.control_plane, port, &opts.db, &secrets, &log)?;
    let child = cmd.spawn().map_err(|e| cli_io("start blokctl serve", &e))?;
    let url = format!("http://127.0.0.1:{port}");
    eprintln!("Local control plane on {url} (log: {})", log.display());
    let work = async {
        wait_ready(&url, READY_TIMEOUT).await?;
        let first_run = Api::is_first_run(&url).await?;
        secrets.keep(&opts.control_plane, first_run)?;
        let token = sign_in(&url, &opts.operator, first_run).await?;
        let mut api = Api::with_token(&url, &token).await?;
        hand_over(
            &mut api,
            opts,
            &secrets,
            [(HOST_TIMEOUT, POLL), (HEALTHY_TIMEOUT, POLL)],
        )
        .await
    };
    // The child has a process group of its own, so Ctrl+C reaches only this process: without this
    // the local control plane would go on working on the production database.
    let result = tokio::select! {
        done = work => done,
        () = interrupted() => Err(cloud_error("interrupted")
            .with_remediation("run the same command again: it goes on from the host and app made so far")),
    };
    eprintln!("Stopping the local control plane (SIGTERM)...");
    terminate(child, DRAIN).await;
    if result.is_err() {
        eprintln!("The local control plane's log: {}", log.display());
    }
    result?;
    let address = parse_target(&opts.host)?.1;
    Ok(format!(
        "BLOK Cloud runs on its own host now, {address}, and resumes every run the local one left.\n\
         Give it a domain that points there: POST /v1/host-apps/{}/domains/<domain> on its API, then \
         `blokctl cloud login --url https://<domain>`.\n",
        opts.app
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
