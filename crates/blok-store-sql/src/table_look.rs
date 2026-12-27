//! The rows of the app's tables for Studio (BLOK-452): each question on a connection that cannot
//! write, stopped when its time is over. Every value is sent as text, so no column type is refused.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::table_look::{
    AppTable, CODE_TABLE_BAD_VALUE, CODE_TABLE_TOO_SLOW, ColumnKind, FilterOp, JSON_MOST, NameOf,
    SqlRefused, SqlWrong, TableColumn, TableFilter, TableLook, TablePage, TableRow,
};
use blok_engine::{freeze, rest};
use sqlx::postgres::{PgDatabaseError, PgErrorPosition};
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{
    AnyConnection, AssertSqlSafe, ColumnIndex, Connection, Decode, Executor, Row, SqlSafeStr, Type,
};

use crate::store::{Db, SqlStore, map_sql_err};

/// SQLite asks whether to go on once in this many of its own steps: well under a millisecond.
const STEPS_BETWEEN_LOOKS: i32 = 10_000;
/// How long the list of tables may take.
const CATALOG: Duration = Duration::from_secs(5);
/// The most characters of a name beside a foreign key.
const NAME_MOST: u32 = 80;

/// The tables a statement of the app finds without naming a schema.
/// shortcut: a table in another schema is not listed; name it with its schema if one is asked for.
const PG_COLUMNS: &str =
    "SELECT c.relname::text, a.attname::text, format_type(a.atttypid, a.atttypmod),
        t.typcategory::text, t.typname::text, (NOT a.attnotnull)::text,
        COALESCE(a.attnum = ANY (p.conkey), false)::text,
        rc.relname::text, ra.attname::text, c.reltuples::bigint::text
    FROM pg_class c
    JOIN pg_namespace n ON n.oid = c.relnamespace
    JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
    JOIN pg_type t ON t.oid = a.atttypid
    LEFT JOIN pg_constraint p ON p.conrelid = c.oid AND p.contype = 'p'
    LEFT JOIN LATERAL (SELECT f.confrelid, f.confkey[1] AS at FROM pg_constraint f
        WHERE f.conrelid = c.oid AND f.contype = 'f' AND f.conkey = ARRAY[a.attnum]
        ORDER BY f.oid LIMIT 1) f ON true
    LEFT JOIN pg_class rc ON rc.oid = f.confrelid
    LEFT JOIN pg_attribute ra ON ra.attrelid = f.confrelid AND ra.attnum = f.at
    WHERE n.nspname = ANY (current_schemas(false)) AND c.relkind IN ('r', 'p')
        AND NOT c.relispartition AND pg_table_is_visible(c.oid)
    ORDER BY c.relname, a.attnum";

const SQLITE_COLUMNS: &str = "SELECT m.name, c.name, c.type, NULL, NULL,
        CASE WHEN c.\"notnull\" = 0 AND c.pk = 0 THEN 'true' ELSE 'false' END,
        CASE WHEN c.pk > 0 THEN 'true' ELSE 'false' END,
        f.\"table\", COALESCE(f.\"to\", (SELECT k.name FROM pragma_table_info(f.\"table\") k
            WHERE k.pk = 1)), NULL
    FROM sqlite_master m
    JOIN pragma_table_info(m.name) c
    LEFT JOIN pragma_foreign_key_list(m.name) f ON f.\"from\" = c.name
        AND (SELECT COUNT(*) FROM pragma_foreign_key_list(m.name) g WHERE g.id = f.id) = 1
    WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
    ORDER BY m.name, c.cid";

#[async_trait]
impl TableLook for SqlStore {
    async fn tables(&self) -> Result<Vec<AppTable>, BlokError> {
        let sql = if self.is_postgres {
            PG_COLUMNS
        } else {
            SQLITE_COLUMNS
        };
        let rows = self.ask(sql, &[], 10, CATALOG).await?;
        Ok(tables_of(rows, self.is_postgres))
    }

    async fn rows(&self, page: &TablePage, within: Duration) -> Result<Vec<TableRow>, BlokError> {
        let (sql, params) = page_sql(page, self.is_postgres);
        let width = page.columns.len() + page.names.len();
        self.ask(&sql, &params, width, within).await
    }

    async fn count(
        &self,
        table: &str,
        filters: &[TableFilter],
        most: u64,
        within: Duration,
    ) -> Result<u64, BlokError> {
        let mut params = Vec::new();
        let wanted = where_sql(filters, self.is_postgres, &mut params);
        let sql = format!(
            "SELECT CAST(COUNT(*) AS TEXT) FROM (SELECT 1 FROM {} t{wanted} LIMIT {most}) q",
            quoted(table)
        );
        let rows = self.ask(&sql, &params, 1, within).await?;
        let count = rows.into_iter().flatten().next().flatten();
        Ok(count.and_then(|n| n.parse().ok()).unwrap_or(0))
    }

    async fn refuses(&self, sql: &str) -> Result<Option<SqlRefused>, BlokError> {
        freeze().open().await;
        rest().used();
        let said = if let Some(pool) = &self.read_pool {
            let conn = pool.acquire().await;
            let mut conn = conn.map_err(|e| map_sql_err("acquire", &e))?;
            prepared(&mut conn, sql).await
        } else {
            let Db::Sqlite(shared) = &self.db else {
                return Ok(None);
            };
            let file = file_of(&mut *shared.lock().await).await?;
            // In memory there is no second connection that cannot write.
            if file.is_empty() {
                return Ok(None);
            }
            explained(&file, sql).await
        };
        match said {
            Ok(()) => Ok(None),
            Err(err) if err.as_database_error().is_some() => Ok(refused(&err, sql)),
            Err(err) => Err(look_err(&err)),
        }
    }
}

/// What comes before the statement when Postgres is asked to prepare it.
const PREPARE: &str = "PREPARE blok_look AS ";

/// Has Postgres read a statement without running it.
async fn prepared(conn: &mut AnyConnection, sql: &str) -> Result<(), sqlx::Error> {
    let mut tx = conn.begin().await?;
    let limits = format!(
        "SELECT set_config('transaction_read_only', 'on', true),
            set_config('statement_timeout', '{}', true)",
        CATALOG.as_millis()
    );
    let prepare = format!("{PREPARE}{sql}");
    for one in [limits.as_str(), &prepare, "DEALLOCATE blok_look"] {
        let one = sqlx::query(AssertSqlSafe(one.to_owned())).persistent(false);
        one.execute(&mut *tx).await?;
    }
    tx.rollback().await
}

/// The same for SQLite, on a connection that opens the file for reading. It only prepares: a second
/// statement in the text would run with `EXPLAIN` before it, and tell what it read (BLOK-692).
async fn explained(file: &str, sql: &str) -> Result<(), sqlx::Error> {
    let options = SqliteConnectOptions::new()
        .filename(file)
        .read_only(true)
        .busy_timeout(CATALOG);
    let mut conn = SqliteConnection::connect_with(&options).await?;
    let sql = AssertSqlSafe(sql.to_owned()).into_sql_str();
    let said = conn.prepare(sql).await.map(|_| ());
    conn.close().await.ok();
    said
}

fn refused(err: &sqlx::Error, sql: &str) -> Option<SqlRefused> {
    let database = err.as_database_error()?;
    let message = database.message().to_owned();
    if let Some(own) = database.try_downcast_ref::<PgDatabaseError>() {
        let kind = match own.code() {
            // It cannot tell a parameter's type from the text alone; the value says it.
            "42P18" => return None,
            "42703" => SqlWrong::Column,
            "42P01" => SqlWrong::Table,
            "42601" => SqlWrong::Syntax,
            _ => SqlWrong::Other,
        };
        let at = match own.position() {
            Some(PgErrorPosition::Original(at)) => at.checked_sub(PREPARE.len() + 1),
            _ => None,
        };
        let name = at.and_then(|at| word_at(sql, at));
        return Some(SqlRefused {
            kind,
            name,
            at,
            message,
        });
    }
    let after = |start: &str| {
        let rest = &message[message.find(start)? + start.len()..];
        let word = rest.split([' ', '"']).next()?;
        // `c.email` is about the column.
        let word = word.rsplit('.').next()?;
        (!word.is_empty()).then(|| word.to_owned())
    };
    let known = [
        ("no such column: ", SqlWrong::Column),
        ("has no column named ", SqlWrong::Column),
        ("no such table: ", SqlWrong::Table),
        ("near \"", SqlWrong::Syntax),
    ];
    let found = known
        .iter()
        .find_map(|(start, kind)| Some((*kind, after(start)?)));
    let incomplete = message.contains("incomplete input");
    let (kind, name) = match found {
        Some((kind, name)) => (kind, Some(name)),
        None if incomplete => (SqlWrong::Syntax, None),
        None => (SqlWrong::Other, None),
    };
    let at = match &name {
        Some(name) => place_of(sql, name),
        None if incomplete => Some(sql.trim_end().chars().count()),
        None => None,
    };
    Some(SqlRefused {
        kind,
        name,
        at,
        message,
    })
}

const fn in_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || !c.is_ascii()
}

/// The last part of the name that starts at `at`: `email` of `c.email`.
fn word_at(sql: &str, at: usize) -> Option<String> {
    let rest = sql.chars().skip(at);
    let word: String = rest
        .take_while(|c| in_name(*c) || matches!(c, '.' | '"'))
        .collect();
    let word = word.rsplit('.').next()?.trim_matches('"');
    (!word.is_empty()).then(|| word.to_owned())
}

/// Where `word` first stands by itself, letter case aside.
fn place_of(sql: &str, word: &str) -> Option<usize> {
    let lower = |c: char| c.to_ascii_lowercase();
    let text: Vec<char> = sql.chars().map(lower).collect();
    let word: Vec<char> = word.chars().map(lower).collect();
    let named = word.iter().all(|c| in_name(*c));
    let apart = |at: Option<&char>| !named || at.is_none_or(|c| !in_name(*c));
    (0..text.len()).find(|&at| {
        text[at..].starts_with(&word)
            && apart(at.checked_sub(1).and_then(|before| text.get(before)))
            && apart(text.get(at + word.len()))
    })
}

impl SqlStore {
    /// The first `width` columns of what `sql` answers, all of them text.
    async fn ask(
        &self,
        sql: &str,
        params: &[String],
        width: usize,
        within: Duration,
    ) -> Result<Vec<TableRow>, BlokError> {
        freeze().open().await;
        rest().used();
        if let Some(pool) = &self.read_pool {
            let mut conn = pool
                .acquire()
                .await
                .map_err(|e| map_sql_err("acquire", &e))?;
            return ask_postgres(&mut conn, (sql, params), width, within).await;
        }
        let Db::Sqlite(shared) = &self.db else {
            return Err(BlokError::unexpected(
                "This store cannot be looked at.",
                "store.sql",
            ));
        };
        let mut conn = shared.lock().await;
        let file = file_of(&mut conn).await?;
        if file.is_empty() {
            // In memory there is no second connection to it, and nothing to stop this one with.
            let query = params.iter().fold(
                sqlx::query(AssertSqlSafe(sql.to_owned())),
                sqlx::query::Query::bind,
            );
            let rows = query.fetch_all(&mut *conn).await;
            return texts(&rows.map_err(|e| look_err(&e))?, width);
        }
        drop(conn);
        ask_sqlite(&file, (sql, params), width, within).await
    }
}

/// The file of a SQLite connection's database; empty when it is in memory.
async fn file_of(conn: &mut AnyConnection) -> Result<String, BlokError> {
    let sql = "SELECT COALESCE(file, '') FROM pragma_database_list WHERE name = 'main'";
    let file = sqlx::query_scalar(sql).fetch_one(conn).await;
    file.map_err(|e| map_sql_err("tables.file", &e))
}

/// In a transaction, so the limit goes with it: a pooler may give the connection to somebody else.
async fn ask_postgres(
    conn: &mut AnyConnection,
    (sql, params): (&str, &[String]),
    width: usize,
    within: Duration,
) -> Result<Vec<TableRow>, BlokError> {
    let err = |e: sqlx::Error| look_err(&e);
    let mut tx = conn.begin().await.map_err(err)?;
    let limits = format!(
        "SELECT set_config('transaction_read_only', 'on', true),
            set_config('statement_timeout', '{}', true), set_config('TimeZone', 'UTC', true)",
        within.as_millis().max(1)
    );
    let set = sqlx::query(AssertSqlSafe(limits)).persistent(false);
    set.execute(&mut *tx).await.map_err(err)?;
    let query = params.iter().fold(
        sqlx::query(AssertSqlSafe(sql.to_owned())),
        sqlx::query::Query::bind,
    );
    let rows = query.persistent(false).fetch_all(&mut *tx).await;
    let rows = rows.map_err(err)?;
    tx.rollback().await.map_err(err)?;
    texts(&rows, width)
}

/// On a connection of its own that opens the file for reading: a slow question never holds the
/// one the app writes with.
async fn ask_sqlite(
    file: &str,
    (sql, params): (&str, &[String]),
    width: usize,
    within: Duration,
) -> Result<Vec<TableRow>, BlokError> {
    let options = SqliteConnectOptions::new()
        .filename(file)
        .read_only(true)
        .busy_timeout(within);
    let err = |e: sqlx::Error| look_err(&e);
    let mut conn = SqliteConnection::connect_with(&options)
        .await
        .map_err(err)?;
    let started = Instant::now();
    conn.lock_handle()
        .await
        .map_err(err)?
        .set_progress_handler(STEPS_BETWEEN_LOOKS, move || started.elapsed() < within);
    let query = params.iter().fold(
        sqlx::query(AssertSqlSafe(sql.to_owned())),
        sqlx::query::Query::bind,
    );
    let rows = query.fetch_all(&mut conn).await.map_err(err);
    conn.close().await.ok();
    texts(&rows?, width)
}

fn texts<R>(rows: &[R], width: usize) -> Result<Vec<TableRow>, BlokError>
where
    R: Row,
    usize: ColumnIndex<R>,
    for<'r> Option<String>: Decode<'r, R::Database> + Type<R::Database>,
{
    let row = |row: &R| {
        (0..width)
            .map(|at| row.try_get::<Option<String>, _>(at))
            .collect()
    };
    let rows: Result<Vec<TableRow>, sqlx::Error> = rows.iter().map(row).collect();
    rows.map_err(|e| look_err(&e))
}

fn look_err(err: &sqlx::Error) -> BlokError {
    let database = err.as_database_error();
    let code = database.and_then(sqlx::error::DatabaseError::code);
    let code = code.as_deref().unwrap_or_default();
    // Postgres ends a statement past its time with 57014, SQLite one it was told to leave with 9.
    if matches!(code, "57014" | "9") {
        let message = "The database took too long, so the question was stopped.";
        return BlokError::business(CODE_TABLE_TOO_SLOW, message, "store.sql");
    }
    if code.len() == 5 && code.starts_with("22") {
        let message = "The column cannot hold this value.";
        return BlokError::new(
            CODE_TABLE_BAD_VALUE,
            message,
            "store.sql",
            ErrorCategory::Validation,
        );
    }
    map_sql_err("tables", err)
}

fn tables_of(rows: Vec<TableRow>, is_postgres: bool) -> Vec<AppTable> {
    let mut tables: Vec<AppTable> = Vec::new();
    for row in rows {
        let mut cells = row.into_iter();
        let mut next = || cells.next().flatten();
        let (Some(table), Some(name)) = (next(), next()) else {
            continue;
        };
        let declared = next().unwrap_or_default();
        let (category, of) = (next(), next());
        let kind = match (category.as_deref(), of.as_deref()) {
            (Some(category), Some(of)) => pg_kind(category, of),
            _ => sqlite_kind(&declared),
        };
        let (nullable, key) = (
            next().as_deref() == Some("true"),
            next().as_deref() == Some("true"),
        );
        let points_to = next().zip(next());
        let guess = next().and_then(|n| n.parse().ok());
        let column = TableColumn {
            name,
            declared: declared.to_lowercase(),
            kind,
            nullable,
            key,
            points_to,
        };
        match tables.last_mut().filter(|last| last.name == table) {
            // A column with two foreign keys comes twice on SQLite.
            Some(last) if last.column(&column.name).is_some() => {}
            Some(last) => last.columns.push(column),
            None => tables.push(AppTable {
                name: table,
                columns: vec![column],
                guess: guess.filter(|_| is_postgres),
            }),
        }
    }
    tables
}

/// By Postgres's own category of a type (`pg_type.typcategory`).
fn pg_kind(category: &str, name: &str) -> ColumnKind {
    match (category, name) {
        (_, "json" | "jsonb" | "_json" | "_jsonb") => ColumnKind::Json,
        (_, "bytea") => ColumnKind::Bytes,
        ("S" | "E", _) | (_, "uuid") => ColumnKind::Text,
        ("N", _) => ColumnKind::Number,
        ("B", _) => ColumnKind::Bool,
        ("D", _) => ColumnKind::Time,
        _ => ColumnKind::Other,
    }
}

/// By SQLite's affinity rules, and the names people give a type there.
fn sqlite_kind(declared: &str) -> ColumnKind {
    let name = declared.to_ascii_uppercase();
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    if has(&["BOOL"]) {
        ColumnKind::Bool
    } else if has(&["JSON"]) {
        ColumnKind::Json
    } else if has(&["DATE", "TIME"]) {
        ColumnKind::Time
    } else if has(&["INT", "REAL", "FLOA", "DOUB", "NUMERIC", "DECIMAL"]) {
        ColumnKind::Number
    } else if has(&["CHAR", "CLOB", "TEXT", "UUID"]) {
        ColumnKind::Text
    } else if has(&["BLOB"]) {
        ColumnKind::Bytes
    } else {
        ColumnKind::Other
    }
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn page_sql(page: &TablePage, is_postgres: bool) -> (String, Vec<String>) {
    let mut params = Vec::new();
    let value = |column| value_sql(column, page.most, is_postgres);
    let name = |name| name_sql(name, is_postgres);
    let values = page.columns.iter().map(value);
    let mut list: Vec<String> = values.chain(page.names.iter().map(name)).collect();
    if list.is_empty() {
        list.push("NULL".to_owned());
    }
    let wanted = where_sql(&page.filters, is_postgres, &mut params);
    let order: Vec<String> = page
        .order
        .iter()
        .map(|(column, down)| {
            let way = if *down { "DESC" } else { "ASC" };
            format!("t.{} {way}{}", quoted(column), nulls(page, column))
        })
        .collect();
    let order = if order.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", order.join(", "))
    };
    let sql = format!(
        "SELECT {} FROM {} t{wanted}{order} LIMIT {} OFFSET {}",
        list.join(", "),
        quoted(&page.table),
        page.limit,
        page.from
    );
    (sql, params)
}

/// Empty values go last whichever way; a column that has none keeps the plain order its index has.
fn nulls(page: &TablePage, column: &str) -> &'static str {
    let found = page.columns.iter().find(|c| c.name == column);
    if found.is_some_and(|c| c.nullable) {
        " NULLS LAST"
    } else {
        ""
    }
}

/// Whether a value starts as JSON does, after any blank.
fn is_json(name: &str, is_postgres: bool) -> String {
    if is_postgres {
        format!("left(ltrim({name}::text, E' \\t\\n\\r'), 1) IN ('{{', '[')")
    } else {
        format!("substr(ltrim({name}, ' ' || char(9, 10, 13)), 1, 1) IN ('{{', '[')")
    }
}

/// `column` as text of up to `most` characters and one; bytes as how many they are.
fn value_sql(column: &TableColumn, most: u32, is_postgres: bool) -> String {
    let name = format!("t.{}", quoted(&column.name));
    let (json, most) = (JSON_MOST + 1, most + 1);
    let starts = is_json(&name, is_postgres);
    if is_postgres {
        if column.kind == ColumnKind::Bytes {
            return format!("octet_length({name})::text || ' B'");
        }
        return format!(
            "CASE WHEN {starts} THEN left({name}::text, {json}) ELSE left({name}::text, {most}) END"
        );
    }
    let truth = if column.kind == ColumnKind::Bool {
        format!("WHEN {name} = 0 THEN 'false' WHEN {name} = 1 THEN 'true'")
    } else {
        String::new()
    };
    format!(
        "CASE WHEN typeof({name}) = 'blob' THEN length({name}) || ' B' {truth} WHEN {starts} THEN substr(CAST({name} AS TEXT), 1, {json}) \
         ELSE substr(CAST({name} AS TEXT), 1, {most}) END"
    )
}

fn name_sql(name: &NameOf, is_postgres: bool) -> String {
    let named = quoted(&name.named);
    let text = if is_postgres {
        format!("left(n.{named}::text, {NAME_MOST})")
    } else {
        format!("substr(CAST(n.{named} AS TEXT), 1, {NAME_MOST})")
    };
    format!(
        "(SELECT {text} FROM {} n WHERE n.{} = t.{} LIMIT 1)",
        quoted(&name.table),
        quoted(&name.at),
        quoted(&name.column)
    )
}

fn where_sql(filters: &[TableFilter], is_postgres: bool, params: &mut Vec<String>) -> String {
    let each = filters.iter().map(|f| filter_sql(f, is_postgres, params));
    let all: Vec<String> = each.collect();
    if all.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", all.join(" AND "))
    }
}

fn filter_sql(filter: &TableFilter, is_postgres: bool, params: &mut Vec<String>) -> String {
    let name = format!("t.{}", quoted(&filter.column.name));
    match filter.op {
        FilterOp::Empty => return format!("{name} IS NULL"),
        FilterOp::Filled => return format!("{name} IS NOT NULL"),
        _ => {}
    }
    let found = compared(filter, &name, is_postgres, params);
    // A secret inside a JSON kept as text is hidden, so it cannot be guessed letter by letter.
    let kind = filter.column.kind;
    if kind == ColumnKind::Text || (kind == ColumnKind::Other && !is_postgres) {
        let starts = is_json(&name, is_postgres);
        return format!("({found} AND ({name} IS NULL OR NOT {starts}))");
    }
    found
}

fn compared(
    filter: &TableFilter,
    name: &str,
    is_postgres: bool,
    params: &mut Vec<String>,
) -> String {
    let at = params.len() + 1;
    if filter.op == FilterOp::Contains {
        params.push(like(&filter.value));
        return if is_postgres {
            format!("{name}::text ILIKE ${at} ESCAPE '\\'")
        } else {
            format!("CAST({name} AS TEXT) LIKE ${at} ESCAPE '\\'")
        };
    }
    let column = &filter.column;
    params.push(match (is_postgres, column.kind, filter.value.as_str()) {
        (false, ColumnKind::Bool, "true") => "1".to_owned(),
        (false, ColumnKind::Bool, "false") => "0".to_owned(),
        (_, _, value) => value.to_owned(),
    });
    // A length in the type (`varchar(3)`) would cut the value and find what was not asked for.
    let of = column.declared.as_str();
    let (name, value) = match (is_postgres, column.kind) {
        (false, _) => (name.to_owned(), format!("${at}")),
        (true, ColumnKind::Text) if of.starts_with("character") => {
            (name.to_owned(), format!("${at}"))
        }
        // A shape or a list has no order of its own that everybody knows.
        (true, ColumnKind::Other) => (format!("{name}::text"), format!("${at}")),
        (true, _) => (name.to_owned(), format!("CAST(${at} AS {of})")),
    };
    match filter.op {
        // What is empty is not that value either.
        FilterOp::IsNot => format!("({name} <> {value} OR {name} IS NULL)"),
        FilterOp::Over => format!("{name} > {value}"),
        FilterOp::Under => format!("{name} < {value}"),
        _ => format!("{name} = {value}"),
    }
}

fn like(value: &str) -> String {
    let mut like = String::from("%");
    for c in value.chars() {
        if matches!(c, '%' | '_' | '\\') {
            like.push('\\');
        }
        like.push(c);
    }
    like + "%"
}
