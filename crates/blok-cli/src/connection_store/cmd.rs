//! `blokctl connection rotate|versions|destroy|audit` on the `db` connection store (CLOUD-21).
//! They open the database `migrate` would (`--db`, `DATABASE_URL`, `.blok/dev.sqlite`) and the
//! key `serve` would (`BLOK_SECRETS_KEY`; the folder's key file on `.blok/dev.sqlite`).

use std::fmt::Write as _;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use blok_domain::BlokError;
use blok_engine::SqlGateway;
use blok_store_sql::SqlStore;
use serde_json::{Map, Value};

use super::db::{Chain, DbStore};
use super::seal::Keyring;

/// How long a rotated-out version stays `retiring` when `--grace` is not given (ADR 0055).
pub(crate) const DEFAULT_GRACE: Duration = Duration::from_hours(24);

/// Whether a command that got `db` works on the folder's own `.blok/dev.sqlite`, whose key may be
/// the folder's key file.
pub(super) fn on_dev_database(db: Option<&str>) -> bool {
    db.is_none() && std::env::var("DATABASE_URL").map_or(true, |url| url.trim().is_empty())
}

async fn open(project_dir: &Path, db: Option<&str>) -> Result<(DbStore, SqlStore), BlokError> {
    let (store, _) = crate::commands::migrate::open(project_dir, db).await?;
    let keyring = Keyring::for_project(project_dir, on_dev_database(db))?;
    let gateway: Arc<dyn SqlGateway> = Arc::new(store.clone());
    let replica = super::replica_name(&|name| std::env::var(name).ok());
    Ok((DbStore::new(gateway, keyring, replica), store))
}

pub(super) fn actor(given: Option<&str>) -> String {
    given.map_or_else(
        || {
            format!(
                "cli:{}",
                std::env::var("USER").unwrap_or_else(|_| "unknown".to_owned())
            )
        },
        str::to_owned,
    )
}

/// The fields `--from` names: a JSON object in a file, or on stdin for `-`; an object with a
/// `fields` key (as `.blok/connections.secret.json` writes one) gives those.
pub(crate) fn read_fields(from: &str) -> Result<Map<String, Value>, BlokError> {
    let raw = if from == "-" {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text).map_err(|e| {
            BlokError::invalid_input(format!("Reading stdin failed: {e}"), "cli.conn")
        })?;
        text
    } else {
        std::fs::read_to_string(from).map_err(|e| {
            BlokError::invalid_input(format!("Reading {from} failed: {e}"), "cli.conn")
        })?
    };
    let value: Value = serde_json::from_str(&raw)
        .map_err(|e| BlokError::invalid_input(format!("{from} is not JSON: {e}"), "cli.conn"))?;
    let object = value.get("fields").cloned().unwrap_or(value);
    match object {
        Value::Object(map) if !map.is_empty() => Ok(map),
        _ => Err(BlokError::invalid_input(
            format!(
                "{from} must hold a JSON object of the connection's fields, e.g. {{\"apiKey\": \"..\"}}."
            ),
            "cli.conn",
        )),
    }
}

/// `<n>h`, `<n>m`, `<n>s` or `<n>d`.
pub(crate) fn parse_grace(raw: &str) -> Result<Duration, BlokError> {
    let raw = raw.trim();
    let (digits, unit) = raw.split_at(raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len()));
    let n: u64 = digits.parse().map_err(|_| grace_err(raw))?;
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" | "" => n * 3_600,
        "d" => n * 86_400,
        _ => return Err(grace_err(raw)),
    };
    Ok(Duration::from_secs(secs))
}

fn grace_err(raw: &str) -> BlokError {
    BlokError::invalid_input(
        format!("--grace \"{raw}\" is not a duration like 24h, 30m or 0s."),
        "cli.conn",
    )
}

/// `blokctl connection rotate <name> --from <file|-> [--grace 24h]`.
pub async fn cmd_rotate(
    project_dir: &Path,
    name: &str,
    from: &str,
    grace: Option<&str>,
    db: Option<&str>,
    by: Option<&str>,
) -> Result<String, BlokError> {
    let fields = read_fields(from)?;
    let grace = grace.map(parse_grace).transpose()?.unwrap_or(DEFAULT_GRACE);
    let (store, sql) = open(project_dir, db).await?;
    let actor = actor(by);
    let result = async {
        store.sweep(&actor).await?;
        let grace_ms = i64::try_from(grace.as_millis()).unwrap_or(i64::MAX);
        store.rotate(name, &fields, &actor, grace_ms).await
    }
    .await;
    sql.close().await;
    let version = result?;
    Ok(format!(
        "Connection \"{name}\" is at version {version}; the version before stays retiring for {}s, then is retired. Replicas pick it up within their cache age (blok.json connections.cacheSeconds).\n",
        grace.as_secs()
    ))
}

/// `blokctl connection versions <name>`.
pub async fn cmd_versions(
    project_dir: &Path,
    name: &str,
    db: Option<&str>,
) -> Result<String, BlokError> {
    let (store, sql) = open(project_dir, db).await?;
    let result = async {
        store.sweep(&actor(None)).await?;
        store.versions(name).await
    }
    .await;
    sql.close().await;
    let rows = result?;
    if rows.is_empty() {
        return Ok(format!(
            "Connection \"{name}\" has no versions in the db store.\n"
        ));
    }
    let mut out = format!("Connection \"{name}\":\n");
    for row in rows {
        let note = match (row.state.as_str(), row.served) {
            ("destroyed", _) => String::new(),
            (_, false) => "  NOT SERVED: no audited, sealed write made it".to_owned(),
            ("retiring", true) => format!("  until {}", row.retire_at_ms.unwrap_or_default()),
            _ => String::new(),
        };
        let _ = writeln!(
            out,
            "  v{:<4} {:<10} by {} at {}{note}",
            row.version, row.state, row.created_by, row.created_at_ms
        );
    }
    Ok(out)
}

/// `blokctl connection destroy <name> --version <n>`.
pub async fn cmd_destroy(
    project_dir: &Path,
    name: &str,
    version: i64,
    db: Option<&str>,
    by: Option<&str>,
) -> Result<String, BlokError> {
    let (store, sql) = open(project_dir, db).await?;
    let result = store.destroy(name, version, &actor(by)).await;
    sql.close().await;
    result?;
    Ok(format!(
        "Version {version} of \"{name}\" is destroyed: its ciphertext is wiped, its row and audit stay.\n"
    ))
}

/// `blokctl connection audit [--verify] [--limit n]`: the writes and the reads, or the check
/// of both hash chains (an error, so a non-zero exit, when one is broken).
pub async fn cmd_audit(
    project_dir: &Path,
    verify: bool,
    limit: Option<i64>,
    db: Option<&str>,
) -> Result<String, BlokError> {
    let (store, sql) = open(project_dir, db).await?;
    let result = if verify {
        verify_both(&store).await
    } else {
        list_both(&store, limit.unwrap_or(50)).await
    };
    sql.close().await;
    result
}

async fn verify_both(store: &DbStore) -> Result<String, BlokError> {
    let mut out = String::new();
    let mut broken = Vec::new();
    for chain in [Chain::Audit, Chain::Reads] {
        match store.verify(chain).await? {
            Ok(n) => {
                let _ = writeln!(out, "{chain:?}: {n} rows, chain intact");
            }
            Err(why) => broken.push(why),
        }
    }
    if broken.is_empty() {
        return Ok(out);
    }
    Err(BlokError::new(
        "audit_chain_broken",
        format!("The secrets log was tampered with: {}", broken.join("; ")),
        "cli.conn",
        blok_domain::ErrorCategory::Data,
    ))
}

async fn list_both(store: &DbStore, limit: i64) -> Result<String, BlokError> {
    let mut out = String::from("Writes:\n");
    for row in store.rows(Chain::Audit, Some(limit)).await? {
        let _ = writeln!(
            out,
            "  #{} {} {} {} v{} by {}",
            cell(&row, "id"),
            cell(&row, "at_ms"),
            cell(&row, "action"),
            cell(&row, "name"),
            cell(&row, "version"),
            cell(&row, "actor")
        );
    }
    out.push_str("Reads:\n");
    for row in store.rows(Chain::Reads, Some(limit)).await? {
        let _ = writeln!(
            out,
            "  #{} {} {} v{} by {} on {} ({})",
            cell(&row, "id"),
            cell(&row, "at_ms"),
            cell(&row, "name"),
            cell(&row, "version"),
            cell(&row, "reader"),
            cell(&row, "replica"),
            cell(&row, "source")
        );
    }
    Ok(out)
}

fn cell(row: &Map<String, Value>, key: &str) -> String {
    match row.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => "-".to_owned(),
        Some(other) => other.to_string(),
    }
}
