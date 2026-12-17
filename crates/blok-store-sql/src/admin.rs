//! A Postgres admin login outside Blok's schema: the statements a platform runs before an app's own
//! store exists (CREATE ROLE, CREATE DATABASE, GRANT). It opens no pool and runs no migrations.

use blok_domain::{BlokError, ErrorCategory};
use sqlx::postgres::{PgConnectOptions, PgConnection, PgSslMode};
use sqlx::{AssertSqlSafe, ConnectOptions as _, Connection as _};

/// One TLS connection to a database as an administrator.
#[derive(Debug)]
pub struct PgAdmin {
    conn: PgConnection,
}

impl PgAdmin {
    /// Connects with TLS required (managed servers refuse anything else).
    pub async fn connect(
        host: &str,
        user: &str,
        password: &str,
        database: &str,
    ) -> Result<Self, BlokError> {
        PgConnectOptions::new()
            .host(host)
            .port(5432)
            .username(user)
            .password(password)
            .database(database)
            .ssl_mode(PgSslMode::Require)
            .connect()
            .await
            .map(|conn| Self { conn })
            .map_err(|e| admin_error(format!("connect to {database} on {host}: {e}")))
    }

    /// Whether `query` (with one `$1` text parameter) returns a row.
    pub async fn exists(&mut self, query: &'static str, value: &str) -> Result<bool, BlokError> {
        sqlx::query(query)
            .bind(value)
            .fetch_optional(&mut self.conn)
            .await
            .map(|row| row.is_some())
            .map_err(|e| admin_error(format!("{query}: {e}")))
    }

    /// Runs one statement built by the caller from identifiers it has checked. The statement
    /// may hold a password, so only its first two words reach an error message.
    pub async fn execute(&mut self, statement: String) -> Result<(), BlokError> {
        let head = statement
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        sqlx::query(AssertSqlSafe(statement))
            .execute(&mut self.conn)
            .await
            .map(drop)
            .map_err(|e| admin_error(format!("{head}: {e}")))
    }

    pub async fn close(self) {
        let _ = self.conn.close().await;
    }
}

fn admin_error(message: String) -> BlokError {
    BlokError::new(
        "store_sql_admin_error",
        message,
        "store.sql",
        ErrorCategory::Dependency,
    )
}
