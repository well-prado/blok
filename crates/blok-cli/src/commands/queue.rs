//! `blokctl queue ls | dead | retry`: what the app's queues hold, its dead letters, and putting a
//! dead letter back (queue model 2, ADR 0051). They read the database `migrate` reads: `--db`,
//! else `DATABASE_URL`, else `.blok/dev.sqlite`.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;
use blok_engine::{DeadLetter, DispatchStore, QueueStats};
use serde_json::json;

use super::migrate::open;

/// How many dead letters `queue dead` lists when not told.
pub const DEAD_LIMIT: u32 = 50;

/// `blokctl queue ls [--db <url>] [--json]`.
pub async fn cmd_queue_ls(
    project_dir: &Path,
    db: Option<&str>,
    as_json: bool,
) -> Result<String, BlokError> {
    let (store, label) = open(project_dir, db).await?;
    let stats = store.queue_stats(now_ms()).await;
    store.close().await;
    let stats = stats?;
    if as_json {
        return Ok(format!("{}\n", json!({ "queues": stats })));
    }
    Ok(render_stats(&label, &stats))
}

fn render_stats(label: &str, stats: &[QueueStats]) -> String {
    if stats.is_empty() {
        return format!("No queued jobs ({label}).\n");
    }
    let mut out = format!("Queues ({label}):\n");
    let _ = writeln!(
        out,
        "  {:<24} {:>7} {:>7} {:>7} {:>6}  oldest ready",
        "QUEUE", "READY", "DELAYED", "RUNNING", "DEAD"
    );
    for q in stats {
        let oldest = q
            .oldest_ready_ms
            .map_or_else(|| "-".to_owned(), |ms| format!("{}s", ms / 1_000));
        let _ = writeln!(
            out,
            "  {:<24} {:>7} {:>7} {:>7} {:>6}  {oldest}",
            q.queue, q.ready, q.delayed, q.running, q.dead
        );
    }
    out
}

/// `blokctl queue dead [<queue>] [--limit N] [--db <url>] [--json]`.
pub async fn cmd_queue_dead(
    project_dir: &Path,
    queue: Option<&str>,
    (limit, db, as_json): (u32, Option<&str>, bool),
) -> Result<String, BlokError> {
    let (store, label) = open(project_dir, db).await?;
    let dead = store.dead_letters(queue, limit).await;
    store.close().await;
    let dead = dead?;
    if as_json {
        return Ok(format!("{}\n", json!({ "dead": dead })));
    }
    Ok(render_dead(&label, &dead))
}

fn render_dead(label: &str, dead: &[DeadLetter]) -> String {
    if dead.is_empty() {
        return format!("No dead letters ({label}).\n");
    }
    let mut out = format!("Dead letters ({label}), newest first:\n");
    for d in dead {
        let error = d
            .error
            .as_ref()
            .and_then(|e| e.get("code"))
            .and_then(|c| c.as_str())
            .unwrap_or("-");
        let _ = writeln!(
            out,
            "  {}  queue {}  {}  after {} attempt(s)  error {error}",
            d.item.id,
            d.item.queue,
            d.reason.as_str(),
            d.item.attempts
        );
    }
    out.push_str(
        "Put one back with `blokctl queue retry <id>`, or all of a queue with `--all <queue>`.\n",
    );
    out
}

/// `blokctl queue retry <id>... | --all <queue> [--db <url>]`: each dead letter goes back on its
/// queue as a new job (attempts 0, due now).
pub async fn cmd_queue_retry(
    project_dir: &Path,
    ids: &[String],
    all: Option<&str>,
    db: Option<&str>,
) -> Result<String, BlokError> {
    if ids.is_empty() && all.is_none() {
        return Err(BlokError::invalid_input(
            "Name the dead letters to retry, or `--all <queue>`.",
            "cli.queue",
        ));
    }
    let (store, label) = open(project_dir, db).await?;
    let result = retry(&store, ids, all).await;
    store.close().await;
    let (back, missing) = result?;
    let mut out = format!("{back} dead letter(s) back on their queue ({label}).\n");
    if !missing.is_empty() {
        let _ = writeln!(
            out,
            "Not found among the dead letters: {}",
            missing.join(", ")
        );
    }
    Ok(out)
}

async fn retry(
    store: &blok_store_sql::SqlStore,
    ids: &[String],
    all: Option<&str>,
) -> Result<(usize, Vec<String>), BlokError> {
    let mut wanted: Vec<String> = ids.to_vec();
    if let Some(queue) = all {
        let dead = store.dead_letters(Some(queue), u32::MAX).await?;
        wanted.extend(dead.into_iter().map(|d| d.item.id));
    }
    let now = now_ms();
    let (mut back, mut missing) = (0, Vec::new());
    for id in wanted {
        if store.redrive(&id, now).await? {
            back += 1;
        } else {
            missing.push(id);
        }
    }
    Ok((back, missing))
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
