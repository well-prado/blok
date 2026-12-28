//! Postgres columns sqlx's `Any` driver refuses (`timestamptz`, `date`, `jsonb`, `numeric`, `uuid`,
//! arrays, enums…), and it refuses them after the statement ran. Each statement is described once,
//! on a connection of its own; one that returns such a column runs wrapped, so Postgres sends those
//! columns as text: ISO 8601 times, exact `numeric`, `uuid` and enum text, and JSON text parsed back
//! into values. A statement whose columns the driver reads runs as written (ADR 0020).
//!
//! The driver also binds every null and every string as `text`, which Postgres refuses for an
//! `integer`, a `timestamptz` or a `uuid`. A statement refused so is described once more with those
//! types left to Postgres, and runs with each one cast to the type it answered (BLOK-279).

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use blok_domain::BlokError;
use blok_engine::freeze;
use serde_json::{Map, Value};
use sqlx::any::AnyTypeInfo;
use sqlx::postgres::{PgConnection, PgTypeInfo, PgTypeKind, types::Oid};
use sqlx::{
    AnyConnection, AssertSqlSafe, Column, Connection, Either, Executor, Postgres, SqlSafeStr,
    Statement, Type, TypeInfo,
};
use sqlx_core::transaction::TransactionManager;
use tokio::sync::Mutex;

use crate::gateway::Manager;
use crate::store::{LOCK_TIMED_OUT, map_json_err};

/// Statements a store remembers; past this it starts over.
const KNOWN_MAX: usize = 4096;

/// A statement whose table the caller's own transaction locked (a `DROP` then `CREATE` in one
/// list) cannot be described from another connection until that transaction ends, and that
/// transaction waits for the description: give up soon. The caller's connection then waits for the
/// table (`wait_for_tables`), which another transaction may be the one holding.
///
/// `LOCAL`: a pooler in transaction mode (Neon's) gives the server connection to somebody else
/// next, with whatever a plain `SET` left on it, and any statement of the app then failed after
/// 50 ms of waiting for a lock (BLOK-503).
const DESCRIBE_BEGIN: &str = "BEGIN; SET LOCAL lock_timeout = 50";

/// How often a statement outside a transaction waits for its tables and is described again.
const LOCK_WAITS: usize = 5;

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

/// The columns a statement returns.
type Columns = Vec<(String, PgTypeInfo)>;

enum Described {
    Columns(Columns),
    /// Refused with its text parameters bound as text, and taken as this one, which casts them.
    Cast(String, Columns),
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
            Described::Cast(sql, columns) => {
                let json = Vec::new();
                Some(Arc::new(
                    wrap(&sql, &columns).unwrap_or(Wrapped { sql, json }),
                ))
            }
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
            let Ok(conn) = PgConnection::connect(&self.url).await else {
                return Described::Lost;
            };
            *slot = Some((thaws, conn));
        }
        // Taken: a caller that gives up mid-way closes the connection, not leaves it in a
        // transaction for the next one.
        let Some((opened, mut conn)) = slot.take() else {
            return Described::Lost;
        };
        let types: Vec<PgTypeInfo> = kinds.chars().map(bound_type).collect();
        let described = match prepare(&mut conn, sql, &types).await {
            Err(sqlx::Error::Database(e))
                if kinds.contains(['t', 'i']) && e.code().as_deref() != Some(LOCK_TIMED_OUT) =>
            {
                // Texts and nulls first; then whole numbers too, which arrive as `bigint` where a
                // function may take only `integer` (`make_interval`, BLOK-711).
                match cast(&mut conn, sql, kinds, &['t']).await {
                    Err(sqlx::Error::Database(e))
                        if kinds.contains('i') && e.code().as_deref() != Some(LOCK_TIMED_OUT) =>
                    {
                        cast(&mut conn, sql, kinds, &['t', 'i']).await
                    }
                    done => done,
                }
            }
            prepared => prepared.map(|p| Described::Columns(p.columns)),
        };
        if matches!(described, Ok(_) | Err(sqlx::Error::Database(_))) {
            *slot = Some((opened, conn));
        }
        match described {
            Ok(described) => described,
            Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some(LOCK_TIMED_OUT) => {
                Described::Locked
            }
            Err(sqlx::Error::Database(_)) => Described::Refused,
            Err(_) => Described::Lost,
        }
    }
}

struct Prepared {
    params: Vec<PgTypeInfo>,
    columns: Columns,
}

/// Describes `sql` in a transaction of its own that ends here, whatever Postgres says of it.
async fn prepare(
    conn: &mut PgConnection,
    sql: &str,
    types: &[PgTypeInfo],
) -> Result<Prepared, sqlx::Error> {
    conn.execute(DESCRIBE_BEGIN).await?;
    let prepared = prepare_in(conn, sql, types).await;
    let ended = conn.execute("ROLLBACK").await;
    let prepared = prepared?;
    ended?;
    Ok(prepared)
}

async fn prepare_in(
    conn: &mut PgConnection,
    sql: &str,
    types: &[PgTypeInfo],
) -> Result<Prepared, sqlx::Error> {
    // sqlx keeps a statement by its text alone, so the types it was prepared with lead the text.
    let named: Vec<&str> = types
        .iter()
        .map(|ty| match ty.oid() {
            Some(Oid(0)) => "?",
            _ => ty.name(),
        })
        .collect();
    let sql = AssertSqlSafe(format!("/* {} */ {sql}", named.join(","))).into_sql_str();
    let statement = conn.prepare_with(sql, types).await?;
    let params = match statement.parameters() {
        Some(Either::Left(params)) => params.to_vec(),
        _ => Vec::new(),
    };
    let columns = statement.columns().iter();
    Ok(Prepared {
        params,
        columns: columns
            .map(|c| (c.name().to_owned(), c.type_info().clone()))
            .collect(),
    })
}

/// `sql` with each parameter of a kind in `open` cast to the type Postgres gives it when nobody
/// says one.
async fn cast(
    conn: &mut PgConnection,
    sql: &str,
    kinds: &str,
    open: &[char],
) -> Result<Described, sqlx::Error> {
    let unsaid = PgTypeInfo::with_oid(Oid(0));
    let types: Vec<PgTypeInfo> = kinds
        .chars()
        .map(|kind| match kind {
            kind if open.contains(&kind) => unsaid.clone(),
            kind => bound_type(kind),
        })
        .collect();
    let given = prepare(conn, sql, &types).await?.params;
    let casts: Vec<Option<&str>> = kinds
        .chars()
        .zip(&given)
        .map(|(kind, ty)| open.contains(&kind).then(|| ty.name()))
        .collect();
    let sql = cast_params(sql, &casts);
    // Described again as it will run: the casts must hold, and its columns are the ones sent.
    let types: Vec<PgTypeInfo> = kinds.chars().map(bound_type).collect();
    let columns = prepare(conn, &sql, &types).await?.columns;
    Ok(Described::Cast(sql, columns))
}

/// `sql` with `$n` written `CAST($n AS <type>)` for each parameter `casts` names a type for,
/// outside strings, quoted names, dollar-quoted text and comments.
fn cast_params(sql: &str, casts: &[Option<&str>]) -> String {
    let mut out = String::with_capacity(sql.len() + 32);
    let mut rest = sql;
    while let Some(at) = rest.find(['$', '\'', '"', '-', '/']) {
        let (before, tail) = rest.split_at(at);
        out.push_str(before);
        if let Some((n, after)) = parameter(tail, before) {
            let number = &tail[..tail.len() - after.len()];
            match n.checked_sub(1).and_then(|n| *casts.get(n)?) {
                Some(ty) => {
                    out.push_str("CAST(");
                    out.push_str(number);
                    out.push_str(" AS ");
                    out.push_str(ty);
                    out.push(')');
                }
                None => out.push_str(number),
            }
            rest = after;
            continue;
        }
        let escapes = before.ends_with(['e', 'E']);
        let (kept, after) = tail.split_at(quoted_len(tail, escapes));
        out.push_str(kept);
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The number of the parameter `text` starts with, and what follows it; a `$1` inside a name
/// (`tag$1`) is part of the name.
fn parameter<'a>(text: &'a str, before: &str) -> Option<(usize, &'a str)> {
    let digits = text.strip_prefix('$')?;
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    let in_name = before.ends_with(|c: char| c.is_alphanumeric() || c == '_');
    let number = digits[..end].parse().ok().filter(|_| !in_name)?;
    Some((number, &digits[end..]))
}

/// How many bytes the string, quoted name, comment or dollar-quoted text `text` starts with takes;
/// one character when it starts none.
fn quoted_len(text: &str, escapes: bool) -> usize {
    let up_to = |from: usize, end: &str| {
        text.get(from..)
            .and_then(|rest| rest.find(end))
            .map_or(text.len(), |at| from + at + end.len())
    };
    if text.starts_with("--") {
        return up_to(2, "\n");
    }
    if text.starts_with("/*") {
        return up_to(2, "*/");
    }
    if text.starts_with('\'') && escapes {
        let mut skip = false;
        let end = text.char_indices().skip(1).find(|(_, c)| {
            let closes = *c == '\'' && !skip;
            skip = *c == '\\' && !skip;
            closes
        });
        return end.map_or(text.len(), |(at, _)| at + 1);
    }
    if text.starts_with(['\'', '"']) {
        return up_to(1, &text[..1]);
    }
    let tag = text.strip_prefix('$').and_then(|rest| {
        let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_'))?;
        rest[end..].starts_with('$').then_some(end + 2)
    });
    tag.map_or(1, |len| up_to(len, &text[..len]))
}

/// Waits on the caller's own connection for the locks `sql` takes: planning it there meets the
/// caller's own locks and timeouts, and Postgres sees a deadlock if there is one. An error is the
/// one the statement itself would have met.
async fn wait_for_tables(
    conn: &mut AnyConnection,
    sql: &str,
    kinds: &str,
) -> Result<(), sqlx::Error> {
    // What is bound as text may be cast later: only the locks count here.
    let types: Vec<&str> = kinds
        .chars()
        .map(|kind| match kind {
            't' => "unknown",
            kind => bound_name(kind),
        })
        .collect();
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
/// Its own `WITH` joins that one: Postgres takes a write in a `WITH` at the top level only.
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
    let (own, body) = match statement_after_with(body) {
        Some(at) => (format!("{}\n, ", &body[..at]), &body[at..]),
        None => ("WITH ".to_owned(), body),
    };
    Some(Wrapped {
        sql: format!(
            "{own}blok_wrapped ({}) AS (\n{body}\n) SELECT {} FROM blok_wrapped",
            renamed.join(", "),
            select.join(", ")
        ),
        json,
    })
}

/// Where the statement after the `WITH` that `sql` starts with begins; `None` when it starts with
/// none. That is the first verb outside parentheses that is not the name of a query of the `WITH`,
/// or a parenthesis right after one that closed.
fn statement_after_with(sql: &str) -> Option<usize> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let (mut at, mut depth, mut before) = (0, 0_usize, "");
    let mut inside = false;
    while let Some(c) = sql[at..].chars().next() {
        let rest = &sql[at..];
        let len = if is_word(c) {
            rest.find(|c| !is_word(c)).unwrap_or(rest.len())
        } else {
            quoted_len(rest, before.eq_ignore_ascii_case("e")).max(c.len_utf8())
        };
        let token = &rest[..len];
        if c.is_whitespace() || token.starts_with("--") || token.starts_with("/*") {
            at += len;
            continue;
        }
        if !inside {
            if !token.eq_ignore_ascii_case("with") {
                return None;
            }
            inside = true;
        } else if depth == 0 {
            let leads = [",", "with", "recursive"];
            let named = leads.iter().any(|w| before.eq_ignore_ascii_case(w));
            let verbs = [
                "select", "insert", "update", "delete", "merge", "values", "table",
            ];
            let verb = verbs.iter().any(|w| token.eq_ignore_ascii_case(w));
            if (verb && !named) || (token == "(" && before == ")") {
                return Some(at);
            }
        }
        match token {
            "(" => depth += 1,
            ")" => depth = depth.saturating_sub(1),
            _ => {}
        }
        before = token;
        at += len;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{Described, Shapes, cast_params, statement_after_with};
    use sqlx::Row as _;
    use sqlx::postgres::PgRow;

    /// Behind a pooler (Neon) the connection is somebody else's next: whatever Postgres says of a
    /// statement, no setting of the description stays on it (BLOK-503).
    #[tokio::test]
    #[allow(clippy::unwrap_used)]
    async fn a_description_leaves_nothing_on_its_connection_when_dsn_configured() {
        let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
            return;
        };
        let shapes = Shapes::new(&dsn);
        for (sql, kinds) in [
            ("SELECT 1 AS n", ""),
            ("SELECT $1 + 1 AS n", "t"),
            ("SELECT nothing FROM nowhere", ""),
        ] {
            let described = shapes.describe(sql, kinds).await;
            assert!(!matches!(described, Described::Lost), "{sql}");
            let mut slot = shapes.conn.lock().await;
            let (_, conn) = slot.as_mut().unwrap();
            let read = "SELECT current_setting('lock_timeout'), now()::text";
            let first = sqlx::query(read).fetch_one(&mut *conn).await.unwrap();
            assert_eq!(first.get::<String, _>(0), "0", "{sql}");
            let next = sqlx::query(read).fetch_one(conn).await.unwrap();
            let at = |row: &PgRow| row.get::<String, _>(1);
            assert_ne!(at(&first), at(&next), "a transaction was left open: {sql}");
        }
    }

    #[test]
    fn the_statement_after_a_with_is_found() {
        for (with, statement) in [
            ("WITH a AS (SELECT ')' x) ", "SELECT * FROM a"),
            (
                "-- select\nwith recursive update (n) as (values (1)), \"select\" AS NOT MATERIALIZED (\n SELECT 1) /* insert */ ",
                "INSERT INTO t SELECT * FROM a RETURNING *",
            ),
            ("with a as (select $$)$$) ", "(select * from a) order by 1"),
            (
                "with recursive a as (select 1 n) cycle n set again using path ",
                "table a",
            ),
        ] {
            let sql = format!("{with}{statement}");
            assert_eq!(statement_after_with(&sql), Some(with.len()), "{sql}");
        }
        for none in [
            "SELECT 1",
            "",
            "INSERT INTO t WITH a AS (SELECT 1) SELECT 2",
        ] {
            assert_eq!(statement_after_with(none), None, "{none}");
        }
    }

    #[test]
    fn a_cast_goes_on_parameters_and_nowhere_else() {
        let casts = [Some("INT4"), None, Some("UUID")];
        let cast = |sql: &str| cast_params(sql, &casts);
        assert_eq!(
            cast("SELECT $1, $2, $3::uuid WHERE a = $1"),
            "SELECT CAST($1 AS INT4), $2, CAST($3 AS UUID)::uuid WHERE a = CAST($1 AS INT4)"
        );
        for kept in [
            "SELECT '$1', \"$1\", 'it''s $1' -- $1\n",
            "SELECT /* $1 */ E'\\'$1', $tag$ $1 $tag$, $$ $1 $$, a$1",
            "SELECT 1 - 2 / 3, $11, $2",
        ] {
            assert_eq!(cast(kept), kept);
        }
    }
}
