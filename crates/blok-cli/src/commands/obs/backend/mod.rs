//! BLOK's own observability inside `blokctl serve` and `dev` (`blokctl obs add
//! metrics|logging|alerting --backend blok`; BLOK Cloud ADRs 0047 and 0048): the process scrapes
//! itself into `blok-tsdb`, keeps its log lines in `blok-logs`, evaluates `alerts/rules.json`
//! over the metrics, and answers Studio's queries on them.
//!
//! The files live in `.blok/observability/` (`BLOK_OBSERVABILITY_DIR` moves them, to a volume in
//! production). One process owns the folder: a second one on it waits for the lock and answers
//! 503 meanwhile, so a rolling restart hands the files over without two writers.

mod alerts;
mod logs;
mod metrics;

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use blok_server::studio_api::observability::Answer;
use serde_json::json;

pub use alerts::{AlertLoop, AlertLoopParts};
pub use logs::LogBackend;
pub(crate) use logs::line_row;
pub use metrics::MetricStore;

/// The tenant every series and line of one app's process belongs to: the stores are built for
/// many teams, and an app has one.
const TEAM: &str = "default";

/// The folder of the stores: `BLOK_OBSERVABILITY_DIR`, else `.blok/observability`.
pub(super) fn data_dir(project_dir: &Path, configured: Option<String>) -> PathBuf {
    configured.map_or_else(
        || project_dir.join(".blok/observability"),
        |dir| project_dir.join(dir),
    )
}

/// Creates `<root>/<name>` and takes its lock (`Ok(None)`: another process holds it). The
/// folder ignores itself in git.
fn lock_dir(root: &Path, name: &str) -> std::io::Result<Option<(PathBuf, File)>> {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir)?;
    let ignore = root.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(ignore, "*\n")?;
    }
    let file = File::create(root.join(format!("{name}.lock")))?;
    match file.try_lock() {
        Ok(()) => Ok(Some((dir, file))),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

/// What a store answers until it is open: it is being recovered, or another process has it.
fn not_open(what: &str) -> Answer {
    let error = format!("The {what} store is not open yet, or another process holds its folder.");
    Answer {
        status: 503,
        body: json!({ "status": "error", "errorType": "unavailable", "error": error }).to_string(),
    }
}

fn now_ms() -> i64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

/// This replica's name: what tells its series and lines from another's.
fn instance() -> String {
    ["CONTAINER_APP_REPLICA_NAME", "HOSTNAME"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "localhost".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_has_one_owner_and_ignores_itself() {
        let root = tempfile::tempdir().unwrap();
        let first = lock_dir(root.path(), "metrics").unwrap();
        assert!(first.is_some());
        assert!(lock_dir(root.path(), "metrics").unwrap().is_none());
        assert!(lock_dir(root.path(), "logs").unwrap().is_some());
        drop(first);
        assert!(lock_dir(root.path(), "metrics").unwrap().is_some());
        let ignore = std::fs::read_to_string(root.path().join(".gitignore")).unwrap();
        assert_eq!(ignore, "*\n");
    }

    #[test]
    fn the_folder_can_move_to_a_volume() {
        let app = Path::new("/app");
        assert_eq!(data_dir(app, None), app.join(".blok/observability"));
        assert_eq!(
            data_dir(app, Some("/data/obs".to_owned())),
            Path::new("/data/obs")
        );
    }
}
