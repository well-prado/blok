//! `blokctl cancel <run id> | --key <key> --reason "..."`: stops a run and the runs it started
//! (BLOK-416). It writes the request in the database `migrate` reads; whoever holds the run stops
//! it, and a worker (`serve --workers`) undoes the steps of one nobody holds.

use std::path::Path;

use blok_domain::BlokError;
use blok_engine::{CancelledRun, RunCancel, RunJournal, RunStatus, SignalTarget};
use serde_json::json;

use super::migrate::open;
use super::queue::now_ms;

/// Who the run says asked, for a request from the terminal.
const BY: &str = "blokctl";

/// What the command was given.
#[derive(Debug)]
pub struct Ask<'a> {
    pub run: Option<&'a str>,
    pub key: Option<&'a str>,
    pub reason: &'a str,
    pub undo: bool,
}

pub async fn cmd_cancel(
    project_dir: &Path,
    ask: Ask<'_>,
    db: Option<&str>,
    as_json: bool,
) -> Result<String, BlokError> {
    let bad = |message: &str| Err(BlokError::invalid_input(message, "cli.cancel"));
    let target = match (ask.run, ask.key) {
        (Some(id), None) => SignalTarget::Run(id.to_owned()),
        (None, Some(key)) => SignalTarget::Key(key.to_owned()),
        _ => return bad("Name the run to cancel, or `--key <key>`."),
    };
    if ask.reason.trim().is_empty() {
        return bad("Say why with `--reason \"...\"`: it is kept on the run.");
    }
    let cancel = RunCancel {
        reason: ask.reason.to_owned(),
        by: Some(BY.to_owned()),
        at_ms: now_ms(),
        undo: ask.undo,
    };
    let (store, label) = open(project_dir, db).await?;
    let reached = store.cancel_run(&target, &cancel, false).await;
    store.close().await;
    render(&target, &reached?, &label, as_json)
}

fn render(
    target: &SignalTarget,
    reached: &[CancelledRun],
    label: &str,
    as_json: bool,
) -> Result<String, BlokError> {
    let (run, children) = reached
        .split_first()
        .ok_or_else(|| target.not_cancellable())?;
    let (id, status) = (&run.run_id, run.status);
    if !run.stops() {
        return Err(run.not_going());
    }
    let ended = status == RunStatus::Cancelled;
    if as_json {
        let status = if ended { "cancelled" } else { "cancelling" };
        let children: Vec<&str> = children.iter().map(|run| run.run_id.as_str()).collect();
        let answer = json!({ "run": id, "status": status, "children": children });
        return Ok(format!("{answer}\n"));
    }
    let what = match status {
        RunStatus::Cancelled => "is cancelled",
        RunStatus::Running => "stops before its next step",
        _ => "ends once a worker (`serve --workers`) takes it",
    };
    let with = match children.len() {
        0 => String::new(),
        n => format!(", with {n} run(s) it started"),
    };
    Ok(format!("Run {id} {what}{with} ({label}).\n"))
}
