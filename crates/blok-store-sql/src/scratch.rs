//! A throwaway Postgres database for one test bench (`blokctl test --db`): created empty next to
//! the database the URL names, handed out by URL, and dropped with every connection to it.

use blok_domain::{BlokError, ErrorCategory};
use sqlx::postgres::PgConnection;
use sqlx::{AssertSqlSafe, Connection as _};

/// A fresh database on the server of an admin URL.
#[derive(Debug)]
pub struct ScratchDatabase {
    admin_url: String,
    name: String,
    url: String,
}

impl ScratchDatabase {
    /// Creates the empty database `name` (letters, digits and `_` only) on the server
    /// `admin_url` reaches; the login needs CREATEDB.
    pub async fn create(admin_url: &str, name: &str) -> Result<Self, BlokError> {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(scratch_error(format!("bad scratch database name {name}")));
        }
        let url = with_database(admin_url, name)?;
        run(admin_url, format!("CREATE DATABASE \"{name}\"")).await?;
        Ok(Self {
            admin_url: admin_url.to_owned(),
            name: name.to_owned(),
            url,
        })
    }

    /// The URL of the new database (the admin URL with its database swapped).
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Drops the database, closing any connection still open to it.
    pub async fn drop_database(self) -> Result<(), BlokError> {
        let statement = format!("DROP DATABASE IF EXISTS \"{}\" WITH (FORCE)", self.name);
        run(&self.admin_url, statement).await
    }
}

async fn run(admin_url: &str, statement: String) -> Result<(), BlokError> {
    let head = statement
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    let mut conn = PgConnection::connect(admin_url)
        .await
        .map_err(|e| scratch_error(format!("connect for {head}: {e}")))?;
    let outcome = sqlx::query(AssertSqlSafe(statement))
        .execute(&mut conn)
        .await
        .map(drop)
        .map_err(|e| scratch_error(format!("{head}: {e}")));
    let _ = conn.close().await;
    outcome
}

/// `postgres://user@host:5432/app?sslmode=disable` with `app` replaced by `name` (added when the
/// URL names no database).
pub(crate) fn with_database(url: &str, name: &str) -> Result<String, BlokError> {
    let Some(rest) = url
        .strip_prefix("postgres://")
        .or_else(|| url.strip_prefix("postgresql://"))
    else {
        return Err(scratch_error(
            "a test database is a postgres:// URL".to_owned(),
        ));
    };
    let scheme = &url[..url.len() - rest.len()];
    let (before_query, query) = rest
        .split_once('?')
        .map_or((rest, None), |(a, q)| (a, Some(q)));
    let authority = before_query
        .split_once('/')
        .map_or(before_query, |(a, _)| a);
    let query = query.map(|q| format!("?{q}")).unwrap_or_default();
    Ok(format!("{scheme}{authority}/{name}{query}"))
}

fn scratch_error(message: String) -> BlokError {
    BlokError::new(
        "test_database_error",
        message,
        "store.sql",
        ErrorCategory::Dependency,
    )
}

#[cfg(test)]
mod tests {
    use super::with_database;

    #[test]
    fn swaps_only_the_database() {
        let swap = |url: &str| with_database(url, "t1").map_err(|e| e.message);
        assert_eq!(
            swap("postgres://u:p@h:5432/app?sslmode=disable"),
            Ok("postgres://u:p@h:5432/t1?sslmode=disable".to_owned())
        );
        assert_eq!(swap("postgresql://h"), Ok("postgresql://h/t1".to_owned()));
        assert_eq!(
            swap("postgres://h/?x=1"),
            Ok("postgres://h/t1?x=1".to_owned())
        );
        assert!(swap("sqlite://x.db").is_err());
    }
}
