//! The `db` connection store (CLOUD-21, ADR 0055 §2): connections in the app's own database
//! (host migration 14), through the project's [`SqlGateway`], so SQLite and Postgres alike.
//!
//! A version is served only when (1) it is `active` with a ciphertext, (2) the audit holds the
//! `write` that made it, its chain hash checking under the key and its `sealed_hash` naming that
//! very ciphertext, and (3) the ciphertext opens with associated data naming its row and version.
//! A row written by hand fails (2) or (3) and is skipped, never served (the 2026-12-19 incident).
//!
//! The read log and the audit are each one hash chain: row `id` n carries `prev_hash`, the hash
//! of row n-1 (`prev_hash` is unique), and `hash`, an HMAC of its fields and `prev_hash`. Two
//! writers racing for the same place collide on the key and the loser tries again.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{
    CODE_SQL_BUSY, CODE_SQL_CONSTRAINT_FAILED, SecretReader, SqlExpect, SqlGateway, SqlResult,
    SqlStatement,
};
use serde_json::{Map, Value, json};

use super::seal::{Keyring, sha256_hex};
use super::{Backend, Resolved, unavailable};

/// The hash before the first row of a chain.
pub(crate) const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";
/// How many times an append races for the head of a chain before it gives up.
const APPEND_TRIES: u32 = 32;

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

pub(crate) fn stmt(sql: &str, params: Vec<Value>) -> SqlStatement {
    SqlStatement {
        sql: sql.to_owned(),
        params,
        expect: None,
    }
}

/// The rows `sql` gives in `db`.
pub(crate) async fn query(
    db: &Arc<dyn SqlGateway>,
    sql: &str,
    params: Vec<Value>,
) -> Result<Vec<Map<String, Value>>, BlokError> {
    let mut out = db.run(&[stmt(sql, params)]).await?;
    Ok(out.pop().map(|r: SqlResult| r.rows).unwrap_or_default())
}

pub(crate) fn expect_one(mut s: SqlStatement) -> SqlStatement {
    s.expect = Some(SqlExpect { rows: 1 });
    s
}

pub(crate) fn bad(code: &str, message: String) -> BlokError {
    BlokError::new(code, message, "cli.connections", ErrorCategory::Validation)
}

pub(crate) fn int(row: &Map<String, Value>, key: &str) -> i64 {
    match row.get(key) {
        Some(Value::Number(n)) => n.as_i64().unwrap_or_default(),
        Some(Value::String(s)) => s.parse().unwrap_or_default(),
        _ => 0,
    }
}

pub(crate) fn text(row: &Map<String, Value>, key: &str) -> Option<String> {
    match row.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    }
}

/// A log: the read log or the audit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Chain {
    Reads,
    Audit,
}

impl Chain {
    fn table(self) -> &'static str {
        match self {
            Self::Reads => "blok_secret_reads",
            Self::Audit => "blok_secret_audit",
        }
    }

    /// The columns a row's hash covers, in order, after `id`.
    pub(crate) fn columns(self) -> &'static [&'static str] {
        match self {
            Self::Reads => &[
                "at_ms", "name", "version", "reader", "run_id", "step", "replica", "source",
            ],
            Self::Audit => &["at_ms", "action", "name", "version", "actor", "sealed_hash"],
        }
    }
}

/// The value the chain hash covers: `[id, <columns>...]`, with integers as integers.
pub(crate) fn hashed_fields(chain: Chain, id: i64, row: &Map<String, Value>) -> Value {
    let mut out = vec![json!(id)];
    for col in chain.columns() {
        out.push(match *col {
            "at_ms" | "version" => json!(int(row, col)),
            _ => text(row, col).map_or(Value::Null, Value::String),
        });
    }
    Value::Array(out)
}

/// One version row as `blokctl connection versions` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VersionRow {
    pub version: i64,
    pub state: String,
    pub created_by: String,
    pub created_at_ms: i64,
    pub retire_at_ms: Option<i64>,
    /// Whether the store would serve it: audited and opening (destroyed rows: false).
    pub served: bool,
}

/// The `db` store over the project database.
pub(crate) struct DbStore {
    pub(super) sql: Arc<dyn SqlGateway>,
    pub(super) keyring: Keyring,
    replica: String,
    /// Whether its own writes drop this process's cached values (off in tests that play another
    /// process, whose writes reach the cache only by age or `NOTIFY`).
    local_invalidation: bool,
}

impl std::fmt::Debug for DbStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbStore")
            .field("replica", &self.replica)
            .finish_non_exhaustive()
    }
}

impl DbStore {
    pub(crate) fn new(sql: Arc<dyn SqlGateway>, keyring: Keyring, replica: String) -> Self {
        Self {
            sql,
            keyring,
            replica,
            local_invalidation: true,
        }
    }

    #[cfg(test)]
    pub(crate) fn without_local_invalidation(mut self) -> Self {
        self.local_invalidation = false;
        self
    }

    pub(super) fn invalidate(&self, name: &str) {
        if self.local_invalidation {
            super::invalidate(name);
        }
    }

    pub(crate) async fn query(
        &self,
        sql: &str,
        params: Vec<Value>,
    ) -> Result<Vec<Map<String, Value>>, BlokError> {
        query(&self.sql, sql, params).await
    }

    /// The last row of `chain` (id and hash), or the read log's last cut, or the genesis.
    async fn head(&self, chain: Chain) -> Result<(i64, String), BlokError> {
        let sql = format!(
            "SELECT id, hash FROM {} ORDER BY id DESC LIMIT 1",
            chain.table()
        );
        if let Some(row) = self.query(&sql, vec![]).await?.first() {
            return Ok((int(row, "id"), text(row, "hash").unwrap_or_default()));
        }
        if chain == Chain::Reads {
            let cut = "SELECT upto_id, anchor_hash FROM blok_secret_read_cuts ORDER BY upto_id DESC LIMIT 1";
            if let Some(row) = self.query(cut, vec![]).await?.first() {
                return Ok((
                    int(row, "upto_id"),
                    text(row, "anchor_hash").unwrap_or_default(),
                ));
            }
        }
        Ok((0, GENESIS.to_owned()))
    }

    /// Appends `rows` to `chain` after `before`, all in one transaction, racing for the head again
    /// when another writer took it. `before` is rebuilt on each try (it may read state).
    pub(crate) async fn append<F>(
        &self,
        chain: Chain,
        rows: Vec<Map<String, Value>>,
        mut before: F,
    ) -> Result<(), BlokError>
    where
        F: FnMut() -> Vec<SqlStatement>,
    {
        let cols = chain.columns();
        let insert = format!(
            "INSERT INTO {} (id, {}, prev_hash, hash) VALUES ({})",
            chain.table(),
            cols.join(", "),
            (1..=cols.len() + 3)
                .map(|i| format!("${i}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut last = None;
        for _ in 0..APPEND_TRIES {
            let (mut id, mut prev) = self.head(chain).await?;
            let mut statements = before();
            for row in &rows {
                id += 1;
                let hash = self
                    .keyring
                    .chain_hash(&prev, &hashed_fields(chain, id, row))?;
                let mut params = vec![json!(id)];
                params.extend(
                    cols.iter()
                        .map(|c| row.get(*c).cloned().unwrap_or(Value::Null)),
                );
                params.push(json!(prev));
                params.push(json!(hash));
                statements.push(stmt(&insert, params));
                prev = hash;
            }
            match self.sql.run(&statements).await {
                Ok(_) => return Ok(()),
                Err(err) if err.code == CODE_SQL_CONSTRAINT_FAILED || err.code == CODE_SQL_BUSY => {
                    last = Some(err);
                    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                }
                Err(err) => return Err(err),
            }
        }
        Err(last.unwrap_or_else(|| unavailable("The secrets log is busy.".to_owned())))
    }

    /// The version the store serves for `name`: the newest active one that is audited and opens.
    pub(crate) async fn current(&self, name: &str) -> Result<Option<Resolved>, BlokError> {
        for row in self.candidates(name, true).await? {
            if let Some(resolved) = self.servable(name, &row) {
                return Ok(Some(resolved));
            }
            eprintln!(
                "blok: version {} of connection \"{name}\" has no audited, sealed write: not served",
                int(&row, "version")
            );
        }
        Ok(None)
    }

    async fn candidates(
        &self,
        name: &str,
        active_only: bool,
    ) -> Result<Vec<Map<String, Value>>, BlokError> {
        let filter = if active_only {
            "AND v.state = 'active'"
        } else {
            ""
        };
        let sql = format!(
            "SELECT v.version, v.sealed, v.state, v.created_by, v.created_at_ms, v.retire_at_ms,
                    a.id AS audit_id, a.at_ms, a.action, a.name, a.actor, a.sealed_hash,
                    a.prev_hash, a.hash
             FROM blok_secret_versions v
             LEFT JOIN blok_secret_audit a
               ON a.action = 'write' AND a.name = v.name AND a.version = v.version
             WHERE v.name = $1 {filter}
             ORDER BY v.version DESC"
        );
        self.query(&sql, vec![json!(name)]).await
    }

    /// The row's value when it may be served.
    fn servable(&self, name: &str, row: &Map<String, Value>) -> Option<Resolved> {
        let version = int(row, "version");
        let sealed = text(row, "sealed")?;
        text(row, "action")?;
        let mut audit = row.clone();
        audit.insert("version".to_owned(), json!(version));
        let expected = hashed_fields(Chain::Audit, int(row, "audit_id"), &audit);
        let audited = self
            .keyring
            .chain_matches(&text(row, "hash")?, &text(row, "prev_hash")?, &expected)
            .ok()?;
        if !audited || text(row, "sealed_hash")? != sha256_hex(&sealed) {
            return None;
        }
        let plain = self.keyring.open(&sealed, name, version)?;
        let fields = parse_fields(&plain)?;
        Some(Resolved { version, fields })
    }

    /// Writes version n+1 of `name` `active`, moves the active ones to `retiring` until
    /// `now + grace_ms`, and audits it all in the same transaction. Returns the new version.
    pub(crate) async fn rotate(
        &self,
        name: &str,
        fields: &Map<String, Value>,
        actor: &str,
        grace_ms: i64,
    ) -> Result<i64, BlokError> {
        validate_name(name)?;
        let plain = Value::Object(fields.clone()).to_string();
        for _ in 0..APPEND_TRIES {
            let max = self
                .query(
                    "SELECT MAX(version) AS v FROM blok_secret_versions WHERE name = $1",
                    vec![json!(name)],
                )
                .await?;
            let version = max.first().map_or(0, |r| int(r, "v")) + 1;
            let active: Vec<i64> = self
                .query(
                    "SELECT version FROM blok_secret_versions WHERE name = $1 AND state = 'active'",
                    vec![json!(name)],
                )
                .await?
                .iter()
                .map(|r| int(r, "version"))
                .collect();
            let sealed = self.keyring.seal(&plain, name, version)?;
            let now = now_ms();
            let mut rows: Vec<_> = active
                .iter()
                .map(|v| audit_row(now, "retiring", name, *v, actor, None))
                .collect();
            rows.push(audit_row(
                now,
                "write",
                name,
                version,
                actor,
                Some(sha256_hex(&sealed)),
            ));
            let new_row = NewVersion {
                name,
                version,
                sealed: &sealed,
                actor,
                now,
            };
            let retire_at = now.saturating_add(grace_ms);
            let before = || rotation_statements(&new_row, active.len(), retire_at);
            match self.append(Chain::Audit, rows, before).await {
                Ok(()) => {
                    self.invalidate(name);
                    return Ok(version);
                }
                Err(err)
                    if err.code == CODE_SQL_CONSTRAINT_FAILED
                        || err.code == "sql_expect_failed" => {}
                Err(err) => return Err(err),
            }
        }
        Err(unavailable(format!(
            "Rotating \"{name}\" kept racing another writer."
        )))
    }

    /// Writes each served value sealed under a previous key again, as a new version under the
    /// active one, and wipes the old ciphertext. Returns the connections it moved.
    pub(crate) async fn rekey(&self, actor: &str) -> Result<Vec<String>, BlokError> {
        let mut moved = Vec::new();
        for name in self.names().await? {
            let rows = self.candidates(&name, false).await?;
            let old: Vec<_> = rows
                .iter()
                .filter(|row| text(row, "sealed").is_some_and(|s| !self.keyring.is_current(&s)))
                .collect();
            if old.is_empty() {
                continue;
            }
            let active = old
                .iter()
                .find(|row| text(row, "state").as_deref() == Some("active"));
            if let Some(row) = active {
                let Some(value) = self.servable(&name, row) else {
                    return Err(bad(
                        "conflict",
                        format!(
                            "Connection \"{name}\" does not open: put the key it was sealed under in BLOK_SECRETS_PREVIOUS_KEYS, or, when that key is lost, write its value again with blokctl connection rotate {name}."
                        ),
                    ));
                };
                let fields = value
                    .fields
                    .into_iter()
                    .map(|(k, v)| (k, Value::String(v)))
                    .collect();
                self.rotate(&name, &fields, actor, 0).await?;
                self.sweep(actor).await?;
            }
            for row in old {
                self.destroy(&name, int(row, "version"), actor).await?;
            }
            moved.push(name);
        }
        Ok(moved)
    }

    /// The names the store holds.
    pub(crate) async fn names(&self) -> Result<Vec<String>, BlokError> {
        let rows = self
            .query("SELECT name FROM blok_secrets ORDER BY name", vec![])
            .await?;
        Ok(rows.iter().filter_map(|row| text(row, "name")).collect())
    }

    /// Every version of `name`, newest first, and whether each is served.
    pub(crate) async fn versions(&self, name: &str) -> Result<Vec<VersionRow>, BlokError> {
        let rows = self.candidates(name, false).await?;
        Ok(rows
            .iter()
            .map(|row| VersionRow {
                version: int(row, "version"),
                state: text(row, "state").unwrap_or_default(),
                created_by: text(row, "created_by").unwrap_or_default(),
                created_at_ms: int(row, "created_at_ms"),
                retire_at_ms: text(row, "retire_at_ms").map(|_| int(row, "retire_at_ms")),
                served: self.servable(name, row).is_some(),
            })
            .collect())
    }

    /// Wipes the ciphertext of a version that is not active, keeping the row, audited.
    pub(crate) async fn destroy(
        &self,
        name: &str,
        version: i64,
        actor: &str,
    ) -> Result<(), BlokError> {
        let state = self
            .query(
                "SELECT state FROM blok_secret_versions WHERE name = $1 AND version = $2",
                vec![json!(name), json!(version)],
            )
            .await?;
        match state.first().and_then(|r| text(r, "state")).as_deref() {
            None => {
                return Err(bad(
                    "not_found",
                    format!("Connection \"{name}\" has no version {version}."),
                ));
            }
            Some("active") => {
                return Err(bad(
                    "conflict",
                    format!(
                        "Version {version} of \"{name}\" is active: rotate first (blokctl connection rotate {name}), then destroy it."
                    ),
                ));
            }
            Some("destroyed") => return Ok(()),
            Some(_) => {}
        }
        let rows = vec![audit_row(now_ms(), "destroy", name, version, actor, None)];
        let before = || {
            vec![expect_one(stmt(
                "UPDATE blok_secret_versions SET sealed = NULL, state = 'destroyed'
                 WHERE name = $1 AND version = $2 AND state <> 'destroyed'",
                vec![json!(name), json!(version)],
            ))]
        };
        self.append(Chain::Audit, rows, before).await?;
        self.invalidate(name);
        Ok(())
    }

    /// Takes connection `name` away: every version is wiped, audited, and none is served. A value
    /// written later goes on from their numbers.
    pub(crate) async fn remove(&self, name: &str, actor: &str) -> Result<(), BlokError> {
        let held = self
            .query(
                "SELECT version FROM blok_secret_versions WHERE name = $1 AND state <> 'destroyed'
                 ORDER BY version",
                vec![json!(name)],
            )
            .await?;
        if held.is_empty() {
            let why = format!("The app's database has no connection \"{name}\".");
            return Err(bad("not_found", why));
        }
        let now = now_ms();
        let versions = held.iter().map(|row| int(row, "version"));
        let rows = versions.map(|v| audit_row(now, "destroy", name, v, actor, None));
        let before = || {
            let mut wipe = stmt(
                "UPDATE blok_secret_versions SET sealed = NULL, state = 'destroyed'
                 WHERE name = $1 AND state <> 'destroyed'",
                vec![json!(name)],
            );
            // One written meanwhile is nobody's to take away unseen.
            wipe.expect = Some(SqlExpect {
                rows: u64::try_from(held.len()).unwrap_or(u64::MAX),
            });
            vec![wipe]
        };
        self.append(Chain::Audit, rows.collect(), before).await?;
        self.invalidate(name);
        Ok(())
    }

    /// Moves `retiring` versions past their grace period to `retired`, audited. Returns how many.
    pub(crate) async fn sweep(&self, actor: &str) -> Result<usize, BlokError> {
        let now = now_ms();
        let due = self
            .query(
                "SELECT name, version FROM blok_secret_versions
                 WHERE state = 'retiring' AND retire_at_ms <= $1 ORDER BY name, version",
                vec![json!(now)],
            )
            .await?;
        for row in &due {
            let (name, version) = (text(row, "name").unwrap_or_default(), int(row, "version"));
            let rows = vec![audit_row(now, "retire", &name, version, actor, None)];
            let before = || {
                vec![expect_one(stmt(
                    "UPDATE blok_secret_versions SET state = 'retired'
                     WHERE name = $1 AND version = $2 AND state = 'retiring'",
                    vec![json!(name), json!(version)],
                ))]
            };
            match self.append(Chain::Audit, rows, before).await {
                Ok(()) => {}
                // Another replica retired it first.
                Err(err) if err.code == "sql_expect_failed" => {}
                Err(err) => return Err(err),
            }
        }
        Ok(due.len())
    }

    /// Logs one resolution in the read log.
    pub(crate) async fn log_read(
        &self,
        name: &str,
        version: i64,
        reader: &SecretReader,
        source: &str,
    ) -> Result<(), BlokError> {
        let mut row = Map::new();
        row.insert("at_ms".into(), json!(now_ms()));
        row.insert("name".into(), json!(name));
        row.insert("version".into(), json!(version));
        row.insert("reader".into(), json!(reader.label()));
        row.insert(
            "run_id".into(),
            reader.run_id.clone().map_or(Value::Null, Value::String),
        );
        row.insert(
            "step".into(),
            reader.step.clone().map_or(Value::Null, Value::String),
        );
        row.insert("replica".into(), json!(self.replica));
        row.insert("source".into(), json!(source));
        self.append(Chain::Reads, vec![row], Vec::new).await
    }

    /// Deletes read-log rows older than `before_ms`, first recording the cut the chain then
    /// starts from, and audits it. Returns how many rows went.
    pub(crate) async fn prune_reads(&self, before_ms: i64, actor: &str) -> Result<i64, BlokError> {
        let last = self
            .query(
                "SELECT id, hash FROM blok_secret_reads WHERE at_ms < $1 ORDER BY id DESC LIMIT 1",
                vec![json!(before_ms)],
            )
            .await?;
        let Some(last) = last.first() else {
            return Ok(0);
        };
        let (upto, anchor) = (int(last, "id"), text(last, "hash").unwrap_or_default());
        let count = self
            .query(
                "SELECT COUNT(*) AS c FROM blok_secret_reads WHERE id <= $1",
                vec![json!(upto)],
            )
            .await?
            .first()
            .map_or(0, |r| int(r, "c"));
        let now = now_ms();
        let rows = vec![audit_row(
            now,
            "retention",
            "*",
            upto,
            actor,
            Some(anchor.clone()),
        )];
        let before = || {
            vec![
                stmt(
                    "INSERT INTO blok_secret_read_cuts (upto_id, anchor_hash, at_ms) VALUES ($1, $2, $3)",
                    vec![json!(upto), json!(anchor), json!(now)],
                ),
                stmt(
                    "DELETE FROM blok_secret_reads WHERE id <= $1",
                    vec![json!(upto)],
                ),
            ]
        };
        self.append(Chain::Audit, rows, before).await?;
        Ok(count)
    }

    /// The rows of `chain` in order, the oldest first, at most `limit` of the newest when set.
    pub(crate) async fn rows(
        &self,
        chain: Chain,
        limit: Option<i64>,
    ) -> Result<Vec<Map<String, Value>>, BlokError> {
        let sql = match limit {
            Some(n) => format!(
                "SELECT * FROM (SELECT * FROM {t} ORDER BY id DESC LIMIT {n}) AS tail ORDER BY id",
                t = chain.table()
            ),
            None => format!("SELECT * FROM {} ORDER BY id", chain.table()),
        };
        self.query(&sql, vec![]).await
    }

    /// The newest reads of `name`, the newest first.
    pub(crate) async fn reads_of(
        &self,
        name: &str,
        limit: i64,
    ) -> Result<Vec<Map<String, Value>>, BlokError> {
        let sql = format!(
            "SELECT * FROM blok_secret_reads WHERE name = $1 ORDER BY id DESC LIMIT {limit}"
        );
        self.query(&sql, vec![json!(name)]).await
    }

    /// Checks `chain` end to end: contiguous ids from the start (or the last cut), each row's
    /// `prev_hash` the hash before it, each hash recomputed. Returns the rows checked, or the
    /// first break.
    pub(crate) async fn verify(&self, chain: Chain) -> Result<Result<usize, String>, BlokError> {
        let (mut id, mut prev) = (0, GENESIS.to_owned());
        if chain == Chain::Reads {
            let cut = "SELECT upto_id, anchor_hash FROM blok_secret_read_cuts ORDER BY upto_id DESC LIMIT 1";
            if let Some(row) = self.query(cut, vec![]).await?.first() {
                (id, prev) = (
                    int(row, "upto_id"),
                    text(row, "anchor_hash").unwrap_or_default(),
                );
            }
        }
        let rows = self.rows(chain, None).await?;
        for row in &rows {
            let row_id = int(row, "id");
            if row_id != id + 1 {
                return Ok(Err(format!(
                    "{}: row {} missing (next is {row_id})",
                    chain.table(),
                    id + 1
                )));
            }
            if text(row, "prev_hash").as_deref() != Some(prev.as_str()) {
                return Ok(Err(format!(
                    "{}: row {row_id} does not follow row {id}",
                    chain.table()
                )));
            }
            let hash = text(row, "hash").unwrap_or_default();
            let fields = hashed_fields(chain, row_id, row);
            if !self.keyring.chain_matches(&hash, &prev, &fields)? {
                return Ok(Err(format!(
                    "{}: row {row_id} was changed, or written under a key that BLOK_SECRETS_KEY and BLOK_SECRETS_PREVIOUS_KEYS do not hold",
                    chain.table()
                )));
            }
            (id, prev) = (row_id, hash);
        }
        Ok(Ok(rows.len()))
    }
}

#[async_trait]
impl Backend for DbStore {
    async fn fetch(
        &self,
        name: &str,
        reader: &SecretReader,
    ) -> Result<Option<Resolved>, BlokError> {
        let store_err =
            |e: BlokError| unavailable(format!("The db connection store failed: {}", e.message));
        let resolved = self.current(name).await.map_err(store_err)?;
        if let Some(found) = &resolved {
            self.log_read(name, found.version, reader, "cache-miss")
                .await
                .map_err(store_err)?;
        }
        Ok(resolved)
    }
}

/// The version a rotation writes.
struct NewVersion<'a> {
    name: &'a str,
    version: i64,
    sealed: &'a str,
    actor: &'a str,
    now: i64,
}

/// A rotation's writes before its audit rows: the name, the active versions to `retiring`
/// (exactly as many as were read, or the race starts over), the new version.
fn rotation_statements(new: &NewVersion<'_>, active: usize, retire_at: i64) -> Vec<SqlStatement> {
    let mut retiring = stmt(
        "UPDATE blok_secret_versions SET state = 'retiring', retire_at_ms = $2
         WHERE name = $1 AND state = 'active'",
        vec![json!(new.name), json!(retire_at)],
    );
    retiring.expect = Some(SqlExpect {
        rows: active as u64,
    });
    vec![
        stmt(
            "INSERT INTO blok_secrets (name, created_by, created_at_ms) VALUES ($1, $2, $3)
             ON CONFLICT (name) DO NOTHING",
            vec![json!(new.name), json!(new.actor), json!(new.now)],
        ),
        retiring,
        stmt(
            "INSERT INTO blok_secret_versions (name, version, sealed, state, created_by, created_at_ms)
             VALUES ($1, $2, $3, 'active', $4, $5)",
            vec![json!(new.name), json!(new.version), json!(new.sealed), json!(new.actor), json!(new.now)],
        ),
    ]
}

pub(crate) fn audit_row(
    at: i64,
    action: &str,
    name: &str,
    version: i64,
    actor: &str,
    sealed_hash: Option<String>,
) -> Map<String, Value> {
    let mut row = Map::new();
    row.insert("at_ms".into(), json!(at));
    row.insert("action".into(), json!(action));
    row.insert("name".into(), json!(name));
    row.insert("version".into(), json!(version));
    row.insert("actor".into(), json!(actor));
    row.insert(
        "sealed_hash".into(),
        sealed_hash.map_or(Value::Null, Value::String),
    );
    row
}

/// A connection's fields from its opened JSON: strings as they are, other values as JSON text.
fn parse_fields(plain: &str) -> Option<std::collections::BTreeMap<String, String>> {
    let Value::Object(map) = serde_json::from_str(plain).ok()? else {
        return None;
    };
    Some(
        map.into_iter()
            .map(|(k, v)| match v {
                Value::String(s) => (k, s),
                other => (k, other.to_string()),
            })
            .collect(),
    )
}

pub(crate) fn validate_name(name: &str) -> Result<(), BlokError> {
    let ok = !name.is_empty()
        && name.len() <= 128
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(bad(
            "invalid_input",
            format!("\"{name}\" is not a connection name: letters, digits, -, _ and . only."),
        ))
    }
}
