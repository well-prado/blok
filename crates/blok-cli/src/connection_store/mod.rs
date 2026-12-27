//! Connection stores (CLOUD-21, ADR 0055 §2): where `serve` and `dev` read a step's
//! `ctx.connections` from, chosen by blok.json `"connections": { "store": .. }`.
//!
//! - `env` (default): `BLOK_CONNECTIONS_JSON`, `BLOK_CONN_*` and `.blok/connections.secret.json`,
//!   read once at boot, exactly as before.
//! - `db`: versioned connections in the app's own database ([`db`]), sealed under
//!   `BLOK_SECRETS_KEY`, every resolution written to a hash-chained read log.
//! - `cloud`: fetched from BLOK Cloud ([`cloud`]) with `BLOK_CONNECTIONS_URL` and
//!   `BLOK_CONNECTIONS_TOKEN`.
//!
//! `db` and `cloud` resolve when a step starts, through a per-process cache with a maximum age
//! (`cacheSeconds`, default 60): a rotation reaches running replicas within that age, without a
//! restart, and a step keeps the value it started with. A name the store does not hold comes from
//! the env store (a pinned connection). When the store is out of reach, the last value it gave
//! keeps serving; with none, the env copy if there is one, else the step fails with the retryable
//! `connection_store_unavailable`.
//!
//! In front of any of them, [`accounts`] serves the connections blok.json declares under
//! `"accounts"`: OAuth accounts whose token BLOK renews (BLOK-414).

mod about;
pub(crate) mod accounts;
pub(crate) mod cloud;
pub(crate) mod cmd;
pub(crate) mod cmd_accounts;
pub(crate) mod db;
pub(crate) mod env_file;
pub(crate) mod looked;
pub(crate) mod panel;
pub(crate) mod seal;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{MemorySecretStore, SecretReader, SecretStore, SqlGateway};
use serde_json::Value;

use crate::project::{ConnectionStoreKind, ProjectConnectionsConfig};

/// How long a resolved connection is reused when blok.json sets no `cacheSeconds` (ADR 0055).
pub(crate) const DEFAULT_CACHE: Duration = Duration::from_mins(1);
/// How many days the read log is kept when blok.json sets no `readLogDays` (ADR 0055).
pub(crate) const DEFAULT_READ_LOG_DAYS: u64 = 90;

/// One connection a store resolved: its version and fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resolved {
    pub version: i64,
    pub fields: BTreeMap<String, String>,
}

/// Where a store reads from on a cache miss.
#[async_trait]
pub(crate) trait Backend: Send + Sync {
    /// The connection `name` now, `None` when the store does not hold it.
    async fn fetch(&self, name: &str, reader: &SecretReader)
    -> Result<Option<Resolved>, BlokError>;
}

/// The error a step fails with when the store cannot be reached and nothing else holds a value.
pub(crate) fn unavailable(message: String) -> BlokError {
    BlokError::new(
        "connection_store_unavailable",
        message,
        "cli.connections",
        ErrorCategory::Dependency,
    )
    .with_retryable(true)
}

/// Process-wide invalidations: `NOTIFY blok_secrets` (any replica's write) and this process's
/// own writes bump a name's epoch, or every name's, and a cached value fetched before is stale.
struct Epochs {
    all: AtomicU64,
    names: Mutex<HashMap<String, u64>>,
}

fn epochs() -> &'static Epochs {
    static EPOCHS: OnceLock<Epochs> = OnceLock::new();
    EPOCHS.get_or_init(|| Epochs {
        all: AtomicU64::new(0),
        names: Mutex::new(HashMap::new()),
    })
}

/// Drops `name` from every cache of this process (`""`: every name).
pub(crate) fn invalidate(name: &str) {
    let epochs = epochs();
    if name.is_empty() {
        epochs.all.fetch_add(1, Ordering::SeqCst);
        return;
    }
    if let Ok(mut names) = epochs.names.lock() {
        *names.entry(name.to_owned()).or_default() += 1;
    }
}

fn epoch_of(name: &str) -> (u64, u64) {
    let epochs = epochs();
    let one = epochs
        .names
        .lock()
        .map(|names| names.get(name).copied().unwrap_or_default())
        .unwrap_or_default();
    (epochs.all.load(Ordering::SeqCst), one)
}

struct Entry {
    value: Option<Resolved>,
    at: Instant,
    epoch: (u64, u64),
}

/// How long a store that did not answer is left alone while an older value serves.
const OUTAGE_PAUSE: Duration = Duration::from_secs(5);

/// One lock per connection name: of the steps that need a value at once, one asks the store and
/// the others take its answer.
#[derive(Default)]
pub(crate) struct Gates(Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>);

impl Gates {
    pub(crate) fn of(&self, name: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.0.lock().map_or_else(
            |_| Arc::default(),
            |mut gates| Arc::clone(gates.entry(name.to_owned()).or_default()),
        )
    }
}

/// A cached view of a [`Backend`], with the env store behind it.
pub(crate) struct CachedStore<B> {
    backend: B,
    max_age: Duration,
    entries: Mutex<HashMap<String, Entry>>,
    gates: Gates,
    /// When the store last failed to answer for a name.
    outages: Mutex<HashMap<String, Instant>>,
    fallback: MemorySecretStore,
}

impl<B> std::fmt::Debug for CachedStore<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedStore")
            .field("max_age", &self.max_age)
            .finish_non_exhaustive()
    }
}

/// What the cache holds for a name.
enum Lookup {
    Fresh(Option<Resolved>),
    Stale(Option<Resolved>),
    Missing,
}

impl<B: Backend> CachedStore<B> {
    pub(crate) fn new(backend: B, max_age: Duration, fallback: MemorySecretStore) -> Self {
        Self {
            backend,
            max_age,
            entries: Mutex::new(HashMap::new()),
            gates: Gates::default(),
            outages: Mutex::new(HashMap::new()),
            fallback,
        }
    }

    /// Fills the cache with values already fetched (the `cloud` store's list at boot).
    pub(crate) fn prime(&self, values: Vec<(String, Resolved)>) {
        if let Ok(mut entries) = self.entries.lock() {
            for (name, value) in values {
                let epoch = epoch_of(&name);
                entries.insert(
                    name,
                    Entry {
                        value: Some(value),
                        at: Instant::now(),
                        epoch,
                    },
                );
            }
        }
    }

    fn lookup(&self, name: &str) -> Lookup {
        let Ok(entries) = self.entries.lock() else {
            return Lookup::Missing;
        };
        match entries.get(name) {
            Some(e) if e.epoch == epoch_of(name) && e.at.elapsed() < self.max_age => {
                Lookup::Fresh(e.value.clone())
            }
            Some(e) => Lookup::Stale(e.value.clone()),
            None => Lookup::Missing,
        }
    }

    fn is_out(&self, name: &str) -> bool {
        self.outages
            .lock()
            .ok()
            .and_then(|outages| outages.get(name).map(|at| at.elapsed() < OUTAGE_PAUSE))
            .unwrap_or(false)
    }

    fn with_fallback(
        &self,
        name: &str,
        value: Option<Resolved>,
    ) -> Option<BTreeMap<String, String>> {
        value
            .map(|r| r.fields)
            .or_else(|| self.fallback.resolve_connection(name))
    }

    /// The connection `name` for `reader`, and whether it came from the store just now.
    pub(crate) async fn resolve(
        &self,
        name: &str,
        reader: &SecretReader,
    ) -> Result<Option<BTreeMap<String, String>>, BlokError> {
        if let Lookup::Fresh(value) = self.lookup(name) {
            return Ok(self.with_fallback(name, value));
        }
        let gate = self.gates.of(name);
        let _held = gate.lock().await;
        let stale = match self.lookup(name) {
            Lookup::Fresh(value) => return Ok(self.with_fallback(name, value)),
            Lookup::Stale(value) if self.is_out(name) => {
                return Ok(self.with_fallback(name, value));
            }
            Lookup::Stale(value) => Some(value),
            Lookup::Missing => None,
        };
        let epoch = epoch_of(name);
        match self.backend.fetch(name, reader).await {
            Ok(value) => {
                if let Ok(mut entries) = self.entries.lock() {
                    let at = Instant::now();
                    let entry = Entry {
                        value: value.clone(),
                        at,
                        epoch,
                    };
                    entries.insert(name.to_owned(), entry);
                }
                Ok(self.with_fallback(name, value))
            }
            Err(err) => {
                if let Some(value) = stale {
                    if let Ok(mut outages) = self.outages.lock() {
                        outages.insert(name.to_owned(), Instant::now());
                    }
                    eprintln!(
                        "blok: connection store unreachable ({}); \"{name}\" keeps its last value",
                        err.message
                    );
                    return Ok(self.with_fallback(name, value));
                }
                match self.fallback.resolve_connection(name) {
                    Some(fields) => Ok(Some(fields)),
                    None => Err(err),
                }
            }
        }
    }
}

#[async_trait]
impl<B: Backend + ?Sized> Backend for Arc<B> {
    async fn fetch(
        &self,
        name: &str,
        reader: &SecretReader,
    ) -> Result<Option<Resolved>, BlokError> {
        (**self).fetch(name, reader).await
    }
}

#[async_trait]
impl<B: Backend> SecretStore for CachedStore<B> {
    fn resolve_connection(&self, name: &str) -> Option<BTreeMap<String, String>> {
        match self.lookup(name) {
            Lookup::Fresh(value) | Lookup::Stale(value) => self.with_fallback(name, value),
            Lookup::Missing => self.fallback.resolve_connection(name),
        }
    }

    async fn resolve_for_step(
        &self,
        name: &str,
        reader: &SecretReader,
    ) -> Result<Option<BTreeMap<String, String>>, BlokError> {
        self.resolve(name, reader).await
    }
}

/// The cache age blok.json asks for.
pub(crate) fn cache_age(config: &ProjectConnectionsConfig) -> Duration {
    config
        .cache_seconds
        .map_or(DEFAULT_CACHE, Duration::from_secs)
}

/// The connections of a project: the store its steps read, and what the Studio, the terminal and
/// the hourly upkeep need of it.
pub(crate) struct Connections {
    pub store: Arc<dyn SecretStore>,
    pub accounts: Option<Arc<accounts::Accounts>>,
    /// The `db` store, when the project keeps its connections there.
    pub db: Option<Arc<db::DbStore>>,
    kind: ConnectionStoreKind,
    /// What the env store holds, when it was read once.
    env: MemorySecretStore,
    /// Under `dev`, the project's file, which may be edited while the app runs.
    file: Option<Arc<env_file::EnvFile>>,
    /// What the catalog says of the connectors the app added, by provider.
    known: BTreeMap<String, Value>,
}

impl std::fmt::Debug for Connections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connections")
            .field("accounts", &self.accounts)
            .field("db", &self.db)
            .finish_non_exhaustive()
    }
}

/// What the connections of a project are read with.
pub(crate) struct Sources<'a> {
    pub project_dir: &'a Path,
    pub config: &'a ProjectConnectionsConfig,
    pub env_store: MemorySecretStore,
    pub sql: Option<Arc<dyn SqlGateway>>,
    /// Whether `sql` is this folder's own dev database, whose key may be the folder's key file.
    pub dev: bool,
    /// Under `dev`: the project's file, edited from here and read again when it changes.
    pub file: Option<Arc<env_file::EnvFile>>,
}

fn refuse(message: String) -> BlokError {
    BlokError::new(
        "connection_store_unavailable",
        message,
        "cli.connections",
        ErrorCategory::Configuration,
    )
}

/// The connections for `serve`/`dev`/`run`: `env` as it was, or `db`/`cloud` in front of it, and
/// the connected accounts in front of either.
pub(crate) async fn build(sources: Sources<'_>) -> Result<Connections, BlokError> {
    let env = |name: &str| std::env::var(name).ok();
    let Sources {
        config, env_store, ..
    } = &sources;
    let problems = config.problems();
    if !problems.is_empty() {
        return Err(refuse(problems.join("\n")));
    }
    let kind = config.store.unwrap_or_default();
    let needs_db = kind == ConnectionStoreKind::Db || !config.accounts.is_empty();
    let db = if needs_db {
        let sql = sources.sql.clone().ok_or_else(|| {
            refuse("blok.json \"connections\" with \"store\": \"db\" or \"accounts\" needs the project database (serve --db, DATABASE_URL or dev's .blok/dev.sqlite).".to_owned())
        })?;
        let keyring = seal::Keyring::for_project(sources.project_dir, sources.dev)?;
        Some(Arc::new(db::DbStore::new(sql, keyring, replica_name(&env))))
    } else {
        None
    };
    let age = cache_age(config);
    let held = env_store.clone();
    let env_store = env_store.clone();
    let store: Arc<dyn SecretStore> = match (kind, &db) {
        (ConnectionStoreKind::Db, Some(db)) => {
            Arc::new(CachedStore::new(Arc::clone(db), age, env_store))
        }
        (ConnectionStoreKind::Cloud, _) => Arc::new(cloud_store(age, env_store).await?),
        _ => match &sources.file {
            Some(file) => Arc::clone(file) as Arc<dyn SecretStore>,
            None => Arc::new(env_store),
        },
    };
    let accounts = match &db {
        Some(db) if !config.accounts.is_empty() => Some(Arc::new(accounts::Accounts::new(
            config.accounts.clone(),
            Arc::clone(db),
            Arc::clone(&store),
            age,
        )?)),
        _ => None,
    };
    Ok(Connections {
        store: accounts
            .clone()
            .map_or(store, |accounts| accounts as Arc<dyn SecretStore>),
        accounts,
        db: db.filter(|_| kind == ConnectionStoreKind::Db),
        kind,
        env: held,
        known: about::known(sources.project_dir),
        file: sources.file,
    })
}

async fn cloud_store(
    age: Duration,
    env_store: MemorySecretStore,
) -> Result<CachedStore<cloud::CloudStore>, BlokError> {
    let env = |name: &str| std::env::var(name).ok();
    let backend = cloud::CloudStore::from_env(&env, replica_name(&env))?;
    let primed = backend.list().await;
    let store = CachedStore::new(backend, age, env_store);
    match primed {
        Ok(values) => store.prime(values),
        Err(err) => eprintln!(
            "blok: the cloud connection store did not answer at boot ({}); each step will ask it",
            err.message
        ),
    }
    Ok(store)
}

/// This replica's name in the read log and `X-Blok-Replica`: `HOSTNAME`, else `/etc/hostname`.
pub(crate) fn replica_name(env: &dyn Fn(&str) -> Option<String>) -> String {
    env("HOSTNAME")
        .filter(|h| !h.trim().is_empty())
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "local".to_owned())
}

/// Stops listening when dropped.
pub(crate) struct SecretsListener(tokio::task::JoinHandle<()>);

impl Drop for SecretsListener {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// On Postgres with the `db` store or accounts, listens on `blok_secrets` so a version written by any replica
/// (or `blokctl connection rotate`) drops the cached value at once.
pub(crate) fn listen(
    dsn: Option<&str>,
    config: &ProjectConnectionsConfig,
) -> Option<SecretsListener> {
    let dsn = dsn.filter(|_| config.uses_db())?.to_owned();
    Some(SecretsListener(tokio::spawn(async move {
        loop {
            match blok_store_sql::secrets_listen(&dsn).await {
                Ok(mut inbox) => {
                    invalidate("");
                    while let Some(name) = inbox.recv().await {
                        invalidate(&name);
                    }
                    return;
                }
                Err(err) => {
                    eprintln!(
                        "blok: cannot LISTEN for connection changes yet ({err}); cached values expire by age, retrying in 5 s"
                    );
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    })))
}

/// `serve --workers`, every hour: retires `retiring` versions past their grace period, deletes
/// read-log rows older than `readLogDays` (default 90), both audited, and looks after the
/// connected accounts.
pub(crate) fn housekeeping(
    connections: &Arc<Connections>,
    config: &ProjectConnectionsConfig,
) -> Option<SecretsListener> {
    let log = connections.log()?;
    let days = config.read_log_days.unwrap_or(DEFAULT_READ_LOG_DAYS);
    let keep_ms = i64::try_from(days.saturating_mul(86_400_000)).unwrap_or(i64::MAX);
    let accounts = connections.accounts.clone();
    Some(SecretsListener(tokio::spawn(async move {
        loop {
            if let Err(err) = log.sweep("blok:housekeeping").await {
                eprintln!("blok: retiring connection versions failed: {}", err.message);
            }
            let cutoff = db::now_ms().saturating_sub(keep_ms);
            if let Err(err) = log.prune_reads(cutoff, "blok:retention").await {
                eprintln!(
                    "blok: pruning the connection read log failed: {}",
                    err.message
                );
            }
            if let Some(accounts) = &accounts
                && let Err(err) = accounts.upkeep().await
            {
                eprintln!("blok: looking after the accounts failed: {}", err.message);
            }
            blok_engine::rest().pause(Duration::from_hours(1)).await;
        }
    })))
}

#[cfg(test)]
mod tests;
