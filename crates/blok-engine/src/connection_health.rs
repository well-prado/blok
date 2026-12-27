//! What the services answered to the app's connections (BLOK-447): a key a service refused is
//! seen where it was used, by the step that failed with it, and is good again once a step gets
//! through with it. Kept in the project database (`blok_connection_refusals`), so every replica
//! and a Studio beside the app say the same.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use blok_domain::{BlokError, ConnectionBudget, NodeContract};
use serde_json::{Value, json};

use crate::nodes::limit_check::peek;
use crate::ports::{Clock, SqlGateway, connection_key};
use crate::stdlib_db::{cell, statement};

/// The codes that say the service refused the connection itself: `forbidden` may be about the one
/// thing asked for.
const REFUSED: [&str; 2] = ["unauthorized", "account_needs_reconnect"];
/// Providers whose connection stays with the app (a key it signs or encrypts with): a node with
/// one says `unauthorized` of its caller.
const KEPT_HERE: [&str; 3] = ["jwt", "secret", "sql"];
/// Effects of a node that asks nobody outside.
const INSIDE: [&str; 2] = ["db", "kv"];
/// While nothing changes, one connection writes at most this often in a process.
const QUIET_MS: i64 = 60_000;

const NOTE: &str = "INSERT INTO blok_connection_refusals
        (connection, workflow, step, node, code, run_id, since_ms, last_ms)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $7)
    ON CONFLICT (connection, workflow, step) DO UPDATE SET node = excluded.node,
        code = excluded.code, run_id = excluded.run_id, last_ms = excluded.last_ms";
/// A call that began before the last refusal says nothing about what came after it.
const CLEAR: &str = "DELETE FROM blok_connection_refusals WHERE connection = $1 AND last_ms <= $2";
const READ: &str = "SELECT connection, workflow, step, node, code, run_id, since_ms, last_ms
    FROM blok_connection_refusals ORDER BY since_ms, workflow, step";

/// A step whose connection a service refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// `None` when no workflow called: somebody tested the connection.
    pub workflow: Option<String>,
    pub step: Option<String>,
    pub node: String,
    pub code: String,
    pub run_id: Option<String>,
    pub since_ms: i64,
    pub last_ms: i64,
}

/// What is left of a connection's budget (blok.json `budgets`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spent {
    pub limit: i64,
    pub per_ms: i64,
    pub used: i64,
    pub reset_at_ms: i64,
}

/// Who called with a connection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Caller<'a> {
    pub node: &'a str,
    pub workflow: Option<&'a str>,
    pub step: Option<&'a str>,
    pub run_id: Option<&'a str>,
}

pub struct ConnectionHealth {
    sql: Arc<dyn SqlGateway>,
    clock: Arc<dyn Clock>,
    budgets: BTreeMap<String, ConnectionBudget>,
    /// What this process last wrote of a connection, and when.
    told: Mutex<HashMap<String, i64>>,
}

impl std::fmt::Debug for ConnectionHealth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionHealth").finish_non_exhaustive()
    }
}

/// Whether an answer to a node says something about its connection of `provider`. A node that
/// declares no effect may read outside (most catalog nodes that read do not).
pub(crate) fn sends(contract: &NodeContract, provider: &str) -> bool {
    let inside = |effect: &String| {
        let kind = effect.split('.').next().unwrap_or_default();
        INSIDE.contains(&kind)
    };
    let only_inside = !contract.effects.is_empty() && contract.effects.iter().all(inside);
    !only_inside && !KEPT_HERE.contains(&provider)
}

impl ConnectionHealth {
    pub(crate) fn new(
        sql: Arc<dyn SqlGateway>,
        clock: Arc<dyn Clock>,
        budgets: BTreeMap<String, ConnectionBudget>,
    ) -> Self {
        Self {
            sql,
            clock,
            budgets,
            told: Mutex::default(),
        }
    }

    pub(crate) fn now(&self) -> i64 {
        crate::stdlib_db::now(self.clock.now_ms())
    }

    /// Keeps what the service said of connection `name` to a call that began at `began`: a refusal,
    /// or nothing against it. A database that does not answer only loses the note.
    pub(crate) async fn heard(
        &self,
        name: &str,
        by: Caller<'_>,
        began: i64,
        error: Option<&BlokError>,
    ) {
        let refused = error.filter(|err| REFUSED.contains(&err.code.as_str()));
        if refused.is_none() && error.is_some() {
            return;
        }
        let (name, now) = (connection_key(name), self.now());
        let (workflow, step) = (by.workflow.unwrap_or(""), by.step.unwrap_or(""));
        let about = match refused {
            Some(_) => format!("{name}\n{workflow}\n{step}"),
            None => name.clone(),
        };
        if !self.is_news(&about, now) {
            return;
        }
        // What it says next, if the other thing, is news at once.
        self.forget_told(&name, refused.is_none());
        let said = if let Some(err) = refused {
            let params = json!([name, workflow, step, by.node, err.code, by.run_id, now]);
            statement(NOTE, params.as_array().cloned().unwrap_or_default())
        } else {
            statement(CLEAR, vec![json!(name), json!(began)])
        };
        let _ = self.sql.run(&[said]).await;
    }

    /// Somebody tested connection `name` with `node`, and the call ended with `error` or worked.
    pub async fn tested(
        &self,
        name: &str,
        node: &str,
        error: Option<&BlokError>,
    ) -> Result<(), BlokError> {
        if error.is_none() {
            return self.forget(name).await;
        }
        let by = Caller {
            node,
            workflow: None,
            step: None,
            run_id: None,
        };
        self.heard(name, by, self.now(), error).await;
        Ok(())
    }

    fn is_news(&self, about: &str, now: i64) -> bool {
        self.told.lock().is_ok_and(|mut told| {
            let news = told.get(about).is_none_or(|at| now - at >= QUIET_MS);
            if news {
                told.insert(about.to_owned(), now);
            }
            news
        })
    }

    /// Makes the next refusals of `name` news (`refusals`), or its next good answer.
    fn forget_told(&self, name: &str, refusals: bool) {
        if let Ok(mut told) = self.told.lock() {
            let of = format!("{name}\n");
            told.retain(|about, _| {
                if refusals {
                    !about.starts_with(&of)
                } else {
                    about != name
                }
            });
        }
    }

    /// Nothing is known of connection `name` any more: it has another value, or proved good.
    pub async fn forget(&self, name: &str) -> Result<(), BlokError> {
        let name = connection_key(name);
        self.forget_told(&name, true);
        let clear = statement(CLEAR, vec![json!(name), json!(i64::MAX)]);
        self.sql.run(&[clear]).await.map(|_| ())
    }

    /// The refusals no later call took back, by the connection's name as [`connection_key`] folds
    /// it, the oldest first.
    pub async fn refusals(&self) -> Result<BTreeMap<String, Vec<Refusal>>, BlokError> {
        let read = self.sql.run(&[statement(READ, Vec::new())]).await?;
        let mut found: BTreeMap<String, Vec<Refusal>> = BTreeMap::new();
        for row in read.into_iter().flat_map(|read| read.rows) {
            let text = |key: &str| {
                let text = row.get(key).and_then(Value::as_str);
                text.filter(|text| !text.is_empty()).map(str::to_owned)
            };
            let name = text("connection").unwrap_or_default();
            found.entry(name).or_default().push(Refusal {
                workflow: text("workflow"),
                step: text("step"),
                node: text("node").unwrap_or_default(),
                code: text("code").unwrap_or_default(),
                run_id: text("run_id"),
                since_ms: cell(&row, "since_ms").unwrap_or_default(),
                last_ms: cell(&row, "last_ms").unwrap_or_default(),
            });
        }
        Ok(found)
    }

    /// What every replica together spent of each budget, by the connection's name as
    /// [`connection_key`] folds it.
    pub async fn spent(&self) -> Result<BTreeMap<String, Spent>, BlokError> {
        let mut found = BTreeMap::new();
        for (name, budget) in &self.budgets {
            let Some(per_ms) = budget.per_ms().ok().and_then(|ms| i64::try_from(ms).ok()) else {
                continue;
            };
            let (name, limit) = (connection_key(name), i64::from(budget.limit));
            let key = crate::budget::counted_as(&name);
            let left = peek(self.sql.as_ref(), &key, (limit, per_ms, true), self.now()).await?;
            let spent = Spent {
                limit,
                per_ms,
                used: limit - left.remaining,
                reset_at_ms: left.reset_at,
            };
            found.insert(name, spent);
        }
        Ok(found)
    }
}
