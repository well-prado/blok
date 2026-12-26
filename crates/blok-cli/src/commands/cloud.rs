//! `blokctl cloud deploy|logs`: one command from a local BLOK 3 project to a live URL on a BLOK
//! Cloud install on Azure Container Apps.
//!
//! It runs with the operator's own `az login`. Which install it deploys to comes from the operator
//! profile `~/.blokcloud/<profile>.secret.json` (`BLOK_CLOUD_PROFILE`, default `azure-centralus`),
//! whose `azure` object is the install's Terraform `config` output (BLOK Cloud's own repository
//! writes it): the image builds in that install's ACR Tasks, the app gets its own database and role
//! on its Postgres and a pull-only ACR token, and its container app is created or replaced with one
//! ARM PUT of JSON (`az containerapp create --yaml` fails on the current API versions). Every
//! resource it creates or changes sits in a `blokcloud-*` resource group.

use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use blok_domain::{BlokError, ErrorCategory};
use blok_store_sql::PgAdmin;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::cloud_api;
use crate::commands::cloud_database::{DatabaseChoice, DatabaseKind};
use crate::commands::deploy::{
    DEFAULT_BLOKCTL_IMAGE, DOCKERIGNORE_CONTENT, min_replicas, render_project_dockerfile,
};
use crate::commands::engine_loader::connections_from_json;
use crate::commands::release_notes::Version;
use crate::project::{BlokProjectConfig, cli_io, sanitize_slug, write_project_file};

const ARM: &str = "https://management.azure.com";
/// The `Microsoft.App/containerApps` API version `cloud deploy` and `deploy init --target azure` use.
pub(crate) const API_VERSION: &str = "2026-07-01";
/// Under `$HOME/.blokcloud/`: `<profile>.secret.json` holds the install, the Postgres admin login
/// and each app's database password and JWT secret.
const DEFAULT_PROFILE: &str = "azure-centralus";
/// Every resource group BLOK Cloud writes in starts with this.
const GROUP_PREFIX: &str = "blokcloud-";
/// Connections per pool and replica (`serve` keeps the nodes' two pools of this, and one of half
/// of it, at least 1, for its journal, or up to this many with busy queues); the B1ms server takes
/// 35 in all.
const DB_POOL_MAX: u32 = 4;
const MAX_REPLICAS: u32 = 2;
/// shortcut: an app's pull token lives this long and every deploy renews it; the control plane rotates it in phase C.
const ACR_TOKEN_DAYS: &str = "365";
const PORT: u16 = 8080;
/// The connections an app gets in BLOK Cloud when `--connections` is not given (gitignored, never in the image).
const CLOUD_CONNECTIONS_FILE: &str = ".blok/connections.cloud.secret.json";
const NODE: &str = "cli.cloud";

/// Where an app runs: `hibernate` scales to zero on the Express environment and wakes in about
/// 3 s; `always-on` keeps a replica up on the standard environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Tier {
    Hibernate,
    AlwaysOn,
}

impl Tier {
    fn environment(self, install: &Install) -> &str {
        match self {
            Self::Hibernate => &install.environments.hibernate,
            Self::AlwaysOn => &install.environments.always_on,
        }
    }

    const fn min_replicas(self) -> u32 {
        match self {
            Self::Hibernate => 0,
            Self::AlwaysOn => 1,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Hibernate => "hibernate",
            Self::AlwaysOn => "always-on",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CloudDeployOptions {
    pub tier: Tier,
    /// The region of a new project in the panel.
    pub region: Option<String>,
    /// The team of a new project in the panel, by name or id.
    pub team: Option<String>,
    /// The container app's name; defaults to the slug of `blok.json` `name`.
    pub name: Option<String>,
    pub base_image: Option<String>,
    /// Build with the local Docker and push, instead of ACR Tasks.
    pub local_docker: bool,
    /// The app's S10 connections file; defaults to `.blok/connections.cloud.secret.json` when present.
    pub connections: Option<PathBuf>,
    /// Plain `--env NAME=VALUE` values.
    pub env: Vec<String>,
    /// The database a project without one gets; the panel refuses the deploy when it is `None`.
    pub database: Option<DatabaseKind>,
    /// Which connected account makes it, when several of that kind are.
    pub database_account: Option<String>,
    /// Deploy with the operator's own `az login`, outside the panel (v0).
    pub direct: bool,
}

/// Where the operator profile comes from: BLOK Cloud's repository writes it from Terraform.
const PROFILE_REMEDIATION: &str = "in a well-prado/blok-cloud checkout, after `terraform apply` in infra/terraform/stacks/azure, run `bun scripts/configure.ts azure <profile>`: it writes the azure object and keeps postgres and apps";

/// One BLOK Cloud install on Azure: the profile's `azure` object (Terraform's `config` output).
/// Keys are camelCase as Terraform writes them; the `snake_case` spelling is read too.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Install {
    pub region: String,
    #[serde(alias = "core_group")]
    pub core_group: String,
    #[serde(alias = "apps_group")]
    pub apps_group: String,
    pub acr: String,
    #[serde(alias = "acr_server")]
    pub acr_server: String,
    pub environments: Environments,
    /// The `blokctl` image apps build on, when the install keeps its own.
    #[serde(default, alias = "base_image")]
    pub base_image: Option<String>,
}

/// `azure.environments`, keyed by plan as the panel names plans (`hibernate`, `always_on`);
/// `alwaysOn` is read too (CLOUD-80).
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Environments {
    pub hibernate: String,
    #[serde(alias = "alwaysOn")]
    pub always_on: String,
}

impl Install {
    fn from_profile(doc: &Value) -> Result<Self, BlokError> {
        let Some(azure) = doc.get("azure").filter(|a| !a.is_null()) else {
            // A profile written before blokctl read the install from it has postgres and apps only.
            return Err(cloud_error(
                "the profile has no azure object (it predates blokctl reading the install from the profile)",
            )
            .with_remediation(PROFILE_REMEDIATION));
        };
        let install: Self = serde_json::from_value(azure.clone()).map_err(|e| {
            cloud_error(format!("the profile's azure object: {e}"))
                .with_remediation(PROFILE_REMEDIATION)
        })?;
        for group in [&install.core_group, &install.apps_group] {
            if !group.starts_with(GROUP_PREFIX) {
                return Err(cloud_error(format!(
                    "resource group {group} is not a {GROUP_PREFIX}* group"
                )));
            }
        }
        Ok(install)
    }
}

/// What the ARM body is built from; secret values land only in the app's ACA secrets.
pub(crate) struct AppSpec<'a> {
    pub name: &'a str,
    pub tier: Tier,
    pub location: &'a str,
    pub registry_server: &'a str,
    pub environment_id: &'a str,
    pub image: &'a str,
    pub registry_username: &'a str,
    pub registry_password: &'a str,
    pub database_url: &'a str,
    pub jwt_secret: &'a str,
    /// The app's S10 connections as JSON: one ACA secret, read by `serve` as `BLOK_CONNECTIONS_JSON`.
    pub connections_json: Option<&'a str>,
    /// Plain environment variables (`--env NAME=VALUE`), never secrets.
    pub env: &'a [(String, String)],
}

/// `blokctl cloud deploy`: build, database, pull token, container app, then the URL once `/ready` answers.
pub async fn cmd_cloud_deploy(
    project_dir: &Path,
    opts: &CloudDeployOptions,
) -> Result<String, BlokError> {
    if !opts.direct {
        cloud_api::require_sign_in()?;
    }
    // BLOK Cloud deploys only BLOK apps (ADR 0039): refuse before building or uploading anything.
    let verdict = crate::commands::cloud_verify::verify_and_check(project_dir).await;
    if !verdict.ok {
        return Err(crate::commands::cloud_verify::not_a_blok_app(&verdict));
    }
    if !opts.direct {
        return deploy_through_panel(project_dir, opts).await;
    }
    if opts.region.is_some() {
        return Err(cloud_error(
            "--region is the panel's to choose: a direct deploy goes to its profile's",
        )
        .with_remediation("sign in with `blokctl cloud login`, then deploy without --direct"));
    }
    if opts.team.is_some() {
        return Err(
            cloud_error("--team is a team of the panel: a direct deploy belongs to none")
                .with_remediation(
                    "sign in with `blokctl cloud login`, then deploy without --direct",
                ),
        );
    }
    deploy_direct(project_dir, opts).await
}

/// Signed in (`blokctl cloud login`, or `BLOK_CLOUD_TOKEN`): the panel builds and releases the folder as the person's
/// project, so it shows the app, every deploy and its logs.
async fn deploy_through_panel(
    project_dir: &Path,
    opts: &CloudDeployOptions,
) -> Result<String, BlokError> {
    if opts.local_docker {
        return Err(cloud_error(
            "--local-docker needs --direct: the panel builds in ACR Tasks",
        ));
    }
    let app = app_name(project_dir, opts.name.as_deref())?;
    let services = crate::commands::services::local_services(project_dir);
    if services.is_empty() {
        return deploy_one(project_dir, &app, None, opts).await;
    }
    if matches!(opts.tier, Tier::Hibernate) {
        return Err(cloud_error(
            "a project of services runs on Always-on, where its services reach each other",
        )
        .with_remediation("deploy with --tier always-on"));
    }
    let problems = BlokProjectConfig::load(project_dir)?.service_problems(project_dir);
    if !problems.is_empty() {
        return Err(BlokError::invalid_input(problems.join("\n"), NODE));
    }
    // A project of services: one app per service, in one group, each linked to its own folder.
    let mut out = String::new();
    for service in &services {
        let name = format!("{app}-{}", service.name);
        if !valid_app_name(&name) {
            return Err(BlokError::invalid_input(
                format!("\"{name}\" is not a valid container app name"),
                NODE,
            )
            .with_remediation("shorten the project's --name or the service's name: together at most 31 characters"));
        }
        eprintln!("blok cloud: service {} -> {name}", service.name);
        let group = json!({ "group": app, "name": service.name, "public": service.spec.public });
        out.push_str(&Box::pin(deploy_one(&service.dir, &name, Some(group), opts)).await?);
    }
    Ok(out)
}

/// Deploys one folder as one app through the panel; `service` places it in a group of services.
async fn deploy_one(
    dir: &Path,
    app: &str,
    service: Option<Value>,
    opts: &CloudDeployOptions,
) -> Result<String, BlokError> {
    let env = parse_env(&opts.env)?;
    let database = DatabaseChoice::from_flags(opts.database, opts.database_account.as_deref())?;
    ensure_dockerignore(dir)?;
    let connections = load_cloud_connections(dir, opts.connections.as_deref())?;
    let base_image = opts.base_image.as_deref().unwrap_or(DEFAULT_BLOKCTL_IMAGE);
    refuse_newer_app(BlokProjectConfig::load(dir)?.blok.as_deref(), base_image)?;
    for rel in ensure_dockerfile(dir, base_image)? {
        eprintln!("blok cloud: wrote {rel}");
    }
    let plan = match opts.tier {
        Tier::Hibernate => "hibernate",
        Tier::AlwaysOn => "always_on",
    };
    let request = cloud_api::ApiDeploy {
        app,
        plan,
        region: opts.region.as_deref(),
        team: opts.team.as_deref(),
        base_image,
        connections: connections.map(cloud_api::Redacted),
        env: &env,
        service,
        database: database.as_ref(),
    };
    cloud_api::deploy_via_api(dir, &request).await
}

/// v0: everything from this machine with the operator's `az login` and install profile.
async fn deploy_direct(project_dir: &Path, opts: &CloudDeployOptions) -> Result<String, BlokError> {
    if !crate::commands::services::local_services(project_dir).is_empty() {
        return Err(
            cloud_error("a project of services deploys through the panel").with_remediation(
                "sign in with `blokctl cloud login`, then deploy without --direct",
            ),
        );
    }
    let started = Instant::now();
    let app = app_name(project_dir, opts.name.as_deref())?;
    let env = parse_env(&opts.env)?;
    ensure_dockerignore(project_dir)?;
    let connections = load_cloud_connections(project_dir, opts.connections.as_deref())?;
    let mut secrets = SecretsFile::load()?;
    let install = Install::from_profile(&secrets.doc)?;
    let creds = secrets.app(&app)?;
    let postgres = secrets.postgres(&install)?;
    let arm = Arm::login(&install)?;
    let base_image = opts
        .base_image
        .as_deref()
        .or(install.base_image.as_deref())
        .unwrap_or(DEFAULT_BLOKCTL_IMAGE);
    refuse_newer_app(
        BlokProjectConfig::load(project_dir)?.blok.as_deref(),
        base_image,
    )?;
    for rel in ensure_dockerfile(project_dir, base_image)? {
        eprintln!("blok cloud: wrote {rel}");
    }
    if opts.tier == Tier::Hibernate && min_replicas(project_dir) == 1 {
        eprintln!(
            "blok cloud: warning: a cron fires only while a replica is up; a hibernating app runs one catch-up tick when it wakes (use --tier always-on)"
        );
    }
    let image = build_image(project_dir, &app, base_image, opts.local_docker, &install)?;
    eprintln!("blok cloud: database {} on {}", creds.db, postgres.host);
    provision_database(&postgres, &creds).await?;
    eprintln!("blok cloud: pull token {app}-pull for apps/{app}");
    let (registry_username, registry_password) = acr_pull_token(&app, &install.acr)?;
    let environment_id = arm.environment_id(opts.tier.environment(&install));
    let spec = AppSpec {
        name: &app,
        tier: opts.tier,
        location: &install.region,
        registry_server: &install.acr_server,
        environment_id: &environment_id,
        image: &image,
        registry_username: &registry_username,
        registry_password: &registry_password,
        database_url: &creds.database_url(&postgres.host),
        jwt_secret: &creds.jwt_secret,
        connections_json: connections.as_deref(),
        env: &env,
    };
    eprintln!("blok cloud: container app {app} ({})", opts.tier.as_str());
    let fqdn = arm
        .put_container_app(&app, &container_app_body(&spec))
        .await?;
    let url = format!("https://{fqdn}");
    let ready = wait_ready(&arm.client, &url).await;
    Ok(deploy_summary(
        &app, opts.tier, &url, &image, ready, started,
    ))
}

/// `blokctl cloud logs [-f]`: the app's console logs, read from the panel; with `--direct`,
/// through the operator's own `az containerapp logs show`.
pub async fn cmd_cloud_logs(
    project_dir: &Path,
    name: Option<&str>,
    follow: bool,
    direct: bool,
) -> Result<String, BlokError> {
    let app = app_name(project_dir, name)?;
    if direct {
        return logs_direct(&app, follow);
    }
    let mut api = cloud_api::Api::signed_in().await?;
    cloud_api::print_logs(&mut api, &app, follow, |line| println!("{line}")).await?;
    Ok(String::new())
}

fn logs_direct(app: &str, follow: bool) -> Result<String, BlokError> {
    let install = Install::from_profile(&SecretsFile::load()?.doc)?;
    let follow = if follow { "true" } else { "false" };
    let args = [
        "containerapp",
        "logs",
        "show",
        "--name",
        app,
        "--resource-group",
        &install.apps_group,
        "--type",
        "console",
        "--format",
        "text",
        "--tail",
        "100",
        "--follow",
        follow,
    ];
    run_az_streaming(&args, Stdio::inherit())?;
    Ok(String::new())
}

fn deploy_summary(
    app: &str,
    tier: Tier,
    url: &str,
    image: &str,
    ready: Option<Duration>,
    started: Instant,
) -> String {
    let mut out = format!(
        "Deployed {app} ({}) in {} s\n  URL:   {url}\n  Image: {image}\n",
        tier.as_str(),
        started.elapsed().as_secs()
    );
    let _ = match ready {
        Some(took) => writeln!(
            out,
            "  Ready: /ready answered in {:.1} s",
            took.as_secs_f64()
        ),
        None => writeln!(
            out,
            "  Ready: /ready did not answer within 2 min; read the logs"
        ),
    };
    let _ = writeln!(out, "Logs: blokctl cloud logs -f --name {app}");
    out
}

/// The container app's name: 2-32 lowercase letters, digits and single dashes, starting with a letter.
pub(crate) fn app_name(project_dir: &Path, explicit: Option<&str>) -> Result<String, BlokError> {
    let name = match explicit {
        Some(name) => name.to_owned(),
        None => sanitize_slug(&BlokProjectConfig::load(project_dir)?.name),
    };
    if valid_app_name(&name) {
        return Ok(name);
    }
    Err(BlokError::invalid_input(
        format!("\"{name}\" is not a valid container app name"),
        NODE,
    )
    .with_remediation(
        "pass --name with 2-32 lowercase letters, digits and single dashes, starting with a letter",
    ))
}

fn valid_app_name(name: &str) -> bool {
    (2..=32).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The ARM body of one container app (`Microsoft.App/containerApps`, sent with PUT).
pub(crate) fn container_app_body(spec: &AppSpec<'_>) -> Value {
    json!({
        "location": spec.location,
        "tags": { "project": "blok-cloud", "blok-app": spec.name },
        "properties": {
            "environmentId": spec.environment_id,
            "configuration": {
                "activeRevisionsMode": "Single",
                "ingress": { "external": true, "targetPort": PORT, "transport": "auto" },
                "registries": [{
                    "server": spec.registry_server,
                    "username": spec.registry_username,
                    "passwordSecretRef": "acr-pull",
                }],
                "secrets": app_secrets(spec),
            },
            "template": {
                "containers": [{
                    "name": "app",
                    "image": spec.image,
                    "resources": { "cpu": 0.5, "memory": "1Gi" },
                    "env": app_env(spec),
                    // ACA takes a failureThreshold of 1-48: 48 one-second tries cover a cold boot.
                    "probes": [
                        {
                            "type": "Readiness",
                            "httpGet": { "path": "/ready", "port": PORT },
                            "periodSeconds": 1,
                            "failureThreshold": 48,
                        },
                        {
                            "type": "Liveness",
                            "httpGet": { "path": "/health", "port": PORT },
                            "periodSeconds": 10,
                        },
                    ],
                }],
                "scale": {
                    "minReplicas": spec.tier.min_replicas(),
                    "maxReplicas": MAX_REPLICAS,
                    "rules": [{ "name": "http", "http": { "metadata": { "concurrentRequests": "50" } } }],
                },
            },
        },
    })
}

/// The body [`container_app_body`] sends, for a deploy by hand (`deploy init --target azure`):
/// placeholders where an install has its location, environment, registry and secrets, never a
/// real value. `always_on` keeps a replica up (an app with a cron needs one).
pub(crate) fn manual_container_app_body(name: &str, image: &str, always_on: bool) -> Value {
    let environment_id = "/subscriptions/<subscription-id>/resourceGroups/<resource-group>/providers/Microsoft.App/managedEnvironments/<environment>";
    let spec = AppSpec {
        name,
        tier: if always_on {
            Tier::AlwaysOn
        } else {
            Tier::Hibernate
        },
        location: "<location>",
        registry_server: "<registry>.azurecr.io",
        environment_id,
        image,
        registry_username: "<registry-username>",
        registry_password: "<registry-password>",
        database_url: "<postgres://user:password@host:5432/database?sslmode=require>",
        jwt_secret: "<random-secret-of-32-or-more-characters>",
        connections_json: Some("{}"),
        env: &[],
    };
    let mut body = container_app_body(&spec);
    body["tags"] = json!({ "blok-app": name });
    body
}

/// The app's ACA secrets: the pull token, its database URL, its JWT secret and, when given, its connections.
fn app_secrets(spec: &AppSpec<'_>) -> Value {
    let mut secrets = vec![
        json!({ "name": "acr-pull", "value": spec.registry_password }),
        json!({ "name": "db-url", "value": spec.database_url }),
        json!({ "name": "jwt", "value": spec.jwt_secret }),
    ];
    if let Some(connections) = spec.connections_json {
        secrets.push(json!({ "name": "connections", "value": connections }));
    }
    Value::Array(secrets)
}

/// The container's environment: secrets by reference only, then the plain `--env` values.
fn app_env(spec: &AppSpec<'_>) -> Value {
    let mut env = vec![
        json!({ "name": "DATABASE_URL", "secretRef": "db-url" }),
        json!({ "name": "BLOK_JWT_SECRET", "secretRef": "jwt" }),
        json!({ "name": "BLOK_DB_POOL_MAX", "value": DB_POOL_MAX.to_string() }),
        json!({ "name": "PORT", "value": PORT.to_string() }),
    ];
    if spec.connections_json.is_some() {
        env.push(json!({ "name": "BLOK_CONNECTIONS_JSON", "secretRef": "connections" }));
    }
    for (name, value) in spec.env {
        env.push(json!({ "name": name, "value": value }));
    }
    Value::Array(env)
}

/// Names `blokctl cloud` sets itself, or that carry secrets and so belong in `--connections`.
fn reserved_env(name: &str) -> bool {
    matches!(
        name,
        "DATABASE_URL" | "BLOK_JWT_SECRET" | "BLOK_DB_POOL_MAX" | "PORT" | "BLOK_CONNECTIONS_JSON"
    ) || name.starts_with("BLOK_CONN_")
        || name.starts_with("BLOK_JWT_")
}

/// Parses `--env NAME=VALUE` values, refusing reserved and malformed names.
pub fn parse_env(values: &[String]) -> Result<Vec<(String, String)>, BlokError> {
    let mut env = Vec::with_capacity(values.len());
    for raw in values {
        let (name, value) = raw
            .split_once('=')
            .ok_or_else(|| cloud_error(format!("--env {raw}: expected NAME=VALUE")))?;
        let valid = !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && !name.as_bytes()[0].is_ascii_digit();
        if !valid {
            return Err(cloud_error(format!(
                "--env {name}: not an environment variable name"
            )));
        }
        if reserved_env(name) {
            return Err(cloud_error(format!(
                "--env {name}: blokctl cloud sets it, or it carries a secret (put secrets in --connections)"
            )));
        }
        env.push((name.to_owned(), value.to_owned()));
    }
    Ok(env)
}

/// The project's cloud connections: `--connections <file>`, else `.blok/connections.cloud.secret.json`
/// when it exists. Same shape as `.blok/connections.secret.json`; checked, then sent compact.
fn load_cloud_connections(
    project_dir: &Path,
    explicit: Option<&Path>,
) -> Result<Option<String>, BlokError> {
    let path = match explicit {
        Some(path) => project_dir.join(path),
        None => project_dir.join(CLOUD_CONNECTIONS_FILE),
    };
    if explicit.is_none() && !path.exists() {
        return Ok(None);
    }
    ensure_ignored(project_dir, &path)?;
    let text = std::fs::read_to_string(&path).map_err(|e| cli_io("read cloud connections", &e))?;
    let connections = connections_from_json(&path.display().to_string(), &text)?;
    eprintln!(
        "blok cloud: {} connection(s) from {}",
        connections.len(),
        path.display()
    );
    // `{ alias: { field: value } }`, the one shape the panel stores.
    Ok(Some(json!(connections).to_string()))
}

/// Refuses a connections file inside the project that `.dockerignore` would let into the image.
fn ensure_ignored(project_dir: &Path, path: &Path) -> Result<(), BlokError> {
    let Ok(rel) = path.strip_prefix(project_dir) else {
        return Ok(());
    };
    let rel = rel.to_string_lossy().replace('\\', "/");
    let ignore = std::fs::read_to_string(project_dir.join(".dockerignore")).unwrap_or_default();
    let covered = ignore.lines().map(str::trim).any(|line| {
        line == rel
            || (line == ".blok/*.secret.json"
                && rel.starts_with(".blok/")
                && !rel[6..].contains('/')
                && rel.ends_with(".secret.json"))
    });
    if covered {
        return Ok(());
    }
    Err(cloud_error(format!(
        "{rel} would be copied into the image: .dockerignore does not exclude it"
    ))
    .with_remediation("add `.blok/*.secret.json` to .dockerignore"))
}

/// Writes the `deploy init` `.dockerignore` when the project has none: before the connections
/// file is read, which it keeps out of the image (BLOK-247).
fn ensure_dockerignore(project_dir: &Path) -> Result<(), BlokError> {
    if project_dir.join(".dockerignore").exists() {
        return Ok(());
    }
    let mut written = Vec::new();
    write_project_file(
        project_dir,
        ".dockerignore",
        DOCKERIGNORE_CONTENT,
        &mut written,
    )?;
    eprintln!("blok cloud: wrote .dockerignore");
    Ok(())
}

/// Refuses an app whose blok.json names a newer BLOK than the image it would run on, whose
/// `blokctl` may not start it (BLOK-400). An image whose tag names no release is not compared.
fn refuse_newer_app(blok: Option<&str>, base_image: &str) -> Result<(), BlokError> {
    let (Some(raw), Some(base)) = (blok, image_release(base_image)) else {
        return Ok(());
    };
    if Version::parse(raw).is_none_or(|app| app <= base) {
        return Ok(());
    }
    Err(BlokError::invalid_input(
        format!("the app asks for BLOK {raw} in blok.json, and would be built on {base}"),
        NODE,
    )
    .with_remediation(format!(
        "update blokctl (`blokctl upgrade`), or name an image of BLOK {raw} with --base-image"
    )))
}

/// The BLOK release in an image's tag, `<release>` or `<release>-<digest>` (a registry's own copy).
fn image_release(image: &str) -> Option<Version> {
    let tag = image.split('@').next()?.rsplit_once(':')?.1;
    let release = match tag.rsplit_once('-') {
        Some((release, build))
            if build.len() >= 7 && build.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            release
        }
        _ => tag,
    };
    Version::parse(release)
}

/// Writes the `deploy init` Dockerfile when the project has none.
fn ensure_dockerfile(project_dir: &Path, base_image: &str) -> Result<Vec<String>, BlokError> {
    let mut written = Vec::new();
    if !project_dir.join("Dockerfile").exists() {
        let project = BlokProjectConfig::load(project_dir)?;
        let dockerfile = render_project_dockerfile(project_dir, &project.runtimes, base_image);
        write_project_file(project_dir, "Dockerfile", &dockerfile, &mut written)?;
    }
    Ok(written)
}

/// Builds and pushes `apps/<app>:v<unix time>`; the build log goes to stderr.
fn build_image(
    project_dir: &Path,
    app: &str,
    base_image: &str,
    local_docker: bool,
    install: &Install,
) -> Result<String, BlokError> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let repo_tag = format!("apps/{app}:v{secs}");
    let image = format!("{}/{repo_tag}", install.acr_server);
    let base_arg = format!("BLOKCTL_IMAGE={base_image}");
    let context = project_dir.to_string_lossy();
    eprintln!("blok cloud: building {image}");
    if local_docker {
        run_az_streaming(&["acr", "login", "--name", &install.acr], stderr())?;
        let build = [
            "build",
            "--platform",
            "linux/amd64",
            "--build-arg",
            &base_arg,
            "--tag",
            &image,
            &context,
        ];
        run_streaming("docker", &build, stderr())?;
        run_streaming("docker", &["push", &image], stderr())?;
    } else {
        let build = [
            "acr",
            "build",
            "--registry",
            &install.acr,
            "--image",
            &repo_tag,
            "--build-arg",
            &base_arg,
            "--platform",
            "linux/amd64",
            &context,
        ];
        run_az_streaming(&build, stderr())?;
    }
    Ok(image)
}

/// A repository-scoped pull-only token for `apps/<app>` (a Contributor cannot grant `AcrPull`),
/// with a fresh password1; returns the username and password.
fn acr_pull_token(app: &str, acr: &str) -> Result<(String, String), BlokError> {
    let token = format!("{app}-pull");
    let repository = format!("apps/{app}");
    let exists = az(&[
        "acr", "token", "show", "-r", acr, "-n", &token, "-o", "none",
    ])
    .is_ok();
    if !exists {
        let create = [
            "acr",
            "token",
            "create",
            "-r",
            acr,
            "-n",
            &token,
            "--repository",
            &repository,
            "content/read",
            "--no-passwords",
            "-o",
            "none",
        ];
        az(&create)?;
    }
    let generate = [
        "acr",
        "token",
        "credential",
        "generate",
        "-r",
        acr,
        "-n",
        &token,
        "--password1",
        "--expiration-in-days",
        ACR_TOKEN_DAYS,
        "-o",
        "json",
    ];
    let credentials = az_json(&generate)?;
    let password = credentials["passwords"]
        .as_array()
        .and_then(|list| list.iter().find(|p| p["name"] == "password1"))
        .and_then(|p| p["value"].as_str())
        .ok_or_else(|| cloud_error("az acr token credential generate returned no password1"))?;
    Ok((token, password.to_owned()))
}

/// The admin login of the shared Postgres server.
struct Postgres {
    host: String,
    admin_user: String,
    admin_password: String,
    core_group: String,
}

impl Postgres {
    async fn connect(&self, database: &str) -> Result<PgAdmin, BlokError> {
        PgAdmin::connect(&self.host, &self.admin_user, &self.admin_password, database)
            .await
            .map_err(|e| {
                e.with_remediation(format!(
                    "the server takes only listed IPs: az postgres flexible-server firewall-rule create \
                     -g {} --server-name <server> --name operator \
                     --start-ip-address <your ip> --end-ip-address <your ip>",
                    self.core_group
                ))
            })
    }
}

/// One app's database login and JWT secret, kept in the secrets file across deploys.
#[derive(Serialize, Deserialize)]
struct AppCreds {
    db: String,
    role: String,
    password: String,
    jwt_secret: String,
}

impl AppCreds {
    fn generate(app: &str) -> Result<Self, BlokError> {
        let ident = format!("app_{}", app.replace('-', "_"));
        Ok(Self {
            db: ident.clone(),
            role: ident,
            password: random_hex(16)?,
            jwt_secret: random_hex(32)?,
        })
    }

    fn database_url(&self, host: &str) -> String {
        format!(
            "postgres://{}:{}@{host}:5432/{}?sslmode=require",
            self.role, self.password, self.db
        )
    }
}

/// Creates (or re-passwords) the app's role, creates its database owned by that role, and lets
/// the role create tables: on Azure `public` belongs to `azure_pg_admin`, so without the grant
/// the app's first migration fails with `permission denied for schema public`.
async fn provision_database(pg: &Postgres, creds: &AppCreds) -> Result<(), BlokError> {
    let role = sql_ident(&creds.role)?;
    let db = sql_ident(&creds.db)?;
    if !creds.password.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(cloud_error(format!(
            "the stored password of role {role} must be letters and digits only"
        )));
    }
    let mut admin = pg.connect("postgres").await?;
    let role_exists = admin
        .exists("SELECT 1 FROM pg_roles WHERE rolname = $1", &creds.role)
        .await?;
    let verb = if role_exists { "ALTER" } else { "CREATE" };
    let password = &creds.password;
    admin
        .execute(format!(
            "{verb} ROLE {role} WITH LOGIN PASSWORD '{password}'"
        ))
        .await?;
    let db_exists = admin
        .exists("SELECT 1 FROM pg_database WHERE datname = $1", &creds.db)
        .await?;
    if !db_exists {
        // The admin must be able to SET ROLE to the owner it names (Postgres 16+).
        admin
            .execute(format!("GRANT {role} TO CURRENT_USER"))
            .await?;
        admin
            .execute(format!("CREATE DATABASE {db} OWNER {role}"))
            .await?;
    }
    admin.close().await;
    let mut app_db = pg.connect(&creds.db).await?;
    app_db
        .execute(format!("GRANT CREATE ON SCHEMA public TO {role}"))
        .await?;
    app_db.close().await;
    Ok(())
}

/// A Postgres identifier this module made itself (`app_<name>`), quoted.
fn sql_ident(name: &str) -> Result<String, BlokError> {
    let ok = (1..=63).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if ok {
        Ok(format!("\"{name}\""))
    } else {
        Err(cloud_error(format!(
            "\"{name}\" is not a database name this command made"
        )))
    }
}

/// shortcut: reads `/dev/urandom`, so `cloud deploy` runs on macOS and Linux; use `getrandom` for Windows.
fn random_hex(bytes: usize) -> Result<String, BlokError> {
    let mut buf = vec![0_u8; bytes];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .map_err(|e| cli_io("read /dev/urandom", &e))?;
    Ok(buf.iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    }))
}

/// `~/.blokcloud/<profile>.secret.json`: never printed, rewritten only to add an app.
struct SecretsFile {
    path: PathBuf,
    doc: Value,
}

impl SecretsFile {
    fn load() -> Result<Self, BlokError> {
        let home = std::env::var_os("HOME").ok_or_else(|| cloud_error("HOME is not set"))?;
        let profile = std::env::var("BLOK_CLOUD_PROFILE")
            .ok()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| DEFAULT_PROFILE.to_owned());
        let path = PathBuf::from(home)
            .join(".blokcloud")
            .join(format!("{profile}.secret.json"));
        let text = std::fs::read_to_string(&path).map_err(|e| {
            cli_io(&format!("read {}", path.display()), &e).with_remediation(
                "blokctl cloud needs a BLOK Cloud install's operator profile (BLOK_CLOUD_PROFILE picks it)",
            )
        })?;
        let doc = serde_json::from_str(&text)
            .map_err(|e| cloud_error(format!("{} is not JSON: {e}", path.display())))?;
        Ok(Self { path, doc })
    }

    fn postgres(&self, install: &Install) -> Result<Postgres, BlokError> {
        let field = |key: &str| {
            self.doc["postgres"][key]
                .as_str()
                .map(ToOwned::to_owned)
                .ok_or_else(|| cloud_error(format!("the secrets file has no postgres.{key}")))
        };
        Ok(Postgres {
            host: field("host")?,
            admin_user: field("admin_user")?,
            admin_password: field("admin_password")?,
            core_group: install.core_group.clone(),
        })
    }

    /// The app's stored credentials, or new ones saved before anything uses them.
    fn app(&mut self, app: &str) -> Result<AppCreds, BlokError> {
        if let Some(entry) = self.doc["apps"].get(app) {
            return serde_json::from_value(entry.clone())
                .map_err(|e| cloud_error(format!("the secrets file entry apps.{app}: {e}")));
        }
        let creds = AppCreds::generate(app)?;
        let entry = serde_json::to_value(&creds).map_err(|e| cloud_error(e.to_string()))?;
        let apps = self
            .doc
            .as_object_mut()
            .ok_or_else(|| cloud_error("the secrets file is not a JSON object"))?
            .entry("apps")
            .or_insert_with(|| json!({}));
        apps.as_object_mut()
            .ok_or_else(|| cloud_error("the secrets file's apps is not an object"))?
            .insert(app.to_owned(), entry);
        self.save()?;
        Ok(creds)
    }

    /// Writes beside the file, then renames over it, so a crash never leaves it half written.
    fn save(&self) -> Result<(), BlokError> {
        let text =
            serde_json::to_string_pretty(&self.doc).map_err(|e| cloud_error(e.to_string()))?;
        let tmp = self.path.with_extension("json.tmp");
        let io = |e: std::io::Error| cli_io("write the secrets file", &e);
        std::fs::write(&tmp, "").map_err(io)?;
        let perms = std::fs::metadata(&self.path).map_err(io)?.permissions();
        std::fs::set_permissions(&tmp, perms).map_err(io)?;
        std::fs::write(&tmp, format!("{text}\n")).map_err(io)?;
        std::fs::rename(&tmp, &self.path).map_err(io)
    }
}

/// The ARM REST API with the operator's `az login` token.
struct Arm {
    client: reqwest::Client,
    token: String,
    subscription: String,
    apps_group: String,
}

impl Arm {
    fn login(install: &Install) -> Result<Self, BlokError> {
        let resource = format!("{ARM}/");
        let access = az_json(&[
            "account",
            "get-access-token",
            "--resource",
            &resource,
            "-o",
            "json",
        ])?;
        let field = |key: &str| {
            access[key]
                .as_str()
                .map(ToOwned::to_owned)
                .ok_or_else(|| cloud_error(format!("az account get-access-token gave no {key}")))
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_mins(1))
            .build()
            .map_err(|e| cloud_error(format!("http client: {e}")))?;
        Ok(Self {
            client,
            token: field("accessToken")?,
            subscription: field("subscription")?,
            apps_group: install.apps_group.clone(),
        })
    }

    fn group_url(&self) -> String {
        format!(
            "{ARM}/subscriptions/{}/resourceGroups/{}/providers/Microsoft.App",
            self.subscription, self.apps_group
        )
    }

    fn environment_id(&self, environment: &str) -> String {
        let url = self.group_url();
        let id = url.trim_start_matches(ARM);
        format!("{id}/managedEnvironments/{environment}")
    }

    /// PUTs the body, then polls until the app is provisioned; returns its ingress FQDN.
    async fn put_container_app(&self, app: &str, body: &Value) -> Result<String, BlokError> {
        let url = format!(
            "{}/containerApps/{app}?api-version={API_VERSION}",
            self.group_url()
        );
        self.send(self.client.put(&url).json(body)).await?;
        let deadline = Instant::now() + Duration::from_mins(10);
        // A new app can read Failed for a few seconds (its first image pull, with a pull password
        // minted moments before) and then go on to Succeeded: only a Failed that lasts counts.
        let mut failed_since: Option<Instant> = None;
        loop {
            let state = self.send(self.client.get(&url)).await?;
            let props = &state["properties"];
            let provisioning = props["provisioningState"].as_str().unwrap_or("Unknown");
            if provisioning == "Succeeded" {
                return props["configuration"]["ingress"]["fqdn"]
                    .as_str()
                    .map(ToOwned::to_owned)
                    .ok_or_else(|| {
                        cloud_error(format!("container app {app} has no ingress FQDN"))
                    });
            }
            let failed = matches!(provisioning, "Failed" | "Canceled");
            failed_since = failed.then(|| failed_since.unwrap_or_else(Instant::now));
            if failed_since.is_some_and(|since| since.elapsed() > Duration::from_secs(90)) {
                return Err(cloud_error(format!(
                    "container app {app}: provisioning {provisioning}"
                ))
                .with_remediation(format!("blokctl cloud logs --name {app}")));
            }
            if Instant::now() > deadline {
                return Err(BlokError::timeout(NODE)
                    .with_remediation(format!("container app {app} is still {provisioning}")));
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Result<Value, BlokError> {
        let response = request
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| cloud_error(format!("Azure Resource Manager: {e}")))?;
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(body);
        }
        let message = body["error"]["message"].as_str().unwrap_or("no message");
        Err(cloud_error(format!(
            "Azure Resource Manager {status}: {message}"
        )))
    }
}

/// Waits (up to 2 min) for the app's `/ready`, which also wakes a hibernating replica.
async fn wait_ready(client: &reqwest::Client, url: &str) -> Option<Duration> {
    let started = Instant::now();
    let ready = format!("{url}/ready");
    while started.elapsed() < Duration::from_mins(2) {
        if let Ok(response) = client.get(&ready).send().await
            && response.status().is_success()
        {
            return Some(started.elapsed());
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    None
}

fn stderr() -> Stdio {
    Stdio::from(std::io::stderr())
}

fn az_command(args: &[&str]) -> Command {
    let mut command = Command::new(blok_triggers::tool_binary("az"));
    // The Azure CLI's own Python prints SyntaxWarnings on some installs.
    command
        .args(args)
        .arg("--only-show-errors")
        .env("PYTHONWARNINGS", "ignore");
    command
}

/// Runs `az` and returns its stdout; its stderr becomes the error.
fn az(args: &[&str]) -> Result<String, BlokError> {
    let out = az_command(args)
        .output()
        .map_err(|e| spawn_error("az", &e))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(cloud_error(format!(
        "az {} failed: {}",
        args.iter().take(3).copied().collect::<Vec<_>>().join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    )))
}

fn az_json(args: &[&str]) -> Result<Value, BlokError> {
    serde_json::from_str(&az(args)?).map_err(|e| cloud_error(format!("az output: {e}")))
}

fn run_az_streaming(args: &[&str], stdout: Stdio) -> Result<(), BlokError> {
    wait_streaming("az", az_command(args).stdout(stdout))
}

fn run_streaming(program: &str, args: &[&str], stdout: Stdio) -> Result<(), BlokError> {
    wait_streaming(program, Command::new(program).args(args).stdout(stdout))
}

fn wait_streaming(program: &str, command: &mut Command) -> Result<(), BlokError> {
    let status = command.status().map_err(|e| spawn_error(program, &e))?;
    if status.success() {
        Ok(())
    } else {
        Err(cloud_error(format!("{program} exited with {status}")))
    }
}

fn spawn_error(program: &str, err: &std::io::Error) -> BlokError {
    cli_io(&format!("run {program}"), err)
        .with_remediation("BLOK Cloud v0 needs the Azure CLI (`az`), logged in with `az login`")
}

fn cloud_error(message: impl Into<String>) -> BlokError {
    BlokError::new("cloud_failed", message, NODE, ErrorCategory::Dependency)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Marker values, not credentials: each must land in exactly one ACA secret.
    const TOKEN_NAME: &str = "shop-pull";
    const MARK_ACR: &str = "marker-acr";
    const MARK_DB: &str = "marker-db";
    const MARK_JWT: &str = "marker-jwt";

    fn install() -> Install {
        Install::from_profile(&json!({ "azure": {
            "subscription": "sub",
            "region": "centralus",
            "coreGroup": "blokcloud-core-centralus-rg",
            "appsGroup": "blokcloud-apps-centralus-rg",
            "acr": "crblokcloudcus",
            "acrServer": "crblokcloudcus.azurecr.io",
            "environments": { "hibernate": "cae-xp", "always_on": "cae-std" },
        }}))
        .unwrap()
    }

    #[test]
    fn an_app_on_a_newer_blok_than_its_image_is_refused() {
        let copy = "crblokcloudcus.azurecr.io/blokctl:3.0.0-beta.37-0123abcd";
        let err = refuse_newer_app(Some("3.0.0-beta.38"), copy).unwrap_err();
        assert_eq!(err.code, "invalid_input");
        assert!(
            err.message.contains("BLOK 3.0.0-beta.38"),
            "{}",
            err.message
        );
        assert!(
            err.message.contains("built on 3.0.0-beta.37"),
            "{}",
            err.message
        );
        assert!(refuse_newer_app(Some("3.0.0"), copy).is_err());
        for same_or_older in ["3.0.0-beta.37", "3.0.0-beta.9"] {
            refuse_newer_app(Some(same_or_older), copy).unwrap();
        }
        let own = env!("CARGO_PKG_VERSION");
        refuse_newer_app(Some(own), DEFAULT_BLOKCTL_IMAGE).unwrap();
        assert!(refuse_newer_app(Some("3.999.0"), DEFAULT_BLOKCTL_IMAGE).is_err());
        for unnamed in [
            "reg:5000/blokctl",
            "blokctl:test",
            "reg/blokctl@sha256:0123",
        ] {
            refuse_newer_app(Some("3.999.0"), unnamed).unwrap();
        }
    }

    fn spec(tier: Tier) -> AppSpec<'static> {
        AppSpec {
            name: "shop",
            tier,
            location: "centralus",
            registry_server: "crblokcloudcus.azurecr.io",
            environment_id: "/subscriptions/s/resourceGroups/blokcloud-apps-centralus-rg/providers/Microsoft.App/managedEnvironments/env",
            image: "crblokcloudcus.azurecr.io/apps/shop:v1",
            registry_username: TOKEN_NAME,
            registry_password: MARK_ACR,
            database_url: MARK_DB,
            jwt_secret: MARK_JWT,
            connections_json: None,
            env: &[],
        }
    }

    #[test]
    fn connections_go_in_one_secret_and_env_stays_plain() {
        const MARK_CONN: &str = r#"{"plane":{"token":"marker-conn"}}"#;
        let env = vec![("FORGE_MODE".to_owned(), "cloud".to_owned())];
        let mut with = spec(Tier::AlwaysOn);
        with.connections_json = Some(MARK_CONN);
        with.env = &env;
        let body = container_app_body(&with);
        let secrets = body["properties"]["configuration"]["secrets"]
            .as_array()
            .unwrap();
        assert!(secrets.contains(&json!({ "name": "connections", "value": MARK_CONN })));
        let vars = body["properties"]["template"]["containers"][0]["env"]
            .as_array()
            .unwrap();
        assert!(
            vars.contains(&json!({ "name": "BLOK_CONNECTIONS_JSON", "secretRef": "connections" }))
        );
        assert!(vars.contains(&json!({ "name": "FORGE_MODE", "value": "cloud" })));
        let rendered = body["properties"]["template"].to_string();
        assert!(!rendered.contains("marker-conn"));
        let without = container_app_body(&spec(Tier::AlwaysOn)).to_string();
        assert!(!without.contains("BLOK_CONNECTIONS_JSON"));
    }

    #[test]
    fn env_refuses_reserved_and_malformed_names() {
        let ok = parse_env(&["A_B=1=2".to_owned()]).unwrap();
        assert_eq!(ok, vec![("A_B".to_owned(), "1=2".to_owned())]);
        for bad in [
            "DATABASE_URL=x",
            "BLOK_CONN_PLANE__TOKEN=x",
            "BLOK_JWT_SECRET=x",
            "1A=x",
            "A-B=x",
            "NOVALUE",
        ] {
            assert!(parse_env(&[bad.to_owned()]).is_err(), "{bad}");
        }
    }

    #[test]
    fn every_connections_file_shape_reaches_the_panel_by_alias() {
        let want = json!({ "probe": { "apiKey": "k", "url": "u" } });
        for file in [
            json!({ "probe": { "apiKey": "k", "url": "u" } }),
            json!({ "connections": { "probe": { "apiKey": "k", "url": "u" } } }),
            json!({ "probe": { "apiKey": "k", "url": "u", "unset": null } }),
            json!({ "connections": { "probe": { "provider": "x", "fields": { "apiKey": "k", "url": "u" } } } }),
        ] {
            let read = connections_from_json("it", &file.to_string()).unwrap();
            assert_eq!(json!(read), want, "{file}");
        }
    }

    #[test]
    fn connections_file_must_be_dockerignored() {
        let dir =
            std::env::temp_dir().join(format!("blok-cloud-ignore-{}", random_hex(6).unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(".blok/connections.cloud.secret.json");
        assert!(ensure_ignored(&dir, &file).is_err());
        std::fs::write(dir.join(".dockerignore"), DOCKERIGNORE_CONTENT).unwrap();
        assert!(ensure_ignored(&dir, &file).is_ok());
        assert!(ensure_ignored(&dir, &dir.join("conn.json")).is_err());
        assert!(ensure_ignored(&dir, Path::new("/elsewhere/conn.json")).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_project_without_a_dockerignore_gets_one_before_its_connections_are_read() {
        let dir =
            std::env::temp_dir().join(format!("blok-cloud-noignore-{}", random_hex(6).unwrap()));
        std::fs::create_dir_all(dir.join(".blok")).unwrap();
        let file = dir.join(CLOUD_CONNECTIONS_FILE);
        std::fs::write(&file, r#"{ "probe": { "apiKey": "k" } }"#).unwrap();
        ensure_dockerignore(&dir).unwrap();
        assert!(load_cloud_connections(&dir, None).unwrap().is_some());
        // One the project wrote is never touched.
        std::fs::write(dir.join(".dockerignore"), "node_modules\n").unwrap();
        ensure_dockerignore(&dir).unwrap();
        assert!(load_cloud_connections(&dir, None).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn body_keeps_secret_values_in_aca_secrets_only() {
        let body = container_app_body(&spec(Tier::Hibernate));
        let config = &body["properties"]["configuration"];
        let secrets = config["secrets"].as_array().unwrap();
        let value = |name: &str| {
            secrets
                .iter()
                .find(|s| s["name"] == name)
                .and_then(|s| s["value"].as_str())
                .unwrap()
                .to_owned()
        };
        assert_eq!(value("acr-pull"), MARK_ACR);
        assert_eq!(value("db-url"), MARK_DB);
        assert_eq!(value("jwt"), MARK_JWT);
        let registry = &config["registries"][0];
        assert_eq!(registry["username"], TOKEN_NAME);
        let pull_ref = registry["passwordSecretRef"].as_str().unwrap();
        assert_eq!(value(pull_ref), MARK_ACR);

        let env = &body["properties"]["template"]["containers"][0]["env"];
        let env_var = |name: &str| {
            env.as_array()
                .unwrap()
                .iter()
                .find(|e| e["name"] == name)
                .unwrap()
                .clone()
        };
        assert_eq!(
            env_var("DATABASE_URL"),
            json!({ "name": "DATABASE_URL", "secretRef": "db-url" })
        );
        assert_eq!(
            env_var("BLOK_JWT_SECRET"),
            json!({ "name": "BLOK_JWT_SECRET", "secretRef": "jwt" })
        );
        assert_eq!(env_var("BLOK_DB_POOL_MAX")["value"], "4");
        // No secret value appears anywhere outside `configuration.secrets`.
        let template = body["properties"]["template"].to_string();
        for secret in [MARK_ACR, MARK_DB, MARK_JWT] {
            assert!(
                !template.contains(secret),
                "{secret} leaked into the template"
            );
        }
    }

    #[test]
    fn body_probes_ready_within_the_aca_threshold() {
        let body = container_app_body(&spec(Tier::Hibernate));
        let probes = body["properties"]["template"]["containers"][0]["probes"]
            .as_array()
            .unwrap();
        let readiness = probes.iter().find(|p| p["type"] == "Readiness").unwrap();
        assert_eq!(readiness["httpGet"]["path"], "/ready");
        assert_eq!(readiness["httpGet"]["port"], 8080);
        let threshold = readiness["failureThreshold"].as_u64().unwrap();
        assert!((1..=48).contains(&threshold));
        assert_eq!(
            body["properties"]["configuration"]["ingress"]["targetPort"],
            8080
        );
        assert_eq!(
            body["properties"]["configuration"]["ingress"]["external"],
            true
        );
    }

    #[test]
    fn tier_picks_environment_and_minimum_replicas() {
        let hibernate = container_app_body(&spec(Tier::Hibernate));
        assert_eq!(
            hibernate["properties"]["template"]["scale"]["minReplicas"],
            0
        );
        let always_on = container_app_body(&spec(Tier::AlwaysOn));
        assert_eq!(
            always_on["properties"]["template"]["scale"]["minReplicas"],
            1
        );
        let install = install();
        assert_eq!(Tier::Hibernate.environment(&install), "cae-xp");
        assert_eq!(Tier::AlwaysOn.environment(&install), "cae-std");
        assert_eq!(
            always_on["properties"]["environmentId"],
            spec(Tier::AlwaysOn).environment_id
        );
        assert_eq!(always_on["location"], "centralus");
        assert_eq!(always_on["tags"]["project"], "blok-cloud");
    }

    #[test]
    fn resources_stay_in_blokcloud_groups() {
        let install = install();
        let arm = Arm {
            client: reqwest::Client::new(),
            token: String::new(),
            subscription: "sub".to_owned(),
            apps_group: install.apps_group.clone(),
        };
        assert_eq!(
            arm.environment_id(Tier::Hibernate.environment(&install)),
            "/subscriptions/sub/resourceGroups/blokcloud-apps-centralus-rg/providers/Microsoft.App/managedEnvironments/cae-xp"
        );
        let outside = json!({ "azure": {
            "region": "r", "coreGroup": "metafour-rg", "appsGroup": "blokcloud-apps-r-rg",
            "acr": "a", "acrServer": "a.azurecr.io",
            "environments": { "hibernate": "x", "always_on": "s" },
        }});
        assert!(Install::from_profile(&outside).is_err());
        assert!(Install::from_profile(&json!({})).is_err());
    }

    #[test]
    fn an_old_profile_without_azure_points_at_configure() {
        let old = json!({ "postgres": { "host": "h" }, "apps": {} });
        for doc in [old, json!({ "azure": null })] {
            let err = Install::from_profile(&doc).unwrap_err();
            assert!(err.message.contains("no azure object"), "{}", err.message);
            let hint = err.extra.and_then(|x| x.remediation).unwrap_or_default();
            assert!(hint.contains("bun scripts/configure.ts azure"), "{hint}");
        }
    }

    #[test]
    fn profile_keys_read_in_either_case() {
        let camel = json!({ "azure": {
            "region": "r", "coreGroup": "blokcloud-core-r-rg", "appsGroup": "blokcloud-apps-r-rg",
            "acr": "a", "acrServer": "a.azurecr.io",
            "environments": { "hibernate": "x", "alwaysOn": "s" },
        }});
        let snake = json!({ "azure": {
            "region": "r", "core_group": "blokcloud-core-r-rg", "apps_group": "blokcloud-apps-r-rg",
            "acr": "a", "acr_server": "a.azurecr.io", "base_image": "img",
            "environments": { "hibernate": "x", "always_on": "s" },
        }});
        for doc in [camel, snake] {
            let install = Install::from_profile(&doc).unwrap();
            assert_eq!(Tier::AlwaysOn.environment(&install), "s");
            assert_eq!(install.acr_server, "a.azurecr.io");
        }
    }

    #[test]
    fn app_names_follow_container_app_rules() {
        assert!(valid_app_name("shop"));
        assert!(valid_app_name("my-shop-2"));
        for bad in [
            "s",
            "2shop",
            "shop-",
            "my--shop",
            "Shop",
            "shop_1",
            &"a".repeat(33),
        ] {
            assert!(!valid_app_name(bad), "{bad} should be refused");
        }
    }

    #[test]
    fn app_credentials_are_random_and_url_safe() {
        let a = AppCreds::generate("my-shop").unwrap();
        let b = AppCreds::generate("my-shop").unwrap();
        assert_eq!(a.db, "app_my_shop");
        assert_eq!(a.role, "app_my_shop");
        assert_eq!(a.password.len(), 32);
        assert_eq!(a.jwt_secret.len(), 64);
        assert_ne!(a.password, b.password);
        let url = a.database_url("h.example");
        let (login, place) = url.split_once('@').unwrap();
        assert_eq!(login, ["postgres://", &a.role, ":", &a.password].concat());
        assert_eq!(place, "h.example:5432/app_my_shop?sslmode=require");
        assert_eq!(sql_ident(&a.role).unwrap(), "\"app_my_shop\"");
        assert!(sql_ident("x\"; DROP").is_err());
    }
}
