//! `blokctl cloud ls|deploys|rollback|promote|env|vars|backups|open`: the panel's API from the
//! terminal, like the Vercel CLI (CLOUD-75).
//!
//! Each command is one or two calls on the signed-in API (`blokctl cloud login`, or
//! `BLOK_CLOUD_TOKEN` + `BLOK_CLOUD_URL`) and prints a short table, or the panel's own JSON with
//! `--json`. Variables are staged like the panel's Settings page (`PATCH /v1/projects/:id/pending`)
//! and reach the app on its next deploy (`--apply` redeploys at once); a secret value is sealed for
//! the panel's CLI key (`e2.` envelope, as `cloud deploy --connections` does) before it leaves.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use clap::Subcommand;
use serde_json::{Value, json};

use super::cloud_api::{Api, cloud_error, project_id, seal_e2};

/// The `blokctl cloud` commands over the panel's API (flattened into `cloud`).
#[derive(Debug, Subcommand)]
pub enum ManageAction {
    /// List your projects (production; `cloud env ls` lists a project's environments).
    Ls {
        /// Print the panel's JSON.
        #[arg(long)]
        json: bool,
    },
    /// List a project's last 100 deploys, newest first.
    Deploys {
        /// The project's name in the panel (defaults to the slug of `blok.json` `name`).
        app: Option<String>,
        /// Another environment's deploys (`staging`, ...).
        #[arg(long = "env")]
        environment: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Roll the project back to an earlier deploy (`blokctl cloud rollback forge 41`); a warm
    /// revision of an Always-on app takes the traffic back in seconds.
    Rollback {
        app: String,
        /// The deploy number to go back to (`blokctl cloud deploys` lists them).
        n: u64,
        #[arg(long)]
        json: bool,
    },
    /// Run the project's live deploy (or `--n`) in another environment, reusing its image.
    Promote {
        app: Option<String>,
        /// The environment that runs it (`production`, `staging`, ...).
        #[arg(long)]
        to: String,
        /// The deploy number to promote (default: the live one).
        #[arg(long)]
        n: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    /// The project's environments: `ls` (the default), `add <name>`, `rm <name> --yes`.
    Env {
        #[command(subcommand)]
        action: Option<EnvAction>,
        /// The project's name in the panel (defaults to the slug of `blok.json` `name`).
        #[arg(long, global = true)]
        name: Option<String>,
        #[arg(long, global = true)]
        json: bool,
    },
    /// The project's environment variables: `ls` (the default), `set KEY=VALUE..`, `unset KEY..`,
    /// `pull` (into `.env.local`, for `blokctl dev`). Changes are staged and reach the app on its next deploy (`--apply` redeploys now).
    Vars {
        #[command(subcommand)]
        action: Option<VarsAction>,
        #[arg(long, global = true)]
        name: Option<String>,
        #[arg(long, global = true)]
        json: bool,
    },
    /// The project's database backups: `ls` (the default), `create`, `restore <backup>`,
    /// `switch <restore>`.
    Backups {
        #[command(subcommand)]
        action: Option<BackupsAction>,
        #[arg(long, global = true)]
        name: Option<String>,
        #[arg(long, global = true)]
        json: bool,
    },
    /// Print the project's URL and its page in the panel.
    Open {
        app: Option<String>,
        /// Another environment's URL.
        #[arg(long = "env")]
        environment: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum EnvAction {
    /// List the environments, production first.
    Ls,
    /// Create an environment (its own app, database and URL); a GitHub project deploys its branch.
    Add {
        env: String,
        /// The branch it deploys (GitHub projects).
        #[arg(long)]
        branch: Option<String>,
        #[arg(long, value_parser = ["hibernate", "always-on"])]
        plan: Option<String>,
        /// Copy production's variables and connections.
        #[arg(long)]
        copy_settings: bool,
        /// Do not queue its first deploy.
        #[arg(long)]
        no_deploy: bool,
    },
    /// Delete an environment with its app, domains and database.
    #[command(alias = "remove")]
    Rm {
        env: String,
        /// Confirm the deletion (it cannot be undone).
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum VarsAction {
    /// List the live variables (secrets show as set) and the staged changes.
    Ls,
    /// Stage variables: `KEY=VALUE` (repeatable).
    Set {
        #[arg(required = true, value_name = "KEY=VALUE")]
        pairs: Vec<String>,
        /// Secret values: sealed before they leave, never shown again.
        #[arg(long, conflicts_with = "public")]
        secret: bool,
        /// Public values (`BLOK_PUBLIC_*`, visible to the page app).
        #[arg(long)]
        public: bool,
        /// Redeploy now with the staged changes.
        #[arg(long)]
        apply: bool,
    },
    /// Stage the removal of variables.
    Unset {
        #[arg(required = true)]
        keys: Vec<String>,
        #[arg(long)]
        apply: bool,
    },
    /// Write the variables, staged changes included, into `.env.local`, which `blokctl dev` reads.
    /// Secrets are never downloaded; lines of yours in the file stay.
    Pull {
        /// Another environment's variables (`staging`, ...).
        #[arg(long = "env")]
        environment: Option<String>,
        #[arg(long, default_value = super::local_env::FILE)]
        file: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub enum BackupsAction {
    /// List the backups and the restores.
    Ls,
    /// Back the database up now.
    Create,
    /// Restore a backup into a new database (the app keeps its own until `switch`).
    Restore { backup: String },
    /// Switch the app to a restored database and redeploy it.
    Switch { restore: String },
}

/// Runs one of these commands with the signed-in session.
pub async fn dispatch(dir: &Path, action: ManageAction) -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    run(&mut api, dir, action).await
}

async fn run(api: &mut Api, dir: &Path, action: ManageAction) -> Result<String, BlokError> {
    let app = |name: Option<String>| super::cloud::app_name(dir, name.as_deref());
    match action {
        ManageAction::Ls { json } => list_projects(api, json).await,
        ManageAction::Deploys {
            app: name,
            environment,
            json,
        } => deploys(api, &app(name)?, environment.as_deref(), json).await,
        ManageAction::Rollback { app: name, n, json } => rollback(api, &name, n, json).await,
        ManageAction::Promote {
            app: name,
            to,
            n,
            json,
        } => promote(api, &app(name)?, &to, n, json).await,
        ManageAction::Env { action, name, json } => {
            env(api, &app(name)?, action.unwrap_or(EnvAction::Ls), json).await
        }
        ManageAction::Vars { action, name, json } => {
            vars(
                api,
                dir,
                &app(name)?,
                action.unwrap_or(VarsAction::Ls),
                json,
            )
            .await
        }
        ManageAction::Backups { action, name, json } => {
            backups(api, &app(name)?, action.unwrap_or(BackupsAction::Ls), json).await
        }
        ManageAction::Open {
            app: name,
            environment,
            json,
        } => open(api, &app(name)?, environment.as_deref(), json).await,
    }
}

// ---- projects and deploys -----------------------------------------------------------------

async fn list_projects(api: &mut Api, json: bool) -> Result<String, BlokError> {
    let list = api.get("/v1/projects", "list the projects").await?;
    Ok(render(json, &list, || {
        let rows = items(&list, "projects").iter().map(|p| {
            vec![
                text(p, "name"),
                text(p, "status"),
                text(p, "plan"),
                p["last_deploy"]["n"]
                    .as_u64()
                    .map_or_else(|| "-".to_owned(), |n| format!("#{n}")),
                text(p, "url"),
            ]
        });
        table(
            &["NAME", "STATUS", "PLAN", "DEPLOY", "URL"],
            rows,
            "No projects yet: blokctl cloud deploy",
        )
    }))
}

async fn deploys(
    api: &mut Api,
    app: &str,
    environment: Option<&str>,
    json: bool,
) -> Result<String, BlokError> {
    let id = project_id(api, app).await?;
    let query = environment
        .map(|e| format!("?environment={e}"))
        .unwrap_or_default();
    let list = api
        .get(
            &format!("/v1/projects/{id}/deploys{query}"),
            "list the deploys",
        )
        .await?;
    Ok(render(json, &list, || {
        let rows = items(&list, "deploys").iter().map(|d| {
            vec![
                format!("#{}", text(d, "n")),
                text(d, "status"),
                text(d, "kind"),
                text(d, "environment"),
                text(d, "sha").chars().take(7).collect(),
                text(d, "created_at"),
                first_line(&text(d, "message")),
            ]
        });
        let head = ["N", "STATUS", "KIND", "ENV", "SHA", "CREATED", "MESSAGE"];
        table(&head, rows, &format!("{app} has no deploys yet."))
    }))
}

async fn rollback(api: &mut Api, app: &str, n: u64, json: bool) -> Result<String, BlokError> {
    let id = project_id(api, app).await?;
    let done = api
        .post(
            &format!("/v1/projects/{id}/rollback"),
            &json!({ "deploy_n": n }),
            "roll back",
        )
        .await?;
    Ok(render(json, &done, || {
        format!(
            "Rolling {app} back to deploy #{n} (deploy #{} queued).\nFollow it: blokctl cloud deploys {app}\n",
            text(&done, "n")
        )
    }))
}

async fn promote(
    api: &mut Api,
    app: &str,
    to: &str,
    n: Option<u64>,
    json: bool,
) -> Result<String, BlokError> {
    let id = project_id(api, app).await?;
    let mut body = json!({ "to": to });
    if let Some(n) = n {
        body["deploy_n"] = json!(n);
    }
    let done = api
        .post(&format!("/v1/projects/{id}/promote"), &body, "promote")
        .await?;
    Ok(render(json, &done, || {
        format!(
            "Promoting {app} from {} to {to}: deploy #{} queued in {to}.\n",
            text(&done, "from"),
            text(&done, "n")
        )
    }))
}

/// The project's id, or the one of its environment `name`.
async fn environment_id(
    api: &mut Api,
    app: &str,
    environment: Option<&str>,
) -> Result<String, BlokError> {
    let id = project_id(api, app).await?;
    let Some(name) = environment else {
        return Ok(id);
    };
    let list = api
        .get(
            &format!("/v1/projects/{id}/environments"),
            "list the environments",
        )
        .await?;
    items(&list, "environments")
        .iter()
        .find(|e| e["name"].as_str() == Some(name))
        .map(|e| text(e, "project_id"))
        .ok_or_else(|| cloud_error(format!("{app} has no {name} environment")))
}

async fn open(
    api: &mut Api,
    app: &str,
    environment: Option<&str>,
    json: bool,
) -> Result<String, BlokError> {
    let id = environment_id(api, app, environment).await?;
    let project = api
        .get(&format!("/v1/projects/{id}"), "read the project")
        .await?;
    let panel = format!("{}/projects/{id}", api.session.url);
    let view = json!({ "url": project["url"], "panel": panel });
    Ok(render(json, &view, || match project["url"].as_str() {
        Some(url) => format!("{url}\npanel: {panel}\n"),
        None => format!("{app} has no URL yet (deploy it first).\npanel: {panel}\n"),
    }))
}

// ---- environments -------------------------------------------------------------------------

async fn env(api: &mut Api, app: &str, action: EnvAction, json: bool) -> Result<String, BlokError> {
    let id = project_id(api, app).await?;
    let path = format!("/v1/projects/{id}/environments");
    match action {
        EnvAction::Ls => {
            let list = api.get(&path, "list the environments").await?;
            Ok(render(json, &list, || {
                let rows = items(&list, "environments").iter().map(|e| {
                    let cells = ["name", "branch", "plan", "status", "url"];
                    cells.iter().map(|k| text(e, k)).collect()
                });
                table(&["NAME", "BRANCH", "PLAN", "STATUS", "URL"], rows, "")
            }))
        }
        EnvAction::Add {
            env,
            branch,
            plan,
            copy_settings,
            no_deploy,
        } => {
            let mut body =
                json!({ "name": env, "copy_settings": copy_settings, "deploy": !no_deploy });
            if let Some(branch) = branch {
                body["branch"] = json!(branch);
            }
            if let Some(plan) = plan {
                body["plan"] = json!(plan.replace('-', "_"));
            }
            let made = api.post(&path, &body, "create the environment").await?;
            Ok(render(json, &made, || {
                format!("Created {env} for {app} (app {}).\n", text(&made, "app"))
            }))
        }
        EnvAction::Rm { env, yes } => remove_env(api, app, &path, &env, yes, json).await,
    }
}

async fn remove_env(
    api: &mut Api,
    app: &str,
    path: &str,
    env: &str,
    yes: bool,
    json: bool,
) -> Result<String, BlokError> {
    if !yes {
        return Err(cloud_error(format!(
            "deleting {env} removes its app, domains and database"
        ))
        .with_remediation(format!(
            "confirm with: blokctl cloud env rm {env} --yes --name {app}"
        )));
    }
    let done = api
        .delete_with(
            &format!("{path}/{env}"),
            &json!({ "confirm_name": env }),
            "delete the environment",
        )
        .await?;
    Ok(render(json, &done, || {
        format!("Deleted {env} from {app}.\n")
    }))
}

// ---- variables ----------------------------------------------------------------------------

async fn vars(
    api: &mut Api,
    dir: &Path,
    app: &str,
    action: VarsAction,
    json: bool,
) -> Result<String, BlokError> {
    if let VarsAction::Pull { environment, file } = action {
        let id = environment_id(api, app, environment.as_deref()).await?;
        return pull(api, dir, &id, &file, json).await;
    }
    let id = project_id(api, app).await?;
    match action {
        VarsAction::Pull { .. } | VarsAction::Ls => {
            let settings = api
                .get(&format!("/v1/projects/{id}/settings"), "read the settings")
                .await?;
            Ok(render(json, &settings, || describe_vars(&settings)))
        }
        VarsAction::Set {
            pairs,
            secret,
            public,
            apply,
        } => {
            let kind = if secret {
                "secret"
            } else if public {
                "public"
            } else {
                "variable"
            };
            let env = set_entries(api, &pairs, kind).await?;
            stage(api, app, &id, &env, apply, json).await
        }
        VarsAction::Unset { keys, apply } => {
            let env: Vec<Value> = keys
                .iter()
                .map(|k| json!({ "key": k, "remove": true }))
                .collect();
            stage(api, app, &id, &env, apply, json).await
        }
    }
}

/// Writes what the next deploy would run with into `file`, secrets left out and named.
async fn pull(
    api: &mut Api,
    dir: &Path,
    id: &str,
    file: &Path,
    json: bool,
) -> Result<String, BlokError> {
    let settings = api
        .get(&format!("/v1/projects/{id}/settings"), "read the settings")
        .await?;
    let mut all: BTreeMap<String, &Value> = BTreeMap::new();
    let staged = items(&settings["pending"], "env");
    for e in items(&settings, "env").iter().chain(staged) {
        if e["remove"] == true {
            all.remove(&text(e, "key"));
        } else {
            all.insert(text(e, "key"), e);
        }
    }
    let (secrets, plain): (Vec<_>, Vec<_>) = all.iter().partition(|(_, e)| e["kind"] == "secret");
    let secrets: Vec<&String> = secrets.into_iter().map(|(k, _)| k).collect();
    let values: BTreeMap<String, String> = plain
        .into_iter()
        .map(|(k, e)| {
            (
                k.clone(),
                e["value"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    super::local_env::write(dir, file, &values)?;
    let done =
        json!({ "file": file, "written": values.keys().collect::<Vec<_>>(), "secrets": secrets });
    Ok(render(json, &done, || {
        describe_pull(dir, file, &values, &secrets)
    }))
}

fn describe_pull(
    dir: &Path,
    file: &Path,
    values: &BTreeMap<String, String>,
    secrets: &[&String],
) -> String {
    let mut out = format!(
        "Wrote {} variable(s) to {}.\n",
        values.len(),
        file.display()
    );
    if !secrets.is_empty() {
        let names: Vec<&str> = secrets.iter().map(|s| s.as_str()).collect();
        let _ = writeln!(
            out,
            "Secrets are not downloaded: {}. Give them a value of your own if the app needs one here.",
            names.join(", ")
        );
    }
    if let Ok(project) = crate::project::BlokProjectConfig::load(dir) {
        let read = project.workflow_env(values.clone());
        let unread: Vec<&str> = values
            .keys()
            .filter(|k| !read.contains_key(*k))
            .map(String::as_str)
            .collect();
        if !unread.is_empty() {
            let _ = writeln!(
                out,
                "Workflows cannot read these until blok.json \"env\" lists them: {}.",
                unread.join(", ")
            );
        }
    }
    out
}

/// `KEY=VALUE` pairs as the panel stages them; a secret's value sealed for its CLI key.
async fn set_entries(api: &mut Api, pairs: &[String], kind: &str) -> Result<Vec<Value>, BlokError> {
    let key = if kind == "secret" {
        Some(api.get("/v1/keys/cli", "read the panel's key").await?)
    } else {
        None
    };
    let mut env = Vec::new();
    for pair in pairs {
        let (name, value) = pair
            .split_once('=')
            .filter(|(k, _)| !k.is_empty())
            .ok_or_else(|| cloud_error(format!("{pair}: expected KEY=VALUE")))?;
        let value = match &key {
            Some(k) => seal_e2(value, k["kid"].as_str().unwrap_or_default(), &k["jwk"])?,
            None => value.to_owned(),
        };
        env.push(json!({ "key": name, "kind": kind, "value": value }));
    }
    Ok(env)
}

/// Stages the change; with `apply`, redeploys with every staged change.
async fn stage(
    api: &mut Api,
    app: &str,
    id: &str,
    env: &[Value],
    apply: bool,
    json: bool,
) -> Result<String, BlokError> {
    let staged = api
        .patch(
            &format!("/v1/projects/{id}/pending"),
            &json!({ "env": env }),
            "stage the variables",
        )
        .await?;
    if !apply {
        return Ok(render(json, &staged, || {
            format!(
                "Staged {} change(s) for {app}; they apply on its next deploy.\nApply now: blokctl cloud vars set .. --apply (or redeploy)\n",
                env.len()
            )
        }));
    }
    let deploy = api
        .post(
            &format!("/v1/projects/{id}/deploys"),
            &json!({ "apply_pending": true }),
            "redeploy",
        )
        .await?;
    let both = json!({ "settings": staged, "deploy": deploy });
    Ok(render(json, &both, || {
        format!(
            "Staged {} change(s) for {app}; deploy #{} applies them.\n",
            env.len(),
            text(&deploy, "n")
        )
    }))
}

fn describe_vars(settings: &Value) -> String {
    let row = |e: &Value| {
        let value = if e["kind"] == "secret" {
            "(secret)".to_owned()
        } else {
            text(e, "value")
        };
        let key = text(e, "key");
        if e["remove"] == true {
            return vec![key, "-".to_owned(), "(removed)".to_owned()];
        }
        vec![key, text(e, "kind"), value]
    };
    let live = items(settings, "env");
    let mut out = table(
        &["KEY", "KIND", "VALUE"],
        live.iter().map(row),
        "No variables.",
    );
    let staged = items(&settings["pending"], "env");
    if !staged.is_empty() {
        out.push_str("\nStaged (applied on the next deploy):\n");
        out.push_str(&table(
            &["KEY", "KIND", "VALUE"],
            staged.iter().map(row),
            "",
        ));
    }
    out
}

// ---- backups ------------------------------------------------------------------------------

async fn backups(
    api: &mut Api,
    app: &str,
    action: BackupsAction,
    json: bool,
) -> Result<String, BlokError> {
    let id = project_id(api, app).await?;
    let base = format!("/v1/projects/{id}");
    let (path, what) = match &action {
        BackupsAction::Ls => {
            let list = api
                .get(&format!("{base}/backups"), "list the backups")
                .await?;
            return Ok(render(json, &list, || describe_backups(&list)));
        }
        BackupsAction::Create => (format!("{base}/backups"), "back up"),
        BackupsAction::Restore { backup } => {
            (format!("{base}/backups/{backup}/restore"), "restore")
        }
        BackupsAction::Switch { restore } => {
            (format!("{base}/restores/{restore}/switch"), "switch")
        }
    };
    let done = api.post(&path, &json!({}), what).await?;
    Ok(render(json, &done, || match action {
        BackupsAction::Switch { .. } => format!(
            "Switching {app} to the restored database: deploy #{} queued.\n",
            text(&done, "n")
        ),
        BackupsAction::Restore { .. } => format!(
            "Restoring into {} (restore {}). Once it is done: blokctl cloud backups switch {} --name {app}\n",
            text(&done, "db_name"),
            text(&done, "id"),
            text(&done, "id")
        ),
        _ => format!(
            "Backing up {app}: backup {} {}.\n",
            text(&done, "id"),
            text(&done, "status")
        ),
    }))
}

fn describe_backups(list: &Value) -> String {
    let rows = items(list, "backups").iter().map(|b| {
        let size = b["size_bytes"]
            .as_u64()
            .map_or_else(|| "-".to_owned(), |s| format!("{} KiB", s / 1024));
        let cells = [text(b, "id"), text(b, "kind"), text(b, "status"), size];
        cells.into_iter().chain([text(b, "created_at")]).collect()
    });
    let mut out = table(
        &["ID", "KIND", "STATUS", "SIZE", "CREATED"],
        rows,
        "No backups yet: blokctl cloud backups create",
    );
    let restores = items(list, "restores");
    if !restores.is_empty() {
        out.push_str("\nRestores:\n");
        let rows = restores.iter().map(|r| {
            ["id", "backup_id", "status", "db_name", "switched_at"]
                .iter()
                .map(|k| text(r, k))
                .collect()
        });
        out.push_str(&table(
            &["ID", "BACKUP", "STATUS", "DATABASE", "SWITCHED"],
            rows,
            "",
        ));
    }
    out
}

// ---- output -------------------------------------------------------------------------------

/// The panel's JSON with `--json`, else the text.
fn render(json: bool, value: &Value, text: impl FnOnce() -> String) -> String {
    if json {
        return format!(
            "{}\n",
            serde_json::to_string_pretty(value).unwrap_or_default()
        );
    }
    text()
}

fn items<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map_or(&[][..], Vec::as_slice)
}

/// A field as text: strings as they are, numbers and booleans printed, `-` when absent.
fn text(v: &Value, key: &str) -> String {
    match &v[key] {
        Value::String(s) if !s.is_empty() => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => "-".to_owned(),
    }
}

fn first_line(message: &str) -> String {
    let line = message.lines().next().unwrap_or_default();
    if line.chars().count() > 60 {
        return format!("{}...", line.chars().take(57).collect::<String>());
    }
    line.to_owned()
}

/// Left-aligned columns under a header; `empty` (if any) when there is no row.
fn table(head: &[&str], rows: impl Iterator<Item = Vec<String>>, empty: &str) -> String {
    let rows: Vec<Vec<String>> = rows.collect();
    if rows.is_empty() {
        return if empty.is_empty() {
            String::new()
        } else {
            format!("{empty}\n")
        };
    }
    let mut widths: Vec<usize> = head.iter().map(|h| h.len()).collect();
    for row in &rows {
        for (i, cell) in row.iter().enumerate().take(widths.len()) {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let mut out = String::new();
    let head: Vec<String> = head.iter().map(|h| (*h).to_owned()).collect();
    for row in std::iter::once(&head).chain(rows.iter()) {
        let mut line = String::new();
        for (cell, width) in row.iter().zip(&widths) {
            let _ = write!(line, "{cell:<width$}  ");
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[cfg(test)]
#[path = "cloud_manage_tests.rs"]
mod tests;
