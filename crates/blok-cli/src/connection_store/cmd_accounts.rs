//! `blokctl connection connect|disconnect|status|rekey`: the accounts of blok.json from the
//! terminal (BLOK-414). `connect` opens the provider's page and waits here for the person to
//! come back: to a page of its own, to a running `blokctl dev`, or to the published app
//! (`--url`), whichever answers the callback; the outcome is read from the shared database.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::SqlGateway;
use blok_server::oauth_callback;
use blok_store_sql::SqlStore;
use serde_json::Value;

use super::accounts::config::AccountGrant;
use super::accounts::{AccountConfig, Accounts, Begun, from_catalog};
use super::{Connections, cmd};
use crate::project::{BlokProjectConfig, load_project_units};

/// How long the terminal waits for the person, a little more than the sign-in lasts.
const PATIENCE: Duration = Duration::from_secs(10 * 60 + 5);

/// `connection connect`'s options.
#[derive(Debug, Default)]
pub struct ConnectOptions {
    /// Catalog connectors the account is for; they write its entry in blok.json.
    pub connectors: Vec<String>,
    /// The connection with the OAuth client.
    pub client: Option<String>,
    pub grant: Option<String>,
    /// The published app's address, when it is the one that gets the person back.
    pub url: Option<String>,
    /// The port of `blokctl dev`, or of the page `connect` serves itself.
    pub port: u16,
    pub catalog: Option<String>,
    pub db: Option<String>,
    pub by: Option<String>,
    pub no_open: bool,
    /// Writes the account in blok.json and leaves the sign-in for later.
    pub no_sign_in: bool,
}

struct Open {
    connections: Arc<Connections>,
    sql: SqlStore,
}

fn problem(message: String) -> BlokError {
    BlokError::new(
        "account_refused",
        message,
        "cli.conn",
        ErrorCategory::Configuration,
    )
}

async fn open(
    dir: &Path,
    project: &BlokProjectConfig,
    db: Option<&str>,
) -> Result<Open, BlokError> {
    let (sql, _) = crate::commands::migrate::open(dir, db).await?;
    let gateway: Arc<dyn SqlGateway> = Arc::new(sql.clone());
    let dev = cmd::on_dev_database(db);
    let made = crate::commands::workflow::project_connections(
        dir,
        project,
        None,
        Some(gateway),
        dev,
        false,
    );
    match made.await {
        Ok(connections) => Ok(Open { connections, sql }),
        Err(err) => {
            sql.close().await;
            Err(err)
        }
    }
}

fn accounts_of(connections: &Connections) -> Result<&Arc<Accounts>, BlokError> {
    connections.accounts.as_ref().ok_or_else(|| {
        problem("blok.json has no accounts (\"connections\": { \"accounts\": { .. } }).".into())
    })
}

/// The Nodes the project's workflows use, and the ones it has.
fn nodes_used(dir: &Path) -> Result<(BTreeSet<String>, BTreeSet<String>), BlokError> {
    let loaded = load_project_units(dir)?;
    let mut used = BTreeSet::new();
    for (_, workflow) in &loaded.workflows {
        crate::commands::query_types::visit(&workflow.steps, &mut |step| {
            used.insert(step.node.clone());
        });
    }
    Ok((used, loaded.contracts.into_keys().collect()))
}

/// Writes the account `name` for the connectors asked for in blok.json.
fn declare(
    dir: &Path,
    project: &mut BlokProjectConfig,
    name: &str,
    options: &ConnectOptions,
) -> Result<AccountConfig, BlokError> {
    let catalog = crate::commands::catalog::Catalog::open(options.catalog.as_deref(), None)?;
    let (used, has) = nodes_used(dir)?;
    let before = project.connections.accounts.get(name).cloned();
    let mut joined: Option<AccountConfig> = None;
    for connector in &options.connectors {
        let about = catalog.connector(connector)?;
        let nodes = from_catalog::nodes_of(&about);
        // The scopes of what the workflows use; before there are any, of what the app has.
        let known = [&used, &has]
            .into_iter()
            .find(|known| nodes.iter().any(|node| known.contains(*node)));
        let client = options
            .client
            .clone()
            .or_else(|| before.as_ref().map(|b| b.client.clone()))
            .unwrap_or_else(|| from_catalog::client_name(&about));
        let one = from_catalog::account(&about, &client, &|node| {
            known.is_none_or(|known| known.contains(node))
        })?;
        joined = Some(match joined {
            Some(so_far) => from_catalog::join(so_far, one)?,
            None => one,
        });
    }
    let mut account = joined.ok_or_else(|| problem("no connector was named".into()))?;
    if let Some(grant) = &options.grant {
        account.grant = serde_json::from_value(Value::String(grant.clone())).map_err(|_| {
            problem("--grant is authorization_code, client_credentials or jwt_bearer.".into())
        })?;
    }
    if account.grant != AccountGrant::AuthorizationCode {
        account.authorize_url = None;
        account.authorize_params.clear();
    }
    project
        .connections
        .accounts
        .insert(name.to_owned(), account.clone());
    project.save(dir)?;
    Ok(account)
}

/// `blokctl connection connect <name>`.
pub async fn cmd_connect(
    dir: &Path,
    name: &str,
    options: &ConnectOptions,
) -> Result<String, BlokError> {
    let mut project = BlokProjectConfig::load(dir)?;
    let mut out = String::new();
    if !options.connectors.is_empty() {
        let account = declare(dir, &mut project, name, options)?;
        let _ = writeln!(
            out,
            "blok.json: account \"{name}\", client connection \"{}\", scopes: {}",
            account.client,
            account.scope()
        );
    }
    if options.no_sign_in {
        return Ok(out);
    }
    if !project.connections.accounts.contains_key(name) {
        return Err(problem(format!(
            "blok.json has no account \"{name}\". Name a catalog connector, `blokctl connection connect {name} --connector <connector>`, or write it under \"connections\".\"accounts\"."
        )));
    }
    let open = open(dir, &project, options.db.as_deref()).await?;
    let result = connect(name, options, &open.connections).await;
    open.sql.close().await;
    result?;
    let _ = writeln!(out, "Account \"{name}\" is connected.");
    Ok(out)
}

async fn connect(
    name: &str,
    options: &ConnectOptions,
    connections: &Arc<Connections>,
) -> Result<(), BlokError> {
    let accounts = accounts_of(connections)?;
    let actor = cmd::actor(options.by.as_deref());
    let origin = options
        .url
        .clone()
        .unwrap_or_else(|| format!("http://localhost:{}", options.port));
    let Begun::Open { url, ticket } = accounts.begin(name, &origin, &actor, None).await? else {
        return Ok(());
    };
    let page = match options.url {
        Some(_) => None,
        None => serve_page(options.port, connections).await?,
    };
    eprintln!(
        "Register this address at the provider, if it is not there yet:\n  {}{}",
        accounts.callback_origin(name, &origin)?,
        oauth_callback::CALLBACK_PATH
    );
    eprintln!("Sign in here to connect \"{name}\":\n  {url}");
    if !options.no_open {
        crate::commands::cloud_api::open_browser(&url);
    }
    let outcome = wait(accounts, &ticket).await;
    if let Some(page) = page {
        // The browser is still reading the page that says how it went.
        tokio::time::sleep(Duration::from_millis(500)).await;
        page.abort();
    }
    outcome
}

async fn wait(accounts: &Accounts, ticket: &str) -> Result<(), BlokError> {
    let started = Instant::now();
    while started.elapsed() < PATIENCE {
        if let Some(outcome) = accounts.outcome(ticket).await? {
            return outcome.map_err(problem);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(problem(
        "Nobody signed in within ten minutes. Run the command again.".into(),
    ))
}

/// The callback's page on `port` while this command waits; `None` when a `blokctl dev` of this
/// project already answers there.
async fn serve_page(
    port: u16,
    connections: &Arc<Connections>,
) -> Result<Option<tokio::task::JoinHandle<()>>, BlokError> {
    match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
        Ok(listener) => {
            let app = oauth_callback::router(Arc::clone(connections) as _);
            Ok(Some(tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            })))
        }
        Err(_) if answers(port).await => Ok(None),
        Err(err) => Err(problem(format!(
            "Port {port} is taken ({err}) and what runs there does not answer sign-ins. If it is this project's `blokctl dev`, start it again so it reads the account in blok.json; else choose another with --port (and register that address at the provider)."
        ))),
    }
}

/// Whether BLOK's callback answers on `port`: with no `state`, it refuses with 400.
async fn answers(port: u16) -> bool {
    let url = format!("http://localhost:{port}{}", oauth_callback::CALLBACK_PATH);
    let asked = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .no_proxy()
        .build()
        .map(|http| http.get(url).send());
    match asked {
        Ok(sent) => sent.await.is_ok_and(|answer| {
            answer.status().as_u16() == 400
                && answer.headers().contains_key("content-security-policy")
        }),
        Err(_) => false,
    }
}

/// `blokctl connection disconnect <name>`.
pub async fn cmd_disconnect(
    dir: &Path,
    name: &str,
    db: Option<&str>,
    by: Option<&str>,
) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(dir)?;
    let open = open(dir, &project, db).await?;
    let result = async {
        let accounts = accounts_of(&open.connections)?;
        accounts.disconnect(name, &cmd::actor(by)).await
    }
    .await;
    open.sql.close().await;
    result?;
    Ok(format!(
        "Account \"{name}\" is disconnected and its tokens are wiped. The provider still lists the app until somebody removes it there.\n"
    ))
}

/// `blokctl connection status [--json]`: every connection, its state, never a value.
pub async fn cmd_status(dir: &Path, json: bool, db: Option<&str>) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(dir)?;
    let open = open(dir, &project, db).await?;
    let rows = open.connections.list().await;
    open.sql.close().await;
    let rows = rows?;
    if json {
        let text = serde_json::to_string_pretty(&rows)
            .map_err(|e| BlokError::unexpected(e.to_string(), "cli.conn"))?;
        return Ok(format!("{text}\n"));
    }
    if rows.is_empty() {
        return Ok("The project has no connections.\n".to_owned());
    }
    let mut out = String::new();
    for row in &rows {
        let _ = writeln!(out, "{}", line(row));
    }
    Ok(out)
}

fn line(row: &Value) -> String {
    let text = |key: &str| row[key].as_str().unwrap_or_default().to_owned();
    let mut line = format!(
        "{:<24} {:<14} {}",
        text("name"),
        text("state"),
        text("kind")
    );
    if let Some(account) = row["account"].as_str() {
        let _ = write!(line, "  {account}");
    }
    if let Some(ends) = row["expiresAtMs"].as_i64() {
        let _ = write!(line, "  token ends {}", moment(ends));
    }
    if let Some(before) = row["reconnectBeforeAtMs"].as_i64() {
        let _ = write!(line, "  sign in again before {}", moment(before));
    }
    if let Some(why) = row["error"].as_str() {
        let _ = write!(line, "  {why}");
    }
    let missing: Vec<&str> = row["missingScopes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !missing.is_empty() {
        let _ = write!(line, "  not given: {}", missing.join(" "));
    }
    line
}

fn moment(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map_or_else(
        || ms.to_string(),
        |at| at.format("%Y-%m-%d %H:%M UTC").to_string(),
    )
}

/// `blokctl connection rekey`: seals again, under `BLOK_SECRETS_KEY`, what a key in
/// `BLOK_SECRETS_PREVIOUS_KEYS` sealed.
pub async fn cmd_rekey(
    dir: &Path,
    db: Option<&str>,
    by: Option<&str>,
) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(dir)?;
    let open = open(dir, &project, db).await?;
    let result = async {
        let mut moved = Vec::new();
        if let Some(store) = &open.connections.db {
            moved.extend(store.rekey(&cmd::actor(by)).await?);
        }
        if let Some(accounts) = &open.connections.accounts {
            moved.extend(accounts.rekey().await?);
        }
        Ok::<_, BlokError>(moved)
    }
    .await;
    open.sql.close().await;
    let moved = result?;
    Ok(if moved.is_empty() {
        "Everything is sealed under the current key already.\n".to_owned()
    } else {
        format!(
            "Sealed again under the current key: {}. Once every replica runs with it, take the old key out of BLOK_SECRETS_PREVIOUS_KEYS.\n",
            moved.join(", ")
        )
    })
}
