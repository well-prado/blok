//! Connected accounts (BLOK-414, ADR 0074): a connection whose access token BLOK gets by OAuth
//! 2.0 and renews before it ends. A Node reads `ctx.connections.<name>.accessToken` as before and
//! never sees the refresh token.
//!
//! The first token comes from a person's sign-in ([`Accounts::begin`], then
//! [`Accounts::callback`]) or from the app's own credentials. A step that needs a token near its
//! end renews it first; one process renews at a time (a lease in the row), since many providers
//! end a refresh token at its first use. A withdrawn consent leaves the account
//! `needs_reconnect`: no request goes out for it again until somebody connects it.

pub(crate) mod config;
pub(crate) mod from_catalog;
mod provider;
mod sign_in;
mod store;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64_URL;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{SecretReader, SecretStore, SqlGateway};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};

pub(crate) use config::AccountConfig;
use provider::{Fields, Grant, TokenClient, TokenError};
use store::{AccountRows, Login, Outcome, Row, Tokens, Trouble, lost_race};

use blok_server::oauth_callback::CALLBACK_PATH;
use blok_server::studio_api::v1::connections::Choosing;

use super::db::{DbStore, now_ms};
use super::{Gates, epoch_of, seal::sha256_hex};

/// How long a sign-in may take.
const LOGIN_MS: i64 = 10 * 60 * 1_000;
/// How long a process may take to renew before another tries: more than a token request takes.
const LEASE_MS: i64 = 45_000;
/// How long before its end a token is renewed, at most.
const EARLY_MS: i64 = 5 * 60 * 1_000;
/// A token this near its end is given to nobody.
const LAST_MS: i64 = 10_000;
/// A service refusing a token younger than this says nothing about the token.
const YOUNG_MS: i64 = 60_000;
/// How long two versions of the app with different settings leave each other's token alone.
const SETTLE_MS: i64 = 5 * 60 * 1_000;
/// A renewable account nobody uses is renewed this often: an unused refresh token ends too.
const IDLE_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

/// How long before its end an account only a person can renew is `expiring`.
const SOON_MS: i64 = 7 * 24 * 60 * 60 * 1_000;

struct Cached {
    fields: Fields,
    renew_at_ms: i64,
    at: Instant,
    epoch: (u64, u64),
}

/// The accounts of blok.json, in front of the connection store the project chose.
pub(crate) struct Accounts {
    configs: BTreeMap<String, AccountConfig>,
    rows: AccountRows,
    inner: Arc<dyn SecretStore>,
    http: TokenClient,
    max_age: Duration,
    cache: Mutex<HashMap<String, Cached>>,
    gates: Gates,
}

impl std::fmt::Debug for Accounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Accounts")
            .field("names", &self.configs.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// What starting to connect an account gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Begun {
    /// The app's own credentials were enough.
    Connected,
    /// Somebody must open `url` and consent; `ticket` tells how it ended.
    Open { url: String, ticket: String },
}

/// How a sign-in ended, for the page the person sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Returned {
    pub name: Option<String>,
    pub result: Result<(), String>,
    pub return_to: Option<String>,
    /// What the person must still pick before it ends.
    pub choose: Option<Choosing>,
}

fn setup(code: &str, message: String) -> BlokError {
    BlokError::new(
        code,
        message,
        blok_domain::CONNECTIONS_NODE,
        ErrorCategory::Configuration,
    )
    .with_retryable(false)
}

fn not_connected(name: &str) -> BlokError {
    setup(
        "account_not_connected",
        format!("Account \"{name}\" is not connected. Run: blokctl connection connect {name}"),
    )
}

fn needs_reconnect(name: &str, trouble: Option<&Trouble>) -> BlokError {
    let why = trouble.map_or_else(String::new, |t| format!(" ({})", t.why));
    setup(
        "account_needs_reconnect",
        format!(
            "Account \"{name}\" must be connected again{why}. Run: blokctl connection connect {name}"
        ),
    )
}

/// The error of an account that could not be renewed: worth another try only after an outage.
fn not_renewed(name: &str, trouble: &Trouble, wait_ms: i64) -> BlokError {
    let message = format!(
        "The token of account \"{name}\" was not renewed: {}",
        trouble.why
    );
    if !trouble.passes {
        return setup("account_refused", message);
    }
    BlokError::new(
        "account_unavailable",
        message,
        blok_domain::CONNECTIONS_NODE,
        ErrorCategory::Dependency,
    )
    .with_retryable(true)
    .with_retry_after_ms(u64::try_from(wait_ms).unwrap_or_default())
}

fn random() -> Result<String, BlokError> {
    let mut bytes = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| setup("secrets_key", "No randomness for a sign-in.".into()))?;
    Ok(B64_URL.encode(bytes))
}

/// When a token is renewed: five minutes before its end, or a quarter of a shorter life. One that
/// renews itself is worth nothing once it ended, so it has half its life to be renewed in.
fn renew_at(row: &Row, config: &AccountConfig) -> i64 {
    if row.expires_at_ms == 0 {
        return i64::MAX;
    }
    let life = row.expires_at_ms.saturating_sub(row.refreshed_at_ms).max(0);
    let early = if config.renew.is_some() {
        life / 2
    } else {
        EARLY_MS.min(life / 4)
    };
    row.expires_at_ms.saturating_sub(early)
}

/// How long to wait after the `failures`th failure in a row.
fn wait_after(failures: i64, passes: bool, asked: Option<u64>) -> i64 {
    let (first, most) = if passes {
        (5_000, 5 * 60 * 1_000)
    } else {
        (60_000, 60 * 60 * 1_000)
    };
    let own = (first << failures.clamp(0, 10)).min(most);
    asked
        .and_then(|ms| i64::try_from(ms).ok())
        .map_or(own, |ms| ms.max(own))
}

impl Accounts {
    pub(crate) fn new(
        configs: BTreeMap<String, AccountConfig>,
        db: Arc<DbStore>,
        inner: Arc<dyn SecretStore>,
        max_age: Duration,
    ) -> Result<Self, BlokError> {
        let http = TokenClient::new().map_err(|e| setup("account_refused", e))?;
        Ok(Self {
            configs,
            rows: AccountRows::new(db),
            inner,
            http,
            max_age,
            cache: Mutex::new(HashMap::new()),
            gates: Gates::default(),
        })
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.configs.contains_key(name)
    }

    pub(crate) fn db(&self) -> &Arc<DbStore> {
        self.rows.db()
    }

    fn config(&self, name: &str) -> Result<&AccountConfig, BlokError> {
        self.configs.get(name).ok_or_else(|| {
            setup(
                "not_found",
                format!("blok.json has no account \"{name}\" (connections.accounts)."),
            )
        })
    }

    /// Where the provider of `name` sends a person back to, for the app at `origin`.
    pub(crate) fn callback_origin(&self, name: &str, origin: &str) -> Result<String, BlokError> {
        Ok(self.config(name)?.callback_origin(origin))
    }

    async fn client(&self, name: &str, config: &AccountConfig) -> Result<Fields, BlokError> {
        let reader = SecretReader {
            node: format!("account:{name}"),
            ..SecretReader::default()
        };
        let mut client = self
            .inner
            .resolve_for_step(&config.client, &reader)
            .await?
            .ok_or_else(|| {
                setup(
                    "missing_connection",
                    format!(
                        "Account \"{name}\" needs connection \"{0}\" with the OAuth client's clientId and clientSecret. Run: blokctl connection add oauth-client --name {0} --field clientId=.. --field clientSecret=..",
                        config.client
                    ),
                )
            })?;
        // Fields of the account's own (a tenant, a shop) may fill the provider's addresses.
        if let Some(own) = self.inner.resolve_for_step(name, &reader).await? {
            for (key, value) in own {
                client.entry(key).or_insert(value);
            }
        }
        Ok(client)
    }

    fn settings(name: &str, config: &AccountConfig) -> String {
        sha256_hex(&format!("{name}\n{}", json!(config)))
    }

    /// Whether `row`'s token must be renewed before a step takes it.
    fn is_due(row: &Row, config: &AccountConfig, now: i64) -> bool {
        let can = config.is_machine() || row.renewable;
        // A token that renews itself keeps what it was given: only a sign-in changes it.
        let changed = config.renew.is_none()
            && row.settings != Self::settings(&row.name, config)
            && row.refreshed_at_ms + SETTLE_MS < now;
        row.state == "new"
            || now >= renew_at(row, config)
            || (can && (changed || row.refused_at_ms > 0))
    }

    /// The account's fields for a step, renewed when due.
    async fn token(&self, name: &str, reader: &SecretReader) -> Result<Fields, BlokError> {
        if let Some(fields) = self.cached(name) {
            return Ok(fields);
        }
        // One step of this process asks; the others wait here and find its answer.
        let gate = self.gates.of(name);
        let _held = gate.lock().await;
        if let Some(fields) = self.cached(name) {
            return Ok(fields);
        }
        let epoch = epoch_of(name);
        let (row, mut fields) = self.current(name).await?;
        if let Some(own) = self.inner.resolve_for_step(name, reader).await? {
            for (key, value) in own {
                fields.entry(key).or_insert(value);
            }
        }
        let config = self.config(name)?;
        for (key, value) in &config.values {
            fields.entry(key.clone()).or_insert_with(|| value.clone());
        }
        self.rows
            .db()
            .log_read(name, row.generation, reader, "account")
            .await?;
        if let Ok(mut cache) = self.cache.lock() {
            let entry = Cached {
                fields: fields.clone(),
                renew_at_ms: renew_at(&row, config),
                at: Instant::now(),
                epoch,
            };
            cache.insert(name.to_owned(), entry);
        }
        Ok(fields)
    }

    fn cached(&self, name: &str) -> Option<Fields> {
        let cache = self.cache.lock().ok()?;
        let entry = cache.get(name)?;
        let fresh = entry.epoch == epoch_of(name)
            && entry.at.elapsed() < self.max_age
            && now_ms() < entry.renew_at_ms;
        fresh.then(|| entry.fields.clone())
    }

    /// The row and its fields with a token good for a step, renewing it here or waiting for the
    /// process that does.
    async fn current(&self, name: &str) -> Result<(Row, Fields), BlokError> {
        let config = self.config(name)?;
        let give_up = now_ms() + LEASE_MS + 5_000;
        loop {
            let now = now_ms();
            let Some(row) = self.rows.load(name).await? else {
                if !config.is_machine() {
                    return Err(not_connected(name));
                }
                self.rows.seed(name, now).await?;
                continue;
            };
            match row.state.as_str() {
                "needs_reconnect" => return Err(needs_reconnect(name, row.trouble.as_ref())),
                "disconnected" => return Err(not_connected(name)),
                "new" if !config.is_machine() => return Err(not_connected(name)),
                _ => {}
            }
            let tokens = self.rows.open(&row);
            if row.sealed.is_some() && tokens.is_none() {
                return Err(setup(
                    "secrets_key",
                    format!(
                        "The tokens of account \"{name}\" do not open with BLOK_SECRETS_KEY. Put the key they were sealed under in BLOK_SECRETS_PREVIOUS_KEYS, or connect the account again."
                    ),
                ));
            }
            let tokens = tokens.unwrap_or_default();
            if !Self::is_due(&row, config, now) {
                return Ok((row, tokens.fields));
            }
            if let Some(answer) = self.renew(&row, &tokens, config, now).await? {
                return Ok(answer);
            }
            if now_ms() > give_up {
                let trouble = Trouble {
                    why: "another process has been renewing it for too long".into(),
                    passes: true,
                };
                return Err(not_renewed(name, &trouble, 5_000));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// One attempt at a token that is due; `None`: look at the row again.
    async fn renew(
        &self,
        row: &Row,
        tokens: &Tokens,
        config: &AccountConfig,
        now: i64,
    ) -> Result<Option<(Row, Fields)>, BlokError> {
        // Near its end, or merely suspected, a token still serves while nobody can renew it.
        let usable = row.state == "connected"
            && (row.expires_at_ms == 0 || now + LAST_MS < row.expires_at_ms);
        let as_it_is = || usable.then(|| (row.clone(), tokens.fields.clone()));
        let ended = config.renew.is_some() && row.expires_at_ms > 0 && now >= row.expires_at_ms;
        if !config.is_machine() && (tokens.refresh.is_none() || ended) {
            if usable {
                return Ok(as_it_is());
            }
            let trouble = Trouble {
                why: if ended {
                    "its token ended before it was renewed"
                } else {
                    "its token ended and the provider gave none to renew it with"
                }
                .into(),
                passes: false,
            };
            self.rows.trouble(row, &trouble, 0, true, now).await?;
            return Err(needs_reconnect(&row.name, Some(&trouble)));
        }
        if now < row.next_try_ms {
            if usable {
                return Ok(as_it_is());
            }
            let trouble = row.trouble.clone().unwrap_or(Trouble {
                why: "the last try failed".into(),
                passes: true,
            });
            return Err(not_renewed(&row.name, &trouble, row.next_try_ms - now));
        }
        if !self.rows.claim(row, now, now + LEASE_MS).await? {
            return Ok(as_it_is());
        }
        match self.ask(row, tokens, config, now).await {
            Ok(grant) => {
                self.keep_renewed(row, &grant, config).await;
                Ok(Some((after(row, &grant), grant.fields)))
            }
            Err(error) => {
                let gone = matches!(error, TokenError::Gone(_)) && !config.is_machine();
                let told = self.failed(row, config, error).await?;
                match as_it_is().filter(|_| !gone) {
                    Some(answer) => Ok(Some(answer)),
                    None => Err(told),
                }
            }
        }
    }

    async fn ask(
        &self,
        row: &Row,
        tokens: &Tokens,
        config: &AccountConfig,
        now: i64,
    ) -> Result<Grant, TokenError> {
        let client = self.client(&row.name, config).await.map_err(|err| {
            if err.retryable {
                let wait_ms = err.retry_after_ms();
                TokenError::Later {
                    why: err.message,
                    wait_ms,
                }
            } else {
                TokenError::Refused(err.message)
            }
        })?;
        let asked = match &tokens.refresh {
            Some(refresh) if !config.is_machine() => match &config.renew {
                Some(trade) => self.http.trade(config, &client, trade, refresh).await,
                None => self.http.refresh(config, &client, refresh).await,
            },
            _ => self.http.machine(config, &client, now).await,
        };
        let (_, mut grant) = asked?;
        // What an answer leaves out stays: many send the refresh token, or the address of the
        // customer's own server, only the first time.
        for (key, value) in &tokens.fields {
            grant
                .fields
                .entry(key.clone())
                .or_insert_with(|| value.clone());
        }
        if config.is_machine() {
            grant.refresh_token = None;
        } else if grant.refresh_token.is_none() {
            grant.refresh_token.clone_from(&tokens.refresh);
        }
        if grant.scope.is_none() {
            grant.scope = Some(row.scopes.clone()).filter(|s| !s.is_empty());
        }
        if grant.refresh_expires_in.is_none() && row.refresh_expires_at_ms > now {
            grant.refresh_expires_in = Some((row.refresh_expires_at_ms - now) / 1_000);
        }
        Ok(grant)
    }

    /// Writes a renewed token, insisting while the lease holds: the refresh token before it may
    /// be worth nothing by now.
    async fn keep_renewed(&self, row: &Row, grant: &Grant, config: &AccountConfig) {
        let settings = Self::settings(&row.name, config);
        for wait_ms in [200, 500, 1_000, 2_000, 4_000, 8_000, 0] {
            match self.rows.keep(row, grant, &settings, now_ms(), None).await {
                Ok(()) => return,
                // Connected or disconnected by a person meanwhile: theirs stays.
                Err(err) if lost_race(&err) => return,
                Err(err) => eprintln!(
                    "blok: the renewed token of account \"{}\" is not saved yet: {}",
                    row.name, err.message
                ),
            }
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
        }
        eprintln!(
            "blok: the renewed token of account \"{}\" was lost: it may have to be connected again",
            row.name
        );
    }

    /// Records why a renewal failed, and gives the error a step without a usable token gets.
    async fn failed(
        &self,
        row: &Row,
        config: &AccountConfig,
        error: TokenError,
    ) -> Result<BlokError, BlokError> {
        let (why, passes, asked, gone) = match error {
            // A machine has nobody to sign in again: its grant is refused, not withdrawn.
            TokenError::Gone(why) => (why, false, None, !config.is_machine()),
            TokenError::Refused(why) => (why, false, None, false),
            TokenError::Later { why, wait_ms } => (why, true, wait_ms, false),
        };
        let now = now_ms();
        let wait = wait_after(row.failures, passes, asked);
        let trouble = Trouble { why, passes };
        self.rows
            .trouble(row, &trouble, now + wait, gone, now)
            .await?;
        eprintln!(
            "blok: account \"{}\" was not renewed: {}{}",
            row.name,
            trouble.why,
            if gone {
                "; it must be connected again"
            } else {
                ""
            }
        );
        Ok(if gone {
            needs_reconnect(&row.name, Some(&trouble))
        } else {
            not_renewed(&row.name, &trouble, wait)
        })
    }

    /// Starts connecting `name`: `origin` (`https://app.example.com`) is where the provider
    /// sends the person back to.
    pub(crate) async fn begin(
        &self,
        name: &str,
        origin: &str,
        actor: &str,
        return_to: Option<&str>,
    ) -> Result<Begun, BlokError> {
        let config = self.config(name)?;
        if let Some(why) = config.problems(name).first() {
            return Err(setup("invalid_input", why.clone()));
        }
        if config.is_machine() {
            self.connect_machine(name, config, actor).await?;
            return Ok(Begun::Connected);
        }
        let client = self.client(name, config).await?;
        let login = Login {
            verifier: random()?,
            redirect_uri: format!("{}{CALLBACK_PATH}", config.callback_origin(origin)),
            return_to: return_to.filter(|path| own_path(path)).map(str::to_owned),
            pending: None,
        };
        let state = random()?;
        let url = provider::authorize_url(
            config,
            &client,
            &login.redirect_uri,
            &state,
            &login.verifier,
        )
        .map_err(|why| setup("invalid_input", format!("Account \"{name}\": {why}")))?;
        let ticket = sha256_hex(&state);
        self.rows
            .start_login(name, &ticket, &login, actor, now_ms() + LOGIN_MS)
            .await?;
        Ok(Begun::Open { url, ticket })
    }

    async fn connect_machine(
        &self,
        name: &str,
        config: &AccountConfig,
        actor: &str,
    ) -> Result<(), BlokError> {
        let client = self.client(name, config).await?;
        let (_, mut grant) = self
            .http
            .machine(config, &client, now_ms())
            .await
            .map_err(|error| refused_sign_in(name, error))?;
        grant.refresh_token = None;
        self.write(name, &grant, config, actor).await
    }

    /// Writes what a sign-in gave over whatever the row holds.
    async fn write(
        &self,
        name: &str,
        grant: &Grant,
        config: &AccountConfig,
        actor: &str,
    ) -> Result<(), BlokError> {
        let settings = Self::settings(name, config);
        let mut last = None;
        for _ in 0..5 {
            let now = now_ms();
            self.rows.seed(name, now).await?;
            let row = self.rows.load(name).await?.unwrap_or_default();
            match self
                .rows
                .keep(&row, grant, &settings, now, Some(actor))
                .await
            {
                Ok(()) => return Ok(()),
                Err(err) if lost_race(&err) => last = Some(err),
                Err(err) => return Err(err),
            }
        }
        Err(last.unwrap_or_else(|| not_connected(name)))
    }

    /// The person is back from the provider with `query`.
    pub(crate) async fn callback(
        &self,
        query: &BTreeMap<String, String>,
    ) -> Result<Returned, BlokError> {
        let stale = || Returned {
            name: None,
            result: Err("This sign-in ended or was used already. Start it again.".into()),
            return_to: None,
            choose: None,
        };
        let Some(given) = query.get("state").filter(|s| s.len() <= 200) else {
            return Ok(stale());
        };
        let ticket = sha256_hex(given);
        let Some((name, actor, login)) = self.rows.take_login(&ticket, now_ms()).await? else {
            return Ok(stale());
        };
        let ended = self.sign_in(&name, &actor, &ticket, &login, query).await;
        let (result, choose) = match ended {
            Ok(choose) => (Ok(()), choose),
            Err(why) => (Err(why), None),
        };
        if choose.is_none() {
            let began = login.pending.as_ref().map(|pending| &pending.ticket);
            for ticket in began.into_iter().chain([&ticket]) {
                self.rows.end_login(ticket, &result).await?;
            }
        }
        Ok(Returned {
            name: Some(name),
            result,
            return_to: login.return_to,
            choose,
        })
    }

    pub(crate) async fn outcome(&self, ticket: &str) -> Result<Outcome, BlokError> {
        self.rows.login_outcome(ticket).await
    }

    pub(crate) async fn disconnect(&self, name: &str, actor: &str) -> Result<(), BlokError> {
        self.config(name)?;
        self.rows.disconnect(name, actor, now_ms()).await
    }

    pub(crate) async fn rekey(&self) -> Result<Vec<String>, BlokError> {
        self.rows.rekey().await
    }

    /// `serve --workers`, every hour: forgets old sign-ins, and renews the accounts nobody used
    /// for a week, so their refresh tokens do not end unused.
    pub(crate) async fn upkeep(&self) -> Result<(), BlokError> {
        let now = now_ms();
        self.rows.forget_logins(now - 24 * 60 * 60 * 1_000).await?;
        for (name, config) in &self.configs {
            let Some(row) = self.rows.load(name).await? else {
                continue;
            };
            let idle = row.state == "connected"
                && row.renewable
                && !config.is_machine()
                && row.refreshed_at_ms + IDLE_MS < now;
            if !idle {
                continue;
            }
            let tokens = self.rows.open(&row).unwrap_or_default();
            // What failed is in the row and the log.
            let _ = self.renew(&row, &tokens, config, now).await;
        }
        Ok(())
    }

    /// What a screen or a terminal may show of each account: no token, no secret.
    pub(crate) async fn status(&self) -> Result<Vec<Value>, BlokError> {
        status_of(&self.rows.db().sql, &self.configs).await
    }
}

/// How each account of `configs` is, from what the database says of it: no key is needed.
pub(crate) async fn status_of(
    sql: &Arc<dyn SqlGateway>,
    configs: &BTreeMap<String, AccountConfig>,
) -> Result<Vec<Value>, BlokError> {
    let now = now_ms();
    let mut out = Vec::new();
    for (name, config) in configs {
        let row = store::load(sql, name).await?;
        out.push(describe(name, config, row.as_ref(), now));
    }
    Ok(out)
}

/// The row as [`AccountRows::keep`] leaves it, for the step that renewed it.
fn after(row: &Row, grant: &Grant) -> Row {
    let now = now_ms();
    Row {
        state: "connected".into(),
        generation: row.generation + 1,
        expires_at_ms: grant.expires_in.map_or(0, |s| now + s * 1_000),
        refreshed_at_ms: now,
        refused_at_ms: 0,
        ..row.clone()
    }
}

fn refused_sign_in(name: &str, error: TokenError) -> BlokError {
    let (TokenError::Gone(why) | TokenError::Refused(why) | TokenError::Later { why, .. }) = error;
    setup(
        "account_refused",
        format!("Account \"{name}\" was not connected: {why}"),
    )
}

/// A path of this app, never another site (`//evil.example`, `/\evil.example`).
fn own_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
}

fn time(ms: i64) -> Value {
    if ms == 0 { Value::Null } else { json!(ms) }
}

/// What a screen says of an account in one word:
/// - `not_connected`: nobody connected it, or somebody disconnected it;
/// - `ok`;
/// - `expiring`: it ends within a week and only a person can renew it;
/// - `expired`: it ended, and only a person can renew it;
/// - `failing`: the last renewal failed; BLOK tries again;
/// - `reconnect`: the consent was withdrawn, or a service refuses a token BLOK cannot renew.
fn state_of(row: &Row, config: &AccountConfig, now: i64) -> &'static str {
    match row.state.as_str() {
        "needs_reconnect" => return "reconnect",
        "connected" => {}
        _ => return "not_connected",
    }
    let renews = config.is_machine() || row.renewable;
    if row.failures > 0 {
        return "failing";
    }
    if row.refused_at_ms > 0 && !renews {
        return "reconnect";
    }
    let ends = if renews {
        row.refresh_expires_at_ms
    } else {
        row.expires_at_ms
    };
    match ends {
        0 => "ok",
        ends if ends < now => "expired",
        ends if ends < now + SOON_MS => "expiring",
        _ => "ok",
    }
}

fn describe(name: &str, config: &AccountConfig, row: Option<&Row>, now: i64) -> Value {
    let blank = Row::default();
    let row = row.unwrap_or(&blank);
    json!({
        "name": name,
        "kind": "account",
        "grant": config.grant,
        "state": state_of(row, config, now),
        "stateSinceAtMs": time(row.since_ms),
        "version": row.generation,
        "fields": config.field_paths().keys().chain(config.values.keys()).collect::<BTreeSet<_>>(),
        "account": row.account,
        "connectedBy": row.connected_by,
        "expiresAtMs": time(row.expires_at_ms),
        "renewedAtMs": time(row.refreshed_at_ms),
        "renewsItself": config.is_machine() || row.renewable,
        "reconnectBeforeAtMs": time(row.refresh_expires_at_ms),
        "error": row.trouble.as_ref().map(|t| t.why.clone()),
        "scopes": config.scopes,
        "missingScopes": missing_scopes(config, &row.scopes),
        "client": config.client,
    })
}

/// The scopes asked for that the provider did not give; none when it did not say.
fn missing_scopes(config: &AccountConfig, given: &str) -> Vec<String> {
    if given.is_empty() {
        return Vec::new();
    }
    let given: Vec<&str> = given.split([' ', ',']).filter(|s| !s.is_empty()).collect();
    let short = |scope: &str| {
        scope
            .rsplit('/')
            .next()
            .unwrap_or(scope)
            .to_ascii_lowercase()
    };
    // Answers name these another way, or leave them out.
    let quiet = ["openid", "email", "profile", "offline_access", "offline"];
    config
        .scopes
        .iter()
        .filter(|asked| !quiet.contains(&asked.as_str()))
        .filter(|asked| !given.iter().any(|have| short(have) == short(asked)))
        .cloned()
        .collect()
}

#[async_trait]
impl SecretStore for Accounts {
    fn resolve_connection(&self, name: &str) -> Option<BTreeMap<String, String>> {
        self.cached(name)
            .or_else(|| self.inner.resolve_connection(name))
    }

    async fn resolve_for_step(
        &self,
        name: &str,
        reader: &SecretReader,
    ) -> Result<Option<BTreeMap<String, String>>, BlokError> {
        if self.configs.contains_key(name) {
            return self.token(name, reader).await.map(Some);
        }
        self.inner.resolve_for_step(name, reader).await
    }

    /// A service refused the token a step was given: it is renewed now, so a withdrawn consent
    /// shows at once and not when the token would have ended.
    async fn refused(&self, name: &str, reader: &SecretReader) {
        let Some(config) = self.configs.get(name) else {
            return self.inner.refused(name, reader).await;
        };
        let now = now_ms();
        let Ok(Some(row)) = self.rows.load(name).await else {
            return;
        };
        if row.state != "connected" {
            return;
        }
        let noted = self.rows.refused(&row, now, now - YOUNG_MS).await;
        if matches!(noted, Ok(true)) && (config.is_machine() || row.renewable) {
            // The outcome is in the row; the step that failed keeps its own error.
            let _ = self.token(name, reader).await;
        }
    }
}

#[cfg(test)]
mod meta_tests;
#[cfg(test)]
mod tests;
