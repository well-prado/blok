//! `blokctl db seed|reset`: fill and wipe the dev database (`.blok/dev.sqlite`) only. Seeds are
//! `seeds/*.sql`, run in name order, each in one transaction, after the migrations.

use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory};
use blok_store_sql::SqlStore;

use crate::project::cli_io;

const SEEDS: &str = "seeds";

fn dev_db(project_dir: &Path) -> PathBuf {
    project_dir.join(".blok").join("dev.sqlite")
}

/// `seed` and `reset` touch the dev database alone: a `DATABASE_URL` in the shell is most likely a
/// real one, so it stops them instead of being ignored in silence.
fn refuse_configured_database() -> Result<(), BlokError> {
    match std::env::var("DATABASE_URL") {
        Ok(url) if !url.trim().is_empty() => Err(BlokError::new(
            "db_not_dev",
            "DATABASE_URL is set: `blokctl db seed|reset` only touch the dev database \
             (.blok/dev.sqlite). Unset it to work on that one; seed another database with \
             its own tools."
                .to_owned(),
            "cli.db",
            ErrorCategory::Configuration,
        )),
        _ => Ok(()),
    }
}

/// The seed files in name order (`seeds/0001_users.sql`, ...); every `.sql` file there is one.
pub(crate) fn seed_files(project_dir: &Path) -> Result<Vec<(String, String)>, BlokError> {
    let entries = match std::fs::read_dir(project_dir.join(SEEDS)) {
        Ok(entries) => entries,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(cli_io("read seeds/", &err)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| cli_io("read seeds/", &e))?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') || path.extension().is_none_or(|e| e != "sql") {
            continue;
        }
        let sql = std::fs::read_to_string(&path).map_err(|e| cli_io(name, &e))?;
        files.push((name.to_owned(), sql));
    }
    files.sort();
    Ok(files)
}

async fn open_dev(project_dir: &Path) -> Result<SqlStore, BlokError> {
    let path = dev_db(project_dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| cli_io("mkdir .blok", &e))?;
    }
    let store = SqlStore::connect(&format!("sqlite://{}?mode=rwc", path.display())).await?;
    if let Err(err) = crate::commands::migrate::apply(&store, project_dir).await {
        store.close().await;
        return Err(err);
    }
    Ok(store)
}

async fn run_seeds(store: &SqlStore, project_dir: &Path) -> Result<Vec<String>, BlokError> {
    let mut ran = Vec::new();
    for (name, sql) in seed_files(project_dir)? {
        store.run_script(&format!("seeds/{name}"), &sql).await?;
        ran.push(name);
    }
    Ok(ran)
}

fn seeded(ran: &[String]) -> String {
    if ran.is_empty() {
        "No seeds: put SQL files in seeds/ (seeds/0001_users.sql), run in name order.\n".to_owned()
    } else {
        format!("Seeded .blok/dev.sqlite:\n  {}\n", ran.join("\n  "))
    }
}

/// `blokctl db seed`: applies pending migrations, then runs every seed file.
pub async fn cmd_db_seed(project_dir: &Path) -> Result<String, BlokError> {
    refuse_configured_database()?;
    let store = open_dev(project_dir).await?;
    let ran = run_seeds(&store, project_dir).await;
    store.close().await;
    Ok(seeded(&ran?))
}

/// `blokctl db reset [--no-seed]`: deletes `.blok/dev.sqlite` (runs, queues and app tables),
/// recreates it with the migrations, then runs the seeds.
pub async fn cmd_db_reset(project_dir: &Path, no_seed: bool) -> Result<String, BlokError> {
    refuse_configured_database()?;
    let path = dev_db(project_dir);
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let file = PathBuf::from(format!("{}{suffix}", path.display()));
        match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(cli_io(&format!("remove {}", file.display()), &err)),
        }
    }
    let store = open_dev(project_dir).await?;
    let ran = if no_seed {
        Ok(Vec::new())
    } else {
        run_seeds(&store, project_dir).await
    };
    store.close().await;
    let ran = ran?;
    let mut out = "Reset .blok/dev.sqlite and applied the migrations.\n".to_owned();
    if !no_seed {
        out.push_str(&seeded(&ran));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{cmd_db_reset, cmd_db_seed};

    fn project() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "blok-db-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("migrations")).unwrap();
        std::fs::create_dir_all(dir.join("seeds")).unwrap();
        std::fs::write(
            dir.join("migrations/0001_notes.sql"),
            "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL UNIQUE);",
        )
        .unwrap();
        dir
    }

    async fn count(dir: &std::path::Path) -> i64 {
        use blok_engine::{SqlGateway, SqlStatement};
        let path = dir.join(".blok/dev.sqlite");
        let store = blok_store_sql::SqlStore::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        let out = store
            .run(&[SqlStatement {
                sql: "SELECT COUNT(*) AS n FROM notes".to_owned(),
                params: Vec::new(),
                expect: None,
            }])
            .await
            .unwrap();
        store.close().await;
        out[0].rows[0]["n"].as_i64().unwrap()
    }

    #[tokio::test]
    async fn seed_fills_reset_wipes_and_a_failing_seed_leaves_nothing() {
        // SAFETY of the env read: no test in this crate sets DATABASE_URL.
        if std::env::var("DATABASE_URL").is_ok() {
            return;
        }
        let dir = project();
        std::fs::write(
            dir.join("seeds/0001_notes.sql"),
            "INSERT INTO notes (body) VALUES ('a'); INSERT INTO notes (body) VALUES ('b');",
        )
        .unwrap();
        let out = cmd_db_seed(&dir).await.unwrap();
        assert!(out.contains("0001_notes.sql"), "{out}");
        assert_eq!(count(&dir).await, 2);
        // A second seed breaks the unique rule halfway: its transaction leaves nothing.
        std::fs::write(
            dir.join("seeds/0002_more.sql"),
            "INSERT INTO notes (body) VALUES ('c'); INSERT INTO notes (body) VALUES ('a');",
        )
        .unwrap();
        assert_eq!(cmd_db_seed(&dir).await.unwrap_err().code, "script_failed");
        std::fs::remove_file(dir.join("seeds/0002_more.sql")).unwrap();
        cmd_db_reset(&dir, true).await.unwrap();
        assert_eq!(count(&dir).await, 0);
        cmd_db_reset(&dir, false).await.unwrap();
        assert_eq!(count(&dir).await, 2);
    }
}
