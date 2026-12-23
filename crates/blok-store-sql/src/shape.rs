//! Postgres columns sqlx's `Any` driver refuses (`timestamptz`, `date`, `jsonb`, `numeric`, `uuid`,
//! arrays, enums…), and it refuses them after the statement ran. Each statement is described once,
//! on a connection of its own; one that returns such a column runs wrapped, so Postgres sends those
//! columns as text: ISO 8601 times, exact `numeric`, `uuid` and enum text, and JSON text parsed back
//! into values. A statement whose columns the driver reads runs as written (ADR 0020).

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use blok_domain::BlokError;
use blok_engine::freeze;
use serde_json::{Map, Value};
use sqlx::any::AnyTypeInfo;
use sqlx::postgres::{PgConnection, PgTypeInfo, PgTypeKind};
use sqlx::{
    AnyConnection, AssertSqlSafe, Column, Connection, Executor, Postgres, SqlSafeStr, Statement,
    Type, TypeInfo,
};
use sqlx_core::transaction::TransactionManager;
use tokio::sync::Mutex;

use crate::gateway::Manager;
use crate::store::map_json_err;

/// Statements a store remembers; past this it starts over.
const KNOWN_MAX: usize = 4096;

/// A statement whose table the caller's own transaction locked (a `DROP` then `CREATE` in one
/// list) cannot be described from another connection until that transaction ends, and that
/// transaction waits for the description: give up soon. The caller's connection then waits for the
/// table (`wait_for_tables`), which another transaction may be the one holding.
const DESCRIBE_LOCK_TIMEOUT: &str = "SET lock_timeout = 50";

/// How often a statement outside a transaction waits for its tables and is described again.
const LOCK_WAITS: usize = 5;

/// Postgres: `lock_not_available`.
const LOCK_TIMED_OUT: &str = "55P03";

/// A statement rewritten so the `Any` driver can read every column it returns.
#[derive(Debug)]
pub(crate) struct Wrapped {
    pub(crate) sql: String,
    /// Columns sent as JSON text, parsed back into values.
    json: Vec<String>,
}

impl Wrapped {
    /// Parses back the columns sent as JSON text.
    pub(crate) fn read(&self, row: &mut Map<String, Value>) -> Result<(), BlokError> {
        for name in &self.json {
            let Some(Value::String(text)) = row.get(name) else {
                continue;
            };
            let value = serde_json::from_str(text).map_err(|e| map_json_err("sql.decode", &e))?;
            row.insert(name.clone(), value);
        }
        Ok(())
    }
}

/// What each statement returns, learned once per store.
#[derive(Debug)]
pub(crate) struct Shapes {
    url: String,
    /// The connection statements are described on, and the thaw it was opened after.
    conn: Mutex<Option<(u64, PgConnection)>>,
    known: RwLock<HashMap<String, Option<Arc<Wrapped>>>>,
}

enum Described {
    Columns(Vec<(String, PgTypeInfo)>),
    /// The database refused it: it runs as written and fails there with its own error.
    Refused,
    /// A transaction holds a lock on one of its tables.
    Locked,
    /// No connection to describe on: it runs as written, and is described again next time.
    Lost,
}

impl Shapes {
    pub(crate) fn new(url: &str) -> Self {
        Self {
            url: url.to_owned(),
            conn: Mutex::new(None),
            known: RwLock::default(),
        }
    }

    /// How `sql` runs on `conn` with parameters bound as `kinds` (`gateway::bound_kind`): wrapped,
    /// or as written (`None`). While another transaction holds its table, `conn` waits for the
    /// lock as the statement itself would, then it is described (BLOK-237).
    /// shortcut: inside a transaction, a schema change already queued behind this one's lock still
    /// blocks the description, so the statement runs as written; describe on `conn` if it matters.
    pub(crate) async fn wrapped(
        &self,
        conn: &mut AnyConnection,
        sql: &str,
        kinds: &str,
    ) -> Result<Option<Arc<Wrapped>>, sqlx::Error> {
        let key = format!("{kinds}:{sql}");
        let known = {
            let known = self.known.read().unwrap_or_else(PoisonError::into_inner);
            known.get(&key).cloned()
        };
        if let Some(found) = known {
            return Ok(found);
        }
        // Inside a transaction the locks waited for are kept: a second refusal is its own lock.
        let in_transaction = Manager::get_transaction_depth(conn) > 0;
        let mut waits = if in_transaction { 1 } else { LOCK_WAITS };
        let described = loop {
            match self.describe(sql, kinds).await {
                Described::Locked if waits > 0 && waits_for_tables(sql) => {
                    waits -= 1;
                    wait_for_tables(conn, sql, kinds).await?;
                }
                described => break described,
            }
        };
        let found = match described {
            Described::Columns(columns) => wrap(sql, &columns).map(Arc::new),
            Described::Refused => None,
            Described::Locked | Described::Lost => return Ok(None),
        };
        let mut known = self.known.write().unwrap_or_else(PoisonError::into_inner);
        if known.len() >= KNOWN_MAX {
            known.clear();
        }
        known.insert(key, found.clone());
        Ok(found)
    }

    /// Closes the connection statements are described on; the next description opens another.
    pub(crate) async fn disconnect(&self) {
        if let Some((_, conn)) = self.conn.lock().await.take() {
            let _ = conn.close().await;
        }
    }

    /// Forgets `sql`, so its next run describes it again: its table may have changed.
    pub(crate) fn forget(&self, sql: &str, kinds: &str) {
        let mut known = self.known.write().unwrap_or_else(PoisonError::into_inner);
        known.remove(&format!("{kinds}:{sql}"));
    }

    /// The columns `sql` returns, prepared with the parameter types the gateway binds.
    async fn describe(&self, sql: &str, kinds: &str) -> Described {
        let mut slot = self.conn.lock().await;
        let thaws = freeze().thaws();
        if slot.as_ref().is_none_or(|(opened, _)| *opened != thaws) {
            let Ok(mut conn) = PgConnection::connect(&self.url).await else {
                return Described::Lost;
            };
            if conn.execute(DESCRIBE_LOCK_TIMEOUT).await.is_err() {
                return Described::Lost;
            }
            *slot = Some((thaws, conn));
        }
        let Some((_, conn)) = slot.as_mut() else {
            return Described::Lost;
        };
        let types: Vec<PgTypeInfo> = kinds.chars().map(bound_type).collect();
        let sql = AssertSqlSafe(sql.to_owned()).into_sql_str();
        match conn.prepare_with(sql, &types).await {
            Ok(statement) => Described::Columns(
                statement
                    .columns()
                    .iter()
                    .map(|c| (c.name().to_owned(), c.type_info().clone()))
                    .collect(),
            ),
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some(LOCK_TIMED_OUT) => {
                Described::Locked
            }
            Err(sqlx::Error::Database(_)) => Described::Refused,
            Err(_) => {
                *slot = None;
                Described::Lost
            }
        }
    }
}

/// Waits on the caller's own connection for the locks `sql` takes: planning it there meets the
/// caller's own locks and timeouts, and Postgres sees a deadlock if there is one. An error is the
/// one the statement itself would have met.
async fn wait_for_tables(
    conn: &mut AnyConnection,
    sql: &str,
    kinds: &str,
) -> Result<(), sqlx::Error> {
    let types: Vec<&str> = kinds.chars().map(bound_name).collect();
    let types = if types.is_empty() {
        String::new()
    } else {
        format!("({})", types.join(", "))
    };
    let wait = format!("PREPARE blok_wait{types} AS {sql}\n; DEALLOCATE blok_wait");
    sqlx::raw_sql(AssertSqlSafe(wait)).execute(conn).await?;
    Ok(())
}

/// True for the statements `PREPARE` takes; any other runs as written while its table is locked.
fn waits_for_tables(sql: &str) -> bool {
    let mut rest = sql.trim_start();
    loop {
        let comment_end = if rest.starts_with("--") {
            "\n"
        } else if rest.starts_with("/*") {
            "*/"
        } else {
            break;
        };
        let Some((_, after)) = rest.split_once(comment_end) else {
            return false;
        };
        rest = after.trim_start();
    }
    let word: String = rest.chars().take_while(char::is_ascii_alphabetic).collect();
    [
        "select", "with", "insert", "update", "delete", "merge", "values",
    ]
    .iter()
    .any(|known| word.eq_ignore_ascii_case(known))
}

fn bound_name(kind: char) -> &'static str {
    match kind {
        'b' => "boolean",
        'i' => "bigint",
        'f' => "double precision",
        _ => "text",
    }
}

fn bound_type(kind: char) -> PgTypeInfo {
    match kind {
        'b' => <bool as Type<Postgres>>::type_info(),
        'i' => <i64 as Type<Postgres>>::type_info(),
        'f' => <f64 as Type<Postgres>>::type_info(),
        _ => <String as Type<Postgres>>::type_info(),
    }
}

/// How a column reaches the `Any` driver.
enum ReadAs {
    Native,
    /// A domain over a type the driver reads: cast to that type.
    Base(String),
    Iso,
    Json,
    Text,
}

fn read_as(ty: &PgTypeInfo) -> ReadAs {
    if AnyTypeInfo::try_from(ty).is_ok() {
        return ReadAs::Native;
    }
    match ty.kind() {
        PgTypeKind::Domain(base) => match read_as(base) {
            ReadAs::Native => ReadAs::Base(base.name().to_owned()),
            other => other,
        },
        PgTypeKind::Array(_) | PgTypeKind::Composite(_) => ReadAs::Json,
        _ => match ty.name() {
            "JSON" | "JSONB" => ReadAs::Json,
            "DATE" | "TIME" | "TIMETZ" | "TIMESTAMP" | "TIMESTAMPTZ" => ReadAs::Iso,
            name if name.ends_with("[]") => ReadAs::Json,
            _ => ReadAs::Text,
        },
    }
}

/// `sql` as a CTE whose columns are renamed by position (so duplicate and unnamed ones stay
/// apart), selected back under their own names; `None` when the driver reads every column.
/// shortcut: a statement whose own `WITH` holds a write cannot be nested and fails in Postgres;
/// merge it into this `WITH` if one ever needs it.
fn wrap(sql: &str, columns: &[(String, PgTypeInfo)]) -> Option<Wrapped> {
    let read: Vec<ReadAs> = columns.iter().map(|(_, ty)| read_as(ty)).collect();
    if read.iter().all(|r| matches!(r, ReadAs::Native)) {
        return None;
    }
    let mut json = Vec::new();
    let mut select = Vec::with_capacity(columns.len());
    for (at, ((name, _), how)) in columns.iter().zip(read).enumerate() {
        let col = format!("c{at}");
        let expr = match how {
            ReadAs::Native => col,
            ReadAs::Base(base) => format!("{col}::{base}"),
            ReadAs::Iso => format!("to_json({col}) #>> '{{}}'"),
            ReadAs::Json => {
                json.push(name.clone());
                format!("to_json({col})::text")
            }
            ReadAs::Text => format!("{col}::text"),
        };
        select.push(format!("{expr} AS \"{}\"", name.replace('"', "\"\"")));
    }
    let renamed: Vec<String> = (0..columns.len()).map(|at| format!("c{at}")).collect();
    let body = sql.trim_end().trim_end_matches(';').trim_end();
    Some(Wrapped {
        sql: format!(
            "WITH blok_wrapped ({}) AS (\n{body}\n) SELECT {} FROM blok_wrapped",
            renamed.join(", "),
            select.join(", ")
        ),
        json,
    })
}
