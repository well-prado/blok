//! What a named query returns, read from the database itself, as sqlc does (ADR 0046): each
//! `queries/<name>.sql` is prepared on a migrated scratch database, and its columns, their JSON
//! type and whether they can be null become the type of a `db/query@1` step's rows. A query the
//! database cannot describe (a dialect it lacks, a statement built at run time) is left out:
//! its rows stay untyped, never an error.

use std::collections::BTreeMap;

use blok_domain::BlokError;
use sqlx::postgres::{PgConnection, PgTypeKind};
use sqlx::sqlite::SqliteConnection;
use sqlx::{AssertSqlSafe, Column, Connection, Executor, SqlSafeStr, TypeInfo};

use crate::store::{map_sql_err, sqlite_file_url};

/// One column a query returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DescribedColumn {
    pub name: String,
    /// JSON type of its values (`string`, `integer`, `number`, `boolean`, `array`), or `None`
    /// when the database cannot say (an expression in SQLite, JSON, an unknown type).
    pub kind: Option<&'static str>,
    /// `Some(false)` only when the database proves it is never null.
    pub nullable: Option<bool>,
}

/// What the database reported when preparing each named query: columns for the ones that prepared,
/// and the database error message for the ones it refused.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DescribedQueries {
    pub columns: BTreeMap<String, Vec<DescribedColumn>>,
    pub errors: BTreeMap<String, String>,
}

/// The columns of each query (already in `$1` form) on the database at `url` (`sqlite:` or
/// `postgres:`); queries it cannot describe are left out.
pub async fn describe_queries(
    url: &str,
    queries: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Vec<DescribedColumn>>, BlokError> {
    Ok(describe_queries_report(url, queries).await?.columns)
}

/// Prepares every query (already in `$1` form) on the database at `url` (`sqlite:` or `postgres:`),
/// keeping both the columns of each valid query and the database error of each query it refused.
pub async fn describe_queries_report(
    url: &str,
    queries: &BTreeMap<String, String>,
) -> Result<DescribedQueries, BlokError> {
    let err = |e: sqlx::Error| map_sql_err("describe.connect", &e);
    let mut out = DescribedQueries::default();
    if url.starts_with("postgres") {
        let mut conn = PgConnection::connect(url).await.map_err(err)?;
        for (name, sql) in queries {
            match describe_pg(&mut conn, sql).await {
                Ok(columns) => {
                    out.columns.insert(name.clone(), columns);
                }
                Err(msg) => {
                    out.errors.insert(name.clone(), msg);
                }
            }
        }
        conn.close().await.ok();
    } else {
        let mut conn = SqliteConnection::connect(&sqlite_file_url(url))
            .await
            .map_err(err)?;
        for (name, sql) in queries {
            match describe_sqlite(&mut conn, sql).await {
                Ok(columns) => {
                    out.columns.insert(name.clone(), columns);
                }
                Err(msg) => {
                    out.errors.insert(name.clone(), msg);
                }
            }
        }
        conn.close().await.ok();
    }
    Ok(out)
}

fn describe_err(err: &sqlx::Error) -> String {
    match err {
        sqlx::Error::Database(db) => db.message().to_owned(),
        other => other.to_string(),
    }
}

async fn describe_pg(conn: &mut PgConnection, sql: &str) -> Result<Vec<DescribedColumn>, String> {
    let described = conn
        .describe(AssertSqlSafe(sql.to_owned()).into_sql_str())
        .await
        .map_err(|e| describe_err(&e))?;
    let columns = described.columns();
    Ok((0..columns.len())
        .map(|i| {
            let ty = columns[i].type_info();
            let kind = match ty.kind() {
                PgTypeKind::Array(_) => Some("array"),
                _ => pg_kind(ty.name()),
            };
            DescribedColumn {
                name: columns[i].name().to_owned(),
                kind,
                nullable: described.nullable(i),
            }
        })
        .collect())
}

async fn describe_sqlite(
    conn: &mut SqliteConnection,
    sql: &str,
) -> Result<Vec<DescribedColumn>, String> {
    let described = conn
        .describe(AssertSqlSafe(sql.to_owned()).into_sql_str())
        .await
        .map_err(|e| describe_err(&e))?;
    let columns = described.columns();
    Ok((0..columns.len())
        .map(|i| DescribedColumn {
            name: columns[i].name().to_owned(),
            kind: sqlite_kind(columns[i].type_info().name()),
            nullable: described.nullable(i),
        })
        .collect())
}

/// The JSON type a Postgres column reaches a workflow as: times, `numeric`, `uuid` and enums as
/// text (see `shape.rs`), JSON as any value.
fn pg_kind(name: &str) -> Option<&'static str> {
    match name {
        "BOOL" => Some("boolean"),
        "INT2" | "INT4" | "INT8" | "OID" => Some("integer"),
        "FLOAT4" | "FLOAT8" => Some("number"),
        "JSON" | "JSONB" | "VOID" | "UNKNOWN" | "RECORD" => None,
        name if name.ends_with("[]") => Some("array"),
        _ => Some("string"),
    }
}

/// SQLite's declared type, by its affinity rules; booleans are stored as integers (BLOK-71).
fn sqlite_kind(name: &str) -> Option<&'static str> {
    let upper = name.to_ascii_uppercase();
    if upper == "NULL" || upper.is_empty() {
        return None;
    }
    if upper.contains("INT") || upper == "BOOLEAN" {
        return Some("integer");
    }
    if upper.contains("CHAR") || upper.contains("CLOB") || upper.contains("TEXT") {
        return Some("string");
    }
    if upper.contains("REAL") || upper.contains("FLOA") || upper.contains("DOUB") {
        return Some("number");
    }
    if matches!(upper.as_str(), "DATE" | "DATETIME" | "TIME" | "TIMESTAMP") {
        return Some("string");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sqlite_columns_get_their_type_and_nullability() {
        let dir = std::env::temp_dir().join(format!("blok-describe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_default();
        let url = format!("sqlite:{}?mode=rwc", dir.join("d.sqlite").display());
        let mut conn = SqliteConnection::connect(&url).await.unwrap_or_else(|e| {
            unreachable!("{e}");
        });
        conn.execute(
            "CREATE TABLE IF NOT EXISTS orders (id TEXT PRIMARY KEY NOT NULL, total INTEGER NOT \
             NULL, note TEXT, paid BOOLEAN NOT NULL DEFAULT 0)",
        )
        .await
        .ok();
        conn.close().await.ok();
        let queries = BTreeMap::from([
            (
                "get".to_owned(),
                "SELECT id, total, note, paid FROM orders WHERE id = $1".to_owned(),
            ),
            ("broken".to_owned(), "SELECT nope FROM nowhere".to_owned()),
        ]);
        let report = describe_queries_report(&url, &queries)
            .await
            .unwrap_or_default();
        assert!(!report.columns.contains_key("broken"));
        assert!(
            report
                .errors
                .get("broken")
                .is_some_and(|e| e.contains("no such table")),
            "{:?}",
            report.errors
        );
        let get = &report.columns["get"];
        let names: Vec<&str> = get.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "total", "note", "paid"]);
        assert_eq!(get[1].kind, Some("integer"));
        assert_eq!(get[1].nullable, Some(false));
        assert_eq!(get[2].kind, Some("string"));
        assert_ne!(get[2].nullable, Some(false));
        std::fs::remove_dir_all(&dir).ok();
    }
}
