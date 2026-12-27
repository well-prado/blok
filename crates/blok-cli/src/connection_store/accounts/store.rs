//! The rows of the connected accounts (host migration 29). Tokens are sealed under
//! `BLOK_SECRETS_KEY`, bound to their row and generation; the rest is what a screen may show.
//! Every write names the generation it read, so a slow writer never undoes a newer one.

use std::sync::Arc;

use blok_domain::BlokError;
use blok_engine::{CODE_SQL_CONSTRAINT_FAILED, SqlExpect, SqlGateway, SqlStatement};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::provider::{Fields, Grant};
use super::sign_in::Pending;
use crate::connection_store::db::{
    Chain, DbStore, audit_row, bad, expect_one, int, query, stmt, text,
};

/// The tokens of an account, sealed in its row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Tokens {
    pub fields: Fields,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh: Option<String>,
}

/// Why the last renewal failed, as kept in the row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Trouble {
    pub why: String,
    /// Whether asking again may help (an outage), or somebody must change something.
    pub passes: bool,
}

/// An account's row.
#[derive(Debug, Clone, Default)]
pub(crate) struct Row {
    pub name: String,
    /// `new`, `connected`, `needs_reconnect` or `disconnected`.
    pub state: String,
    /// When it came into that state.
    pub since_ms: i64,
    pub generation: i64,
    pub sealed: Option<String>,
    pub renewable: bool,
    /// 0: it does not expire, or nobody knows when.
    pub expires_at_ms: i64,
    pub refresh_expires_at_ms: i64,
    pub refreshed_at_ms: i64,
    /// When a service refused the token although it was not due.
    pub refused_at_ms: i64,
    pub next_try_ms: i64,
    pub failures: i64,
    pub settings: String,
    pub scopes: String,
    pub account: Option<String>,
    pub connected_by: Option<String>,
    pub trouble: Option<Trouble>,
}

const COLUMNS: &str = "name, state, since_ms, generation, sealed, renewable, expires_at_ms, \
    refresh_expires_at_ms, refreshed_at_ms, refused_at_ms, next_try_ms, failures, settings, scopes, account, connected_by, trouble";

fn read_row(row: &Map<String, Value>) -> Row {
    Row {
        name: text(row, "name").unwrap_or_default(),
        state: text(row, "state").unwrap_or_default(),
        since_ms: int(row, "since_ms"),
        generation: int(row, "generation"),
        sealed: text(row, "sealed"),
        renewable: int(row, "renewable") == 1,
        expires_at_ms: int(row, "expires_at_ms"),
        refresh_expires_at_ms: int(row, "refresh_expires_at_ms"),
        refreshed_at_ms: int(row, "refreshed_at_ms"),
        refused_at_ms: int(row, "refused_at_ms"),
        next_try_ms: int(row, "next_try_ms"),
        failures: int(row, "failures"),
        settings: text(row, "settings").unwrap_or_default(),
        scopes: text(row, "scopes").unwrap_or_default(),
        account: text(row, "account"),
        connected_by: text(row, "connected_by"),
        trouble: text(row, "trouble").and_then(|t| serde_json::from_str(&t).ok()),
    }
}

/// A sign-in under way: what the provider's answer is checked against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Login {
    pub verifier: String,
    pub redirect_uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_to: Option<String>,
    /// The person is back, and picks one of these.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<Pending>,
}

/// How a sign-in ended: `None` while it is under way.
pub(crate) type Outcome = Option<Result<(), String>>;

/// The accounts in the project's database.
#[derive(Debug, Clone)]
pub(crate) struct AccountRows(Arc<DbStore>);

fn account_aad(name: &str, generation: i64) -> String {
    format!("blok_accounts/{name}/{generation}")
}

fn login_aad(state_hash: &str) -> String {
    format!("blok_account_logins/{state_hash}")
}

/// Whether a write found the row changed since it was read.
pub(crate) fn lost_race(err: &BlokError) -> bool {
    err.code == "sql_expect_failed" || err.code == CODE_SQL_CONSTRAINT_FAILED
}

/// The account `name` as the database has it, its tokens sealed.
pub(super) async fn load(sql: &Arc<dyn SqlGateway>, name: &str) -> Result<Option<Row>, BlokError> {
    let select = format!("SELECT {COLUMNS} FROM blok_accounts WHERE name = $1");
    let rows = query(sql, &select, vec![json!(name)]).await?;
    Ok(rows.first().map(read_row))
}

impl AccountRows {
    pub(crate) fn new(db: Arc<DbStore>) -> Self {
        Self(db)
    }

    pub(crate) fn db(&self) -> &Arc<DbStore> {
        &self.0
    }

    pub(crate) async fn load(&self, name: &str) -> Result<Option<Row>, BlokError> {
        load(&self.0.sql, name).await
    }

    /// The tokens of `row`; `None` when it holds none, or none that opens.
    pub(crate) fn open(&self, row: &Row) -> Option<Tokens> {
        let aad = account_aad(&row.name, row.generation);
        let plain = self.0.keyring.open_as(row.sealed.as_deref()?, &aad)?;
        serde_json::from_str(&plain).ok()
    }

    /// The row a machine account starts from, unless it is there.
    pub(crate) async fn seed(&self, name: &str, now: i64) -> Result<(), BlokError> {
        let sql = "INSERT INTO blok_accounts (name, state, since_ms, generation, connected_by)
                   VALUES ($1, 'new', $2, 0, 'blok') ON CONFLICT (name) DO NOTHING";
        self.0.query(sql, vec![json!(name), json!(now)]).await?;
        Ok(())
    }

    /// Takes the right to renew `row` until `until`; false when another process holds it or has
    /// renewed it already.
    pub(crate) async fn claim(&self, row: &Row, now: i64, until: i64) -> Result<bool, BlokError> {
        let claim = expect_one(stmt(
            "UPDATE blok_accounts SET lease_until_ms = $3
             WHERE name = $1 AND generation = $2 AND lease_until_ms <= $4",
            vec![
                json!(row.name),
                json!(row.generation),
                json!(until),
                json!(now),
            ],
        ));
        match self.0.sql.run(&[claim]).await {
            Ok(_) => Ok(true),
            Err(err) if lost_race(&err) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Writes a grant as generation n+1 of `from`, in place of what it held. `settings` is the
    /// configuration it was asked with. A sign-in (`by`) enters the audit; a renewal does not.
    pub(crate) async fn keep(
        &self,
        from: &Row,
        grant: &Grant,
        settings: &str,
        now: i64,
        by: Option<&str>,
    ) -> Result<(), BlokError> {
        let generation = from.generation + 1;
        let tokens = Tokens {
            fields: grant.fields.clone(),
            refresh: grant.refresh_token.clone(),
        };
        let plain = serde_json::to_string(&tokens)
            .map_err(|e| BlokError::unexpected(e.to_string(), "cli.connections"))?;
        let aad = account_aad(&from.name, generation);
        let sealed = self.0.keyring.seal_as(&plain, &aad)?;
        let ends = |seconds: Option<i64>| {
            seconds.map_or(0, |s| now.saturating_add(s.saturating_mul(1_000)))
        };
        let since = if from.state == "connected" && by.is_none() {
            from.since_ms
        } else {
            now
        };
        let mut row = expect_one(stmt(
            "UPDATE blok_accounts SET generation = $3, sealed = $4, renewable = $5,
                expires_at_ms = $6, refresh_expires_at_ms = $7, refreshed_at_ms = $8,
                since_ms = $9, settings = $10, scopes = $11,
                account = CASE WHEN $12 = '' THEN account ELSE $12 END,
                connected_by = CASE WHEN $13 = '' THEN connected_by ELSE $13 END,
                state = 'connected', refused_at_ms = 0, next_try_ms = 0, failures = 0,
                lease_until_ms = 0, trouble = NULL
             WHERE name = $1 AND generation = $2",
            vec![
                json!(from.name),
                json!(from.generation),
                json!(generation),
                json!(sealed),
                json!(i64::from(grant.refresh_token.is_some())),
                json!(ends(grant.expires_in)),
                json!(ends(grant.refresh_expires_in)),
                json!(now),
                json!(since),
                json!(settings),
                json!(grant.scope.clone().unwrap_or_default()),
                json!(grant.account.clone().unwrap_or_default()),
                json!(by.unwrap_or_default()),
            ],
        ));
        row.expect = Some(SqlExpect { rows: 1 });
        match by {
            Some(actor) => {
                let audit = audit_row(now, "connect", &from.name, generation, actor, None);
                self.0
                    .append(Chain::Audit, vec![audit], || vec![row.clone()])
                    .await?;
            }
            None => {
                self.0.sql.run(&[row]).await?;
            }
        }
        self.0.invalidate(&from.name);
        Ok(())
    }

    /// Records a renewal that gave nothing: when to ask next, or that the person must return.
    pub(crate) async fn trouble(
        &self,
        row: &Row,
        trouble: &Trouble,
        next_try_ms: i64,
        gone: bool,
        now: i64,
    ) -> Result<(), BlokError> {
        let text = serde_json::to_string(trouble).unwrap_or_default();
        let (state, since) = if gone {
            ("needs_reconnect", now)
        } else {
            (row.state.as_str(), row.since_ms)
        };
        let write = expect_one(stmt(
            "UPDATE blok_accounts SET state = $3, since_ms = $4, trouble = $5, next_try_ms = $6,
                failures = failures + 1, lease_until_ms = 0
             WHERE name = $1 AND generation = $2",
            vec![
                json!(row.name),
                json!(row.generation),
                json!(state),
                json!(since),
                json!(text),
                json!(next_try_ms),
            ],
        ));
        match self.0.sql.run(&[write]).await {
            Ok(_) => {}
            // Somebody connected it again meanwhile: that is newer than this failure.
            Err(err) if lost_race(&err) => {}
            Err(err) => return Err(err),
        }
        self.0.invalidate(&row.name);
        Ok(())
    }

    /// Notes that a service refused the token given; a renewable one falls due now, unless it was
    /// renewed after `quiet_since` (a fresh token refused is not a token's fault).
    pub(crate) async fn refused(
        &self,
        row: &Row,
        now: i64,
        quiet_since: i64,
    ) -> Result<bool, BlokError> {
        let write = expect_one(stmt(
            "UPDATE blok_accounts SET refused_at_ms = $3
             WHERE name = $1 AND generation = $2 AND refreshed_at_ms <= $4 AND refused_at_ms = 0",
            vec![
                json!(row.name),
                json!(row.generation),
                json!(now),
                json!(quiet_since),
            ],
        ));
        match self.0.sql.run(&[write]).await {
            Ok(_) => {
                self.0.invalidate(&row.name);
                Ok(true)
            }
            Err(err) if lost_race(&err) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Wipes the tokens of an account, keeping its row and the audit.
    pub(crate) async fn disconnect(
        &self,
        name: &str,
        actor: &str,
        now: i64,
    ) -> Result<(), BlokError> {
        let row = self.load(name).await?.filter(|row| row.sealed.is_some());
        let Some(row) = row else {
            return Err(bad(
                "not_found",
                format!("Account \"{name}\" is not connected."),
            ));
        };
        let audit = audit_row(now, "disconnect", name, row.generation, actor, None);
        let wipe = || {
            vec![expect_one(stmt(
                "UPDATE blok_accounts SET state = 'disconnected', since_ms = $3, sealed = NULL,
                    renewable = 0, generation = generation + 1, lease_until_ms = 0,
                    trouble = NULL, account = NULL, scopes = ''
                 WHERE name = $1 AND generation = $2",
                vec![json!(name), json!(row.generation), json!(now)],
            ))]
        };
        self.0.append(Chain::Audit, vec![audit], wipe).await?;
        self.0.invalidate(name);
        Ok(())
    }

    /// Seals again, under the active key, each account sealed under a previous one.
    pub(crate) async fn rekey(&self) -> Result<Vec<String>, BlokError> {
        let sql =
            format!("SELECT {COLUMNS} FROM blok_accounts WHERE sealed IS NOT NULL ORDER BY name");
        let mut moved = Vec::new();
        for row in self.0.query(&sql, vec![]).await?.iter().map(read_row) {
            let sealed = row.sealed.clone().unwrap_or_default();
            if self.0.keyring.is_current(&sealed) {
                continue;
            }
            let aad = account_aad(&row.name, row.generation);
            let Some(plain) = self.0.keyring.open_as(&sealed, &aad) else {
                return Err(bad(
                    "conflict",
                    format!(
                        "Account \"{0}\" does not open: put the key it was sealed under in BLOK_SECRETS_PREVIOUS_KEYS, or, when that key is lost, connect it again with blokctl connection connect {0}.",
                        row.name
                    ),
                ));
            };
            let write = expect_one(stmt(
                "UPDATE blok_accounts SET sealed = $3 WHERE name = $1 AND generation = $2",
                vec![
                    json!(row.name),
                    json!(row.generation),
                    json!(self.0.keyring.seal_as(&plain, &aad)?),
                ],
            ));
            self.0.sql.run(&[write]).await?;
            moved.push(row.name);
        }
        Ok(moved)
    }

    /// Starts a sign-in: only the hash of `state` is stored.
    pub(crate) async fn start_login(
        &self,
        name: &str,
        state_hash: &str,
        login: &Login,
        actor: &str,
        ends_ms: i64,
    ) -> Result<(), BlokError> {
        let plain = serde_json::to_string(login)
            .map_err(|e| BlokError::unexpected(e.to_string(), "cli.connections"))?;
        let sealed = self.0.keyring.seal_as(&plain, &login_aad(state_hash))?;
        let sql =
            "INSERT INTO blok_account_logins (state_hash, name, sealed, created_by, ends_at_ms)
                   VALUES ($1, $2, $3, $4, $5)";
        let params = vec![
            json!(state_hash),
            json!(name),
            json!(sealed),
            json!(actor),
            json!(ends_ms),
        ];
        self.0.query(sql, params).await?;
        Ok(())
    }

    /// The sign-in `state_hash` names, once: a second answer with the same state finds nothing.
    pub(crate) async fn take_login(
        &self,
        state_hash: &str,
        now: i64,
    ) -> Result<Option<(String, String, Login)>, BlokError> {
        let take: SqlStatement = stmt(
            "UPDATE blok_account_logins SET used_at_ms = $2
             WHERE state_hash = $1 AND used_at_ms = 0 AND ends_at_ms > $2",
            vec![json!(state_hash), json!(now)],
        );
        match self.0.sql.run(&[expect_one(take)]).await {
            Ok(_) => {}
            Err(err) if lost_race(&err) => return Ok(None),
            Err(err) => return Err(err),
        }
        let sql = "SELECT name, sealed, created_by FROM blok_account_logins WHERE state_hash = $1";
        let rows = self.0.query(sql, vec![json!(state_hash)]).await?;
        Ok(rows.first().and_then(|row| {
            let sealed = text(row, "sealed")?;
            let plain = self.0.keyring.open_as(&sealed, &login_aad(state_hash))?;
            Some((
                text(row, "name")?,
                text(row, "created_by")?,
                serde_json::from_str(&plain).ok()?,
            ))
        }))
    }

    /// Notes how a sign-in ended, for the terminal that waits for it.
    pub(crate) async fn end_login(
        &self,
        state_hash: &str,
        outcome: &Result<(), String>,
    ) -> Result<(), BlokError> {
        let text = outcome.as_ref().err().map_or("ok", String::as_str);
        let sql = "UPDATE blok_account_logins SET outcome = $2, sealed = '' WHERE state_hash = $1";
        self.0
            .query(sql, vec![json!(state_hash), json!(text)])
            .await?;
        Ok(())
    }

    pub(crate) async fn login_outcome(&self, state_hash: &str) -> Result<Outcome, BlokError> {
        let sql = "SELECT outcome FROM blok_account_logins WHERE state_hash = $1";
        let rows = self.0.query(sql, vec![json!(state_hash)]).await?;
        let outcome = rows.first().and_then(|row| text(row, "outcome"));
        Ok(outcome.map(|said| if said == "ok" { Ok(()) } else { Err(said) }))
    }

    /// Forgets the sign-ins that ended before `before`.
    pub(crate) async fn forget_logins(&self, before: i64) -> Result<(), BlokError> {
        let sql = "DELETE FROM blok_account_logins WHERE ends_at_ms < $1";
        self.0.query(sql, vec![json!(before)]).await?;
        Ok(())
    }
}
