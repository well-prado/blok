//! `blokctl migrate status|up|new` and the app migrations `serve` and `dev` apply at boot
//! (ADR 0029): `migrations/NNNN_name.sql`, applied once each in name order.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use blok_domain::{BlokError, ErrorCategory};
use blok_store_sql::{AppMigration, SqlStore};
use sha2::{Digest, Sha256};

use crate::commands::dev::resolve_db_dsn;
use crate::project::{cli_io, sanitize_slug};

const DIR: &str = "migrations";

fn invalid(code: &str, message: String) -> BlokError {
    BlokError::new(code, message, "cli.migrate", ErrorCategory::Configuration)
}

/// The project's migrations in name order. Every `.sql` file in `migrations/` is one, named
/// `NNNN_name.sql`; name order must be number order.
pub(crate) fn load(project_dir: &Path) -> Result<Vec<AppMigration>, BlokError> {
    let entries = match std::fs::read_dir(project_dir.join(DIR)) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(cli_io("read migrations/", &err)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| cli_io("read migrations/", &e))?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let sql_file = path.extension().is_some_and(|ext| ext == "sql");
        if name.starts_with('.') || !sql_file || !path.is_file() {
            continue;
        }
        let sql = std::fs::read_to_string(&path).map_err(|e| cli_io(name, &e))?;
        files.push(AppMigration {
            version: version_of(name)?,
            name: name.to_owned(),
            checksum: checksum(&sql),
            sql,
        });
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    for pair in files.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if a.version >= b.version {
            return Err(invalid(
                "migration_order",
                format!(
                    "migrations/{} and migrations/{} {}",
                    a.name,
                    b.name,
                    if a.version == b.version {
                        "share one number: give each file its own"
                    } else {
                        "sort by name against their numbers: pad numbers to one width (0009, 0010)"
                    }
                ),
            ));
        }
    }
    Ok(files)
}

fn version_of(name: &str) -> Result<i64, BlokError> {
    let parsed = name.split_once('_').and_then(|(digits, rest)| {
        let named = rest.len() > ".sql".len();
        let numeric = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
        (named && numeric).then(|| digits.parse().ok()).flatten()
    });
    parsed.ok_or_else(|| {
        invalid(
            "migration_name",
            format!("migrations/{name} is not named NNNN_name.sql (e.g. 0001_create_payments.sql)"),
        )
    })
}

/// SHA-256 of the file with CRLF read as LF, so a checkout on Windows matches one on Linux.
pub(crate) fn checksum(sql: &str) -> String {
    let digest = Sha256::digest(sql.replace("\r\n", "\n").as_bytes());
    digest
        .iter()
        .fold(String::from("sha256:"), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Whether a file holds only comments and blank lines: `migrate new` writes one, and applying it
/// before its statements are written would record it empty.
fn has_no_sql(sql: &str) -> bool {
    sql.lines()
        .map(|line| line.split_once("--").map_or(line, |(code, _)| code))
        .all(|code| code.trim().is_empty())
}

/// The migrations, in order, when the host can apply them: named and numbered well, none empty.
pub(crate) fn checked(project_dir: &Path) -> Result<Vec<AppMigration>, BlokError> {
    let files = load(project_dir)?;
    if let Some(empty) = files.iter().find(|f| has_no_sql(&f.sql)) {
        return Err(invalid(
            "migration_empty",
            format!(
                "migrations/{} holds no SQL yet: write its statements, or delete the file",
                empty.name
            ),
        ));
    }
    Ok(files)
}

/// Applies the pending migrations and returns their names.
pub(crate) async fn apply(store: &SqlStore, project_dir: &Path) -> Result<Vec<String>, BlokError> {
    store.apply_app_migrations(&checked(project_dir)?).await
}

/// `serve` and `dev`: applies the pending migrations before serving; any failure stops the boot.
pub(crate) async fn apply_at_boot(store: &SqlStore, project_dir: &Path) -> Result<(), BlokError> {
    let files = checked(project_dir)?;
    let postgres = store.is_postgres();
    let ran = store.apply_app_migrations(&files).await?;
    let idle = |name: &String| {
        files
            .iter()
            .any(|f| f.name == *name && !f.runs_on(postgres))
    };
    let (other, ran): (Vec<_>, Vec<_>) = ran.into_iter().partition(idle);
    if !ran.is_empty() {
        eprintln!("blok: applied migrations {}", ran.join(", "));
    }
    if !other.is_empty() && !postgres {
        eprintln!(
            "blok: {} migration(s) are for Postgres only and did nothing here: {}. An app that \
             needs their tables starts with --db postgres://user@host/name.",
            other.len(),
            other.join(", ")
        );
    }
    Ok(())
}

/// Modification time and size of every file in `migrations/`.
fn scan(project_dir: &Path) -> Vec<(PathBuf, u64, Option<SystemTime>)> {
    let mut files: Vec<_> = std::fs::read_dir(project_dir.join(DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            Some((entry.path(), meta.len(), meta.modified().ok()))
        })
        .collect();
    files.sort();
    files
}

/// `dev`: applies a new migration once its file settles (two scans in a row agree, as the
/// handler reloader waits). A failure is printed and the server keeps serving.
pub(crate) fn watch(store: Arc<SqlStore>, project_dir: PathBuf) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut seen = scan(&project_dir);
        let mut settling = false;
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let now = scan(&project_dir);
            if now != seen {
                (seen, settling) = (now, true);
            } else if std::mem::take(&mut settling)
                && let Err(err) = apply_at_boot(&store, &project_dir).await
            {
                eprintln!(
                    "blok: migrations not applied\nerror [{}]: {}",
                    err.code, err.message
                );
            }
        }
    })
}

/// The database `migrate` works on: `--db`, else `DATABASE_URL`, else `.blok/dev.sqlite`, as
/// `serve` picks it.
pub(crate) async fn open(
    project_dir: &Path,
    db: Option<&str>,
) -> Result<(SqlStore, String), BlokError> {
    let env = std::env::var("DATABASE_URL").ok();
    let (dsn, label) = resolve_db_dsn(project_dir, db.or(env.as_deref()))?;
    Ok((SqlStore::connect(&dsn).await?, label))
}

/// `blokctl migrate up [--db <url>]`.
pub async fn cmd_migrate_up(project_dir: &Path, db: Option<&str>) -> Result<String, BlokError> {
    let (store, label) = open(project_dir, db).await?;
    let ran = apply(&store, project_dir).await;
    store.close().await;
    let ran = ran?;
    Ok(if ran.is_empty() {
        format!("No pending migrations ({label}).\n")
    } else {
        format!("Applied to {label}:\n  {}\n", ran.join("\n  "))
    })
}

/// `blokctl migrate status [--db <url>]`: each file applied, pending or changed since it was
/// applied, and each applied version with no file here.
pub async fn cmd_migrate_status(project_dir: &Path, db: Option<&str>) -> Result<String, BlokError> {
    let files = load(project_dir)?;
    let (store, label) = open(project_dir, db).await?;
    let applied = store.applied_app_migrations().await;
    store.close().await;
    let applied = applied?;
    let mut out = format!("Migrations ({label}):\n");
    let mut pending = 0;
    for file in &files {
        let state = match applied.iter().find(|a| a.version == file.version) {
            None => {
                pending += 1;
                "pending".to_owned()
            }
            Some(a) if a.checksum.as_deref() == Some(file.checksum.as_str()) => {
                "applied".to_owned()
            }
            Some(_) => {
                "CHANGED since it was applied (blokctl migrate up refuses to run)".to_owned()
            }
        };
        let _ = writeln!(out, "  {:<28} {state}", file.name);
    }
    for gone in applied
        .iter()
        .filter(|a| files.iter().all(|f| f.version != a.version))
    {
        let _ = writeln!(
            out,
            "  {:<28} applied, no file here (a newer release?)",
            gone.name
        );
    }
    let _ = writeln!(out, "{} applied, {pending} pending", applied.len());
    Ok(out)
}

/// `NNNN_<slug>`, with the number after the last file's.
pub(crate) fn next_migration(project_dir: &Path, slug: &str) -> Result<String, BlokError> {
    let existing = load(project_dir)?;
    let next = existing.last().map_or(1, |m| m.version + 1);
    let width = existing
        .last()
        .and_then(|m| m.name.find('_'))
        .unwrap_or(4)
        .max(4);
    Ok(format!("{next:0width$}_{slug}"))
}

/// `blokctl migrate new <name>`: writes `migrations/NNNN_<name>.sql` with the next number.
pub fn cmd_migrate_new(project_dir: &Path, name: &str) -> Result<String, BlokError> {
    let slug = sanitize_slug(name).replace('-', "_");
    if slug.is_empty() {
        return Err(invalid(
            "migration_name",
            format!("\"{name}\" has no letter or digit to name a migration by"),
        ));
    }
    let file = format!("{}.sql", next_migration(project_dir, &slug)?);
    let dir = project_dir.join(DIR);
    std::fs::create_dir_all(&dir).map_err(|e| cli_io("mkdir migrations/", &e))?;
    let body = format!(
        "-- {file}: applied once, in its own transaction, by `blokctl migrate up` and when\n\
         -- `blokctl serve` or `blokctl dev` boots. Once applied it never changes: the next change\n\
         -- goes in a new file (`blokctl migrate new <name>`). Runs on SQLite (dev) and Postgres.\n\n"
    );
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(&file))
        .and_then(|mut f| std::io::Write::write_all(&mut f, body.as_bytes()))
        .map_err(|e| cli_io(&format!("write migrations/{file}"), &e))?;
    Ok(format!("Created migrations/{file}\n"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{checksum, cmd_migrate_new, has_no_sql, load};

    fn project(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "blok-migrate-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        dir
    }

    #[test]
    fn files_load_in_name_order_and_bad_names_or_orders_are_refused() {
        let dir = project("load");
        for name in [
            "0002_b.sql",
            "0010_c.sql",
            "0001_a.sql",
            "README.md",
            ".0003_x.sql",
        ] {
            std::fs::write(dir.join("migrations").join(name), "SELECT 1;").unwrap();
        }
        let names: Vec<_> = load(&dir).unwrap().into_iter().map(|m| m.name).collect();
        assert_eq!(names, ["0001_a.sql", "0002_b.sql", "0010_c.sql"]);
        for (bad, code) in [
            ("9_d.sql", "migration_order"),
            ("0002_again.sql", "migration_order"),
            ("notes.sql", "migration_name"),
            ("0004_.sql", "migration_name"),
        ] {
            let path = dir.join("migrations").join(bad);
            std::fs::write(&path, "SELECT 1;").unwrap();
            assert_eq!(load(&dir).unwrap_err().code, code, "{bad}");
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn new_numbers_after_the_last_file_and_never_overwrites() {
        let dir = project("new");
        assert_eq!(
            cmd_migrate_new(&dir, "Create payments").unwrap(),
            "Created migrations/0001_create_payments.sql\n"
        );
        let created = std::fs::read_to_string(dir.join("migrations/0001_create_payments.sql"));
        assert!(has_no_sql(&created.unwrap()), "a template holds no SQL yet");
        std::fs::write(dir.join("migrations/0007_x.sql"), "SELECT 1;").unwrap();
        assert_eq!(
            cmd_migrate_new(&dir, "refunds").unwrap(),
            "Created migrations/0008_refunds.sql\n"
        );
        assert!(cmd_migrate_new(&dir, "!!").is_err());
    }

    #[test]
    fn checksum_ignores_line_endings_and_comments_are_not_sql() {
        assert_eq!(
            checksum("SELECT 1;\r\nSELECT 2;\r\n"),
            checksum("SELECT 1;\nSELECT 2;\n")
        );
        assert_ne!(checksum("SELECT 1;"), checksum("SELECT 2;"));
        assert!(has_no_sql("-- only a note\n\n   -- another\n"));
        assert!(!has_no_sql(
            "-- note\nCREATE TABLE t (id BIGINT); -- trailing\n"
        ));
    }
}
