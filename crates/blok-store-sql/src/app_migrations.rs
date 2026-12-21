//! App migrations (ADR 0029): a project's `migrations/NNNN_name.sql` files, applied once each in
//! name order, each in its own transaction under the schema lock, and recorded in
//! `blok_schema_migrations` with scope `app` and the file's checksum.

use blok_domain::{BlokError, ErrorCategory};
use sqlx::AssertSqlSafe;
use sqlx::{Executor, Row};

use crate::store::{SqlStore, map_sql_err, now_ms, to_i64};

/// The control table's scope for a project's own migrations.
pub const APP_SCOPE: &str = "app";

/// One migration file of the project, as the caller read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppMigration {
    pub version: i64,
    /// The file name, e.g. `0001_create_payments.sql`.
    pub name: String,
    pub sql: String,
    /// Identifies the file's content; a different value for an applied version stops the boot.
    pub checksum: String,
}

impl AppMigration {
    /// Whether this file's SQL runs on the database: `NNNN_name.postgres.sql` only on Postgres,
    /// `NNNN_name.sqlite.sql` only on SQLite, any other file on both. On the other database such
    /// a file is recorded as applied with nothing run, so the numbers stay one sequence.
    pub fn runs_on(&self, postgres: bool) -> bool {
        if self.name.ends_with(".postgres.sql") {
            postgres
        } else if self.name.ends_with(".sqlite.sql") {
            !postgres
        } else {
            true
        }
    }
}

/// A migration the database recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    pub version: i64,
    pub name: String,
    pub checksum: Option<String>,
    pub applied_at_ms: i64,
}

/// How long a migration on Postgres waits for a table lock before it fails: an `ALTER TABLE`
/// queued behind a long query blocks every query on that table while it waits.
const LOCK_TIMEOUT: &str = "SET LOCAL lock_timeout = '10s'";

impl SqlStore {
    /// The app migrations this database recorded, by version.
    pub async fn applied_app_migrations(&self) -> Result<Vec<AppliedMigration>, BlokError> {
        let rows = sqlx::query(
            "SELECT version, name, checksum, applied_at_ms FROM blok_schema_migrations
             WHERE scope = $1 ORDER BY version",
        )
        .bind(APP_SCOPE)
        .fetch_all(&mut *self.conn().await?)
        .await
        .map_err(|e| map_sql_err("migrate.app.list", &e))?;
        rows.iter()
            .map(|row| {
                Ok(AppliedMigration {
                    version: row.try_get("version")?,
                    name: row.try_get("name")?,
                    checksum: row.try_get("checksum")?,
                    applied_at_ms: row.try_get("applied_at_ms")?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(|e| map_sql_err("migrate.app.list.row", &e))
    }

    /// Applies the files this database has not recorded, in the order given, and returns the
    /// names it applied. Nothing is applied when an applied file changed. A version recorded with
    /// no file (a newer release migrated first) is left alone, as host migrations are.
    pub async fn apply_app_migrations(
        &self,
        files: &[AppMigration],
    ) -> Result<Vec<String>, BlokError> {
        let applied = self.applied_app_migrations().await?;
        for file in files {
            if let Some(done) = applied.iter().find(|a| a.version == file.version) {
                check_unchanged(file, done.checksum.as_deref())?;
            }
        }
        let mut ran = Vec::new();
        for file in files {
            if !applied.iter().any(|a| a.version == file.version) && self.apply_app(file).await? {
                ran.push(file.name.clone());
            }
        }
        Ok(ran)
    }

    /// Runs one file and records it in one transaction under the schema lock; `false` when
    /// another replica applied it while this one waited for the lock.
    async fn apply_app(&self, file: &AppMigration) -> Result<bool, BlokError> {
        let err = |e: sqlx::Error| map_sql_err("migrate.app", &e);
        let mut conn = self.conn().await?;
        let mut tx = self.begin_schema_tx(&mut conn).await?;
        let recorded: Option<Option<String>> = sqlx::query_scalar(
            "SELECT checksum FROM blok_schema_migrations WHERE scope = $1 AND version = $2",
        )
        .bind(APP_SCOPE)
        .bind(file.version)
        .fetch_optional(&mut *tx)
        .await
        .map_err(err)?;
        if let Some(checksum) = recorded {
            check_unchanged(file, checksum.as_deref())?;
            return Ok(false);
        }
        if self.is_postgres {
            sqlx::query(LOCK_TIMEOUT)
                .execute(&mut *tx)
                .await
                .map_err(err)?;
        }
        // `raw_sql`: a file holds several statements; Postgres runs them as one simple query.
        // Through `Executor` itself: `RawSql::execute`'s future is not `Send`.
        if file.runs_on(self.is_postgres) {
            Executor::execute(&mut *tx, sqlx::raw_sql(AssertSqlSafe(file.sql.as_str())))
                .await
                .map_err(|e| failed(file, &e))?;
        }
        sqlx::query(
            "INSERT INTO blok_schema_migrations (scope, version, name, applied_at_ms, checksum)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(APP_SCOPE)
        .bind(file.version)
        .bind(&file.name)
        .bind(to_i64(now_ms()))
        .bind(&file.checksum)
        .execute(&mut *tx)
        .await
        .map_err(err)?;
        tx.commit().await.map_err(err)?;
        Ok(true)
    }
}

impl SqlStore {
    /// Runs a file of several statements (a seed) in one transaction: all of it or none.
    pub async fn run_script(&self, origin: &str, sql: &str) -> Result<(), BlokError> {
        let fail = |e: &sqlx::Error| {
            BlokError::new(
                "script_failed",
                format!("{origin} failed and was rolled back: {e}"),
                "store.sql.script",
                ErrorCategory::Configuration,
            )
        };
        let mut conn = self.conn().await?;
        let mut tx = sqlx::Connection::begin(&mut *conn)
            .await
            .map_err(|e| fail(&e))?;
        Executor::execute(&mut *tx, sqlx::raw_sql(AssertSqlSafe(sql)))
            .await
            .map_err(|e| fail(&e))?;
        tx.commit().await.map_err(|e| fail(&e))
    }
}

fn check_unchanged(file: &AppMigration, recorded: Option<&str>) -> Result<(), BlokError> {
    if recorded == Some(file.checksum.as_str()) {
        return Ok(());
    }
    Err(BlokError::new(
        "migration_changed",
        format!(
            "migrations/{} was applied with checksum {}, and the file now has {}. An applied \
             migration never changes: restore the file and put the change in a new migration \
             (`blokctl migrate new <name>`).",
            file.name,
            recorded.unwrap_or("(none)"),
            file.checksum
        ),
        "store.sql.migrate",
        ErrorCategory::Configuration,
    ))
}

fn failed(file: &AppMigration, err: &sqlx::Error) -> BlokError {
    BlokError::new(
        "migration_failed",
        format!(
            "migrations/{} failed and was rolled back, so nothing of it was applied: {err}",
            file.name
        ),
        "store.sql.migrate",
        ErrorCategory::Configuration,
    )
}
