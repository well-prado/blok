//! `ctx.kv` on the project database (ADR 0050, CLOUD-17): table `blok_kv`, a per-process cache of
//! values read, and publish.
//!
//! - Every write goes to the table first and is answered after its commit; `incr` is one upsert,
//!   so counters stay exact across replicas, and is never served from the cache.
//! - The cache holds what `get` read. A write drops its key here at once; on Postgres it also
//!   sends `NOTIFY blok_kv` right after its commit (`kv_notes`), and every other replica, which
//!   `LISTEN`s, drops it too. A process that dies in between sends none, so on Postgres a value
//!   is served for [`CACHE_MAX_AGE`] at most. A replica without its `LISTEN` connection reads the table until it is back, then
//!   starts with an empty cache. A read that raced a write is not cached (see [`Cache::fill`]).
//! - On SQLite the cache trusts this process: one server process per SQLite file.
//! - `publish` reaches this replica's realtime subscribers at once and, on Postgres, every other
//!   replica's through the same `NOTIFY` channel. Nothing is stored, but a message too big for a
//!   `NOTIFY`, which waits a minute in `blok_kv` for the replicas to read it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{
    CODE_KV_NOT_A_NUMBER, CODE_KV_UNAVAILABLE, KvDeliver, KvOp, KvStore as KvPort, freeze, rest,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};
use sqlx::{AnyConnection, AssertSqlSafe};

use crate::pause_news::PAUSES_KIND;
use crate::realtime::{Heard, hear};
use crate::store::{SqlStore, now_ms, to_i64};

/// The `LISTEN`/`NOTIFY` channel of `ctx.kv`: `k <origin> <key>` drops a key from every other
/// replica's cache, `p <origin> {"c": channel, "m": payload}` publishes, and `r <origin> <key>`
/// publishes what that key holds, a message too big for a `NOTIFY` (BLOK-374); `s <origin> <run>`
/// says that the run was asked to stop (BLOK-463).
pub const KV_CHANNEL: &str = "blok_kv";
/// How many values a process keeps (`BLOK_KV_CACHE_ENTRIES`, 0 turns the cache off).
pub const KV_CACHE_ENTRIES: usize = 10_000;
/// How long after it was read a value is served from the cache on Postgres: how long a replica can
/// miss another's write (a revoked token) when that one dies before it tells (BLOK-302).
pub(crate) const CACHE_MAX_AGE: Duration = Duration::from_secs(5);
/// Postgres refuses a `NOTIFY` of 8000 bytes or more.
const NOTE_MAX_BYTES: usize = 7_999;
/// How long a message too big for a note waits in `blok_kv` for every replica to read it.
const MESSAGE_TTL_MS: u64 = 60_000;
/// How long a replica tries to read one before it goes on with the notes after it.
const MESSAGE_WAIT: Duration = Duration::from_secs(5);
/// How often expired rows are deleted.
const SWEEP_EVERY: Duration = Duration::from_mins(1);
/// The most expired rows one sweep statement deletes.
const SWEEP_BATCH: i64 = 1_000;

const GET: &str = "SELECT value_json, expires_at_ms FROM blok_kv WHERE kv_key = $1";

pub(crate) const UPSERT: &str =
    "INSERT INTO blok_kv (kv_key, value_json, version, expires_at_ms, updated_at_ms)
    VALUES ($1, $2, 1, CAST($3 AS BIGINT), $4)
    ON CONFLICT (kv_key) DO UPDATE SET value_json = excluded.value_json,
        version = blok_kv.version + 1, expires_at_ms = excluded.expires_at_ms,
        updated_at_ms = excluded.updated_at_ms";

const DELETE: &str = "DELETE FROM blok_kv WHERE kv_key = $1";

/// `incr`: starts at `by` (with its TTL) when the key is absent or expired, else adds `by`; a
/// value that is not an integer matches no row, so nothing comes back.
const INCR_HEAD: &str =
    "INSERT INTO blok_kv (kv_key, value_json, version, expires_at_ms, updated_at_ms)
    VALUES ($1, $2, 1, CAST($3 AS BIGINT), $4)
    ON CONFLICT (kv_key) DO UPDATE SET
        value_json = CASE WHEN blok_kv.expires_at_ms <= $4 THEN excluded.value_json
            ELSE CAST(CAST(blok_kv.value_json AS BIGINT) + $5 AS TEXT) END,
        expires_at_ms = CASE WHEN blok_kv.expires_at_ms <= $4 THEN excluded.expires_at_ms
            ELSE blok_kv.expires_at_ms END,
        version = blok_kv.version + 1, updated_at_ms = $4
    WHERE blok_kv.expires_at_ms <= $4 OR ";
const INCR_INTEGER_SQLITE: &str =
    "CAST(CAST(blok_kv.value_json AS INTEGER) AS TEXT) = blok_kv.value_json";
const INCR_INTEGER_POSTGRES: &str = "blok_kv.value_json ~ '^-?[0-9]{1,18}$'";

const SWEEP: &str = "DELETE FROM blok_kv WHERE kv_key IN
    (SELECT kv_key FROM blok_kv WHERE expires_at_ms <= $1 LIMIT $2)";

/// What a process remembers of one key: its value (`None`: absent) and when it expires.
#[derive(Debug, Clone)]
struct Cached {
    value: Option<Value>,
    expires_at_ms: Option<i64>,
    /// When its read began.
    read_at: Instant,
}

/// The values `get` read, bounded, with random eviction when full.
#[derive(Debug)]
struct Cache {
    entries: RwLock<HashMap<String, Cached>>,
    capacity: usize,
    /// How old a value it serves may be; `None`: only this process writes, so any age.
    max_age: Option<Duration>,
    /// Grows on every drop: a read that began before a drop is not cached.
    epoch: AtomicU64,
    /// Whether the cache may serve and fill: on Postgres only while `LISTEN` holds.
    live: AtomicBool,
    /// The thaw its values were read after: another replica may have written any of them while
    /// this process was frozen (a revoked token), so an older one serves nothing (BLOK-241).
    thaws: AtomicU64,
}

impl Cache {
    fn new(capacity: usize, live: bool, max_age: Option<Duration>) -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
            capacity,
            max_age,
            epoch: AtomicU64::new(0),
            live: AtomicBool::new(live && capacity > 0),
            thaws: AtomicU64::new(freeze().thaws()),
        }
    }

    /// Whether it may serve and fill now.
    fn usable(&self) -> bool {
        self.live.load(Ordering::Acquire) && self.thaws.load(Ordering::Acquire) == freeze().thaws()
    }

    fn get(&self, key: &str) -> Option<Cached> {
        if !self.usable() {
            return None;
        }
        let entries = self.entries.read().ok()?;
        let entry = entries.get(key)?;
        let young = |max| entry.read_at.elapsed() < max;
        self.max_age.is_none_or(young).then(|| entry.clone())
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Keeps what a read that started at `epoch` found, unless a key was dropped since: that
    /// drop may be of a write the read did not see.
    fn fill(&self, epoch: u64, key: &str, entry: Cached) {
        if !self.usable() {
            return;
        }
        let Ok(mut entries) = self.entries.write() else {
            return;
        };
        if self.epoch() != epoch {
            return;
        }
        if entries.len() >= self.capacity && !entries.contains_key(key) {
            let evict: Vec<String> = entries
                .keys()
                .take((self.capacity / 8).max(1))
                .cloned()
                .collect();
            for old in evict {
                entries.remove(&old);
            }
        }
        entries.insert(key.to_owned(), entry);
    }

    fn drop_key(&self, key: &str) {
        if let Ok(mut entries) = self.entries.write() {
            self.epoch.fetch_add(1, Ordering::AcqRel);
            entries.remove(key);
        }
    }

    /// Empties the cache; it serves again only with the thaw its next values are read after.
    fn reset(&self, thaws: Option<u64>) {
        if let Ok(mut entries) = self.entries.write() {
            self.epoch.fetch_add(1, Ordering::AcqRel);
            entries.clear();
        }
        if let Some(thaws) = thaws {
            self.thaws.store(thaws, Ordering::Release);
        }
        self.live
            .store(thaws.is_some() && self.capacity > 0, Ordering::Release);
    }
}

/// The host's key-value store on the project database.
pub struct SqlKv {
    store: Arc<SqlStore>,
    cache: Cache,
    /// Tells this process's own `NOTIFY`s apart from other replicas'.
    origin: String,
    deliver: Option<Arc<dyn KvDeliver>>,
}

impl std::fmt::Debug for SqlKv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlKv")
            .field("origin", &self.origin)
            .field("postgres", &self.store.is_postgres)
            .finish_non_exhaustive()
    }
}

impl SqlKv {
    /// A store on `store` that serves no cache until [`SqlKv::start`] (Postgres) or at once
    /// (SQLite). `deliver` is this replica's realtime hub, for `publish`.
    pub fn new(
        store: Arc<SqlStore>,
        deliver: Option<Arc<dyn KvDeliver>>,
        cache_entries: usize,
    ) -> Self {
        let live = !store.is_postgres;
        if let Some(hub) = &deliver {
            let _ = store.channels.0.set(Arc::clone(hub));
        }
        Self {
            cache: Cache::new(cache_entries, live, (!live).then_some(CACHE_MAX_AGE)),
            store,
            origin: origin(),
            deliver,
        }
    }

    /// The cache size `BLOK_KV_CACHE_ENTRIES` asks for, else [`KV_CACHE_ENTRIES`].
    pub fn cache_entries_from(raw: Option<&str>) -> usize {
        raw.and_then(|raw| raw.trim().parse().ok())
            .unwrap_or(KV_CACHE_ENTRIES)
    }

    /// Starts the background work: the expiry sweep and, with `postgres_dsn`, the `LISTEN` that
    /// keeps the cache true and delivers other replicas' publishes. Both stop with the store.
    pub fn start(self: &Arc<Self>, postgres_dsn: Option<&str>) {
        tokio::spawn(sweep_loop(Arc::downgrade(self)));
        if let Some(dsn) = postgres_dsn.filter(|_| self.store.is_postgres) {
            tokio::spawn(listen_loop(Arc::downgrade(self), dsn.to_owned()));
        }
    }

    /// Deletes expired rows (at most [`SWEEP_BATCH`] a statement); answers how many.
    pub async fn sweep_expired(&self) -> Result<u64, BlokError> {
        let mut total = 0;
        loop {
            let done = sqlx::query(SWEEP)
                .bind(to_i64(now_ms()))
                .bind(SWEEP_BATCH)
                .execute(&mut *self.store.app_conn().await?)
                .await
                .map_err(|e| unavailable("sweep", &e))?
                .rows_affected();
            total += done;
            if done < SWEEP_BATCH.unsigned_abs() {
                return Ok(total);
            }
        }
    }

    async fn get(&self, key: &str, fresh: bool) -> Result<Value, BlokError> {
        let now = to_i64(now_ms());
        let thaws = freeze().thaws();
        // No `LISTEN` to restart on SQLite: the first read after a thaw empties the cache.
        if !self.store.is_postgres && self.cache.thaws.load(Ordering::Acquire) != thaws {
            self.cache.reset(Some(thaws));
        }
        if !fresh && let Some(hit) = self.cache.get(key) {
            return Ok(alive(hit, now));
        }
        let epoch = self.cache.epoch();
        let read_at = Instant::now();
        let row: Option<(String, Option<i64>)> = sqlx::query_as(GET)
            .bind(key)
            .fetch_optional(&mut *self.store.app_conn().await?)
            .await
            .map_err(|e| unavailable("get", &e))?;
        let entry = match row {
            Some((text, expires_at_ms)) => Cached {
                value: Some(serde_json::from_str(&text).unwrap_or(Value::String(text))),
                expires_at_ms,
                read_at,
            },
            None => Cached {
                value: None,
                expires_at_ms: None,
                read_at,
            },
        };
        self.cache.fill(epoch, key, entry.clone());
        Ok(alive(entry, now))
    }

    async fn set(&self, key: &str, value: &Value, ttl_ms: Option<u64>) -> Result<(), BlokError> {
        let now = now_ms();
        let expires = ttl_ms.map(|ttl| to_i64(now.saturating_add(ttl)));
        let text = value.to_string();
        let result = sqlx::query(UPSERT)
            .bind(key)
            .bind(text)
            .bind(expires)
            .bind(to_i64(now))
            .execute(&mut *self.store.app_conn().await?)
            .await;
        self.written(key);
        result.map_err(|e| unavailable("set", &e)).map(drop)
    }

    async fn del(&self, key: &str) -> Result<(), BlokError> {
        let result = sqlx::query(DELETE)
            .bind(key)
            .execute(&mut *self.store.app_conn().await?)
            .await;
        self.written(key);
        result.map_err(|e| unavailable("del", &e)).map(drop)
    }

    async fn incr(&self, key: &str, by: i64, ttl_ms: Option<u64>) -> Result<Value, BlokError> {
        let now = now_ms();
        let expires = ttl_ms.map(|ttl| to_i64(now.saturating_add(ttl)));
        let integer = if self.store.is_postgres {
            INCR_INTEGER_POSTGRES
        } else {
            INCR_INTEGER_SQLITE
        };
        // Built from this file's constants only.
        let sql = format!("{INCR_HEAD}{integer} RETURNING value_json");
        let result = sqlx::query_scalar::<_, String>(AssertSqlSafe(sql))
            .bind(key)
            .bind(by.to_string())
            .bind(expires)
            .bind(to_i64(now))
            .bind(by)
            .fetch_optional(&mut *self.store.app_conn().await?)
            .await;
        self.written(key);
        let total = result.map_err(|e| incr_failed(key, &e))?;
        let total = total.and_then(|text| text.parse::<i64>().ok());
        total.map(Value::from).ok_or_else(|| not_a_number(key))
    }

    async fn publish(&self, channel: &str, payload: Value) -> Result<Value, BlokError> {
        if self.store.is_postgres {
            let mut conn = self.store.app_conn().await?;
            let note = publish_note(&mut conn, &self.origin, channel, &payload)
                .await
                .map_err(|e| unavailable("publish", &e))?;
            sqlx::query("SELECT 1 FROM pg_notify($1, $2)")
                .bind(KV_CHANNEL)
                .bind(note)
                .execute(&mut *conn)
                .await
                .map_err(|e| unavailable("publish", &e))?;
        }
        let here = self
            .deliver
            .as_ref()
            .map_or(0, |hub| hub.deliver(channel, payload));
        Ok(Value::from(here))
    }

    /// After a write, one that failed included (its commit may have landed): drops `key` from the
    /// cache here and in every other replica.
    fn written(&self, key: &str) {
        self.cache.drop_key(key);
        if self.store.is_postgres {
            let note = format!("k {} {key}", self.origin);
            self.store.kv_notes.send(&self.store.db, note);
        }
    }

    /// One note from [`KV_CHANNEL`]; this process's own are already applied.
    async fn heard(&self, note: &str) {
        let mut parts = note.splitn(3, ' ');
        let (Some(kind), Some(origin), Some(rest)) = (parts.next(), parts.next(), parts.next())
        else {
            return;
        };
        if origin == self.origin {
            return;
        }
        match kind {
            PAUSES_KIND => self.store.pause_news.heard(),
            "k" => self.cache.drop_key(rest),
            "s" => blok_engine::stops().raise(rest),
            "p" => self.hand_over(rest),
            // Read before the next note, so messages keep the order they were sent in.
            "r" => match tokio::time::timeout(MESSAGE_WAIT, self.message(rest)).await {
                Ok(Ok(Some(message))) => self.hand_over(&message),
                Ok(Ok(None)) | Err(_) => {
                    eprintln!("blok: a published message was gone before this replica read it");
                }
                Ok(Err(err)) => eprintln!("blok: reading a published message failed: {err}"),
            },
            _ => {}
        }
    }

    /// Gives this replica's subscribers a message `{"c": channel, "m": payload}`.
    fn hand_over(&self, message: &str) {
        let Ok(message) = serde_json::from_str::<Value>(message) else {
            return;
        };
        if let (Some(channel), Some(hub)) = (message["c"].as_str(), &self.deliver) {
            hub.deliver(channel, message["m"].clone());
        }
    }

    /// The message another replica left at `key`.
    async fn message(&self, key: &str) -> Result<Option<String>, BlokError> {
        let row: Option<(String, Option<i64>)> = sqlx::query_as(GET)
            .bind(key)
            .fetch_optional(&mut *self.store.conn().await?)
            .await
            .map_err(|e| unavailable("publish", &e))?;
        Ok(row.map(|(text, _)| text))
    }
}

#[async_trait]
impl KvPort for SqlKv {
    async fn call(&self, op: KvOp) -> Result<Value, BlokError> {
        op.check()?;
        match op {
            KvOp::Get { key, fresh } => self.get(&key, fresh).await,
            KvOp::Set { key, value, ttl_ms } => {
                self.set(&key, &value, ttl_ms).await.map(|()| Value::Null)
            }
            KvOp::Del { key } => self.del(&key).await.map(|()| Value::Null),
            KvOp::Incr { key, by, ttl_ms } => self.incr(&key, by, ttl_ms).await,
            KvOp::Publish { channel, payload } => self.publish(&channel, payload).await,
        }
    }
}

/// The value of `entry` at `now`: `null` once it expired.
fn alive(entry: Cached, now: i64) -> Value {
    match entry.expires_at_ms {
        Some(at) if at <= now => Value::Null,
        _ => entry.value.unwrap_or(Value::Null),
    }
}

/// The origin of a message no replica delivered yet, the sender's own included: one sent inside a
/// transaction, which may still roll back.
pub(crate) const EVERYONE: &str = "*";

/// The note on [`KV_CHANNEL`] that publishes `payload`; one it has no room for is stored by `conn`
/// (in its transaction, when it is in one) and the note says where.
pub(crate) async fn publish_note(
    conn: &mut AnyConnection,
    origin: &str,
    channel: &str,
    payload: &Value,
) -> Result<String, sqlx::Error> {
    let message = json!({ "c": channel, "m": payload }).to_string();
    let note = format!("p {origin} {message}");
    if note.len() <= NOTE_MAX_BYTES {
        return Ok(note);
    }
    let mut id = [0_u8; 16];
    SystemRandom::new()
        .fill(&mut id)
        .map_err(|_| sqlx::Error::Protocol("no random bytes for the message's key".to_owned()))?;
    let key = format!("blok:message:{:032x}", u128::from_be_bytes(id));
    let now = now_ms();
    sqlx::query(UPSERT)
        .bind(&key)
        .bind(message)
        .bind(to_i64(now + MESSAGE_TTL_MS))
        .bind(to_i64(now))
        .execute(conn)
        .await?;
    Ok(format!("r {origin} {key}"))
}

fn origin() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{:x}-{:x}-{}",
        std::process::id(),
        now_ms(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn unavailable(op: &str, err: &sqlx::Error) -> BlokError {
    BlokError::new(
        CODE_KV_UNAVAILABLE,
        format!("ctx.kv {op} failed: {err}"),
        "kv",
        ErrorCategory::Dependency,
    )
}

fn not_a_number(key: &str) -> BlokError {
    BlokError::new(
        CODE_KV_NOT_A_NUMBER,
        format!("kv key \"{key}\" holds a value that is not an integer"),
        "kv",
        ErrorCategory::Validation,
    )
}

/// Postgres refuses a sum past `bigint` (22003); any other failure is the store's.
fn incr_failed(key: &str, err: &sqlx::Error) -> BlokError {
    let code = err
        .as_database_error()
        .and_then(|db| db.code().map(std::borrow::Cow::into_owned));
    if code.as_deref() == Some("22003") {
        return not_a_number(key);
    }
    unavailable("incr", err)
}

async fn sweep_loop(kv: Weak<SqlKv>) {
    loop {
        rest().pause(SWEEP_EVERY).await;
        let Some(kv) = kv.upgrade() else {
            return;
        };
        if let Err(err) = rest().looking(kv.sweep_expired()).await {
            eprintln!("blok: kv sweep of expired keys failed: {err}");
        }
    }
}

/// Keeps `LISTEN blok_kv` open, reconnecting every 5 s (at once after a freeze): the cache serves
/// only while it holds.
async fn listen_loop(kv: Weak<SqlKv>, dsn: String) {
    let mut phase = freeze().watch();
    loop {
        freeze().open().await;
        // A database that sleeps ends its sessions: opening one again would wake it for nothing.
        rest().over().await;
        phase.mark_unchanged();
        // Read before listening: a thaw after it leaves the cache off until the next round.
        let thaws = freeze().thaws();
        let listener = crate::realtime::listen(&dsn, KV_CHANNEL).await;
        let Some(this) = kv.upgrade() else {
            return;
        };
        let Ok(mut listener) = listener else {
            drop(this);
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        };
        let _open = freeze().keep_open();
        this.cache.reset(Some(thaws));
        this.store.pause_news.listens(true);
        drop(this);
        loop {
            let heard = hear(&mut listener, &mut phase).await;
            let Some(this) = kv.upgrade() else {
                return;
            };
            match heard {
                Heard::Note(note) => this.heard(note.payload()).await,
                Heard::Frozen => {
                    this.store.pause_news.listens(false);
                    this.cache.reset(None);
                    break;
                }
                Heard::Lost(err) => {
                    if !rest().explains_a_loss() {
                        eprintln!(
                            "blok: LISTEN {KV_CHANNEL} lost its connection ({err}); the kv cache is off until it is back"
                        );
                    }
                    this.store.pause_news.listens(false);
                    this.cache.reset(None);
                    break;
                }
            }
        }
    }
}
