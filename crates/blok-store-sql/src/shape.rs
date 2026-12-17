//! Postgres columns sqlx's `Any` driver refuses (`timestamptz`, `date`, `jsonb`, `numeric`, `uuid`,
//! arrays, enums…), and it refuses them after the statement ran. Each statement is described once,
//! on a connection of its own; one that returns such a column runs wrapped, so Postgres sends those
//! columns as text: ISO 8601 times, exact `numeric`, `uuid` and enum text, and JSON text parsed back
//! into values. A statement whose columns the driver reads runs as written (ADR 0020).

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use blok_domain::BlokError;
use serde_json::{Map, Value};
use sqlx::any::AnyTypeInfo;
use sqlx::postgres::{PgConnection, PgTypeInfo, PgTypeKind};
use sqlx::{
    AssertSqlSafe, Column, Connection, Executor, Postgres, SqlSafeStr, Statement, Type, TypeInfo,
};
use tokio::sync::Mutex;

use crate::store::map_json_err;

/// Statements a store remembers; past this it starts over.
const KNOWN_MAX: usize = 4096;

/// A statement whose table the caller's own transaction locked (a `DROP` then `CREATE` in one
/// list) cannot be described from another connection until that transaction ends, and that
/// transaction waits for the description: give up instead, and run it as written.
const DESCRIBE_LOCK_TIMEOUT: &str = "SET lock_timeout = 50";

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
    conn: Mutex<Option<PgConnection>>,
    known: RwLock<HashMap<String, Option<Arc<Wrapped>>>>,
}

enum Described {
    Columns(Vec<(String, PgTypeInfo)>),
    /// The database refused it: it runs as written and fails there with its own error.
    Refused,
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

    /// How `sql` runs with parameters bound as `kinds` (`gateway::bound_kind`): wrapped, or as
    /// written (`None`).
    pub(crate) async fn wrapped(&self, sql: &str, kinds: &str) -> Option<Arc<Wrapped>> {
        let key = format!("{kinds}:{sql}");
        let known = {
            let known = self.known.read().unwrap_or_else(PoisonError::into_inner);
            known.get(&key).cloned()
        };
        if let Some(found) = known {
            return found;
        }
        let found = match self.describe(sql, kinds).await {
            Described::Columns(columns) => wrap(sql, &columns).map(Arc::new),
            Described::Refused => None,
            Described::Lost => return None,
        };
        let mut known = self.known.write().unwrap_or_else(PoisonError::into_inner);
        if known.len() >= KNOWN_MAX {
            known.clear();
        }
        known.insert(key, found.clone());
        found
    }

    /// Forgets `sql`, so its next run describes it again: its table may have changed.
    pub(crate) fn forget(&self, sql: &str, kinds: &str) {
        let mut known = self.known.write().unwrap_or_else(PoisonError::into_inner);
        known.remove(&format!("{kinds}:{sql}"));
    }

    /// The columns `sql` returns, prepared with the parameter types the gateway binds.
    async fn describe(&self, sql: &str, kinds: &str) -> Described {
        let mut slot = self.conn.lock().await;
        if slot.is_none() {
            let Ok(mut conn) = PgConnection::connect(&self.url).await else {
                return Described::Lost;
            };
            if conn.execute(DESCRIBE_LOCK_TIMEOUT).await.is_err() {
                return Described::Lost;
            }
            *slot = Some(conn);
        }
        let Some(conn) = slot.as_mut() else {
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
                Described::Lost
            }
            Err(sqlx::Error::Database(_)) => Described::Refused,
            Err(_) => {
                *slot = None;
                Described::Lost
            }
        }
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
