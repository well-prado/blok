//! `blokctl rerun <run id>` (BLOK-417): runs an ended run again with its input, as a new run in the
//! database `migrate` reads. A worker (`serve --workers`, `dev --workers`) takes it, with the
//! connections of the app and not the ones of this terminal.

use std::path::Path;

use blok_domain::BlokError;
use blok_engine::RerunAsk;
use serde_json::{Map, Value, json};

use super::engine_loader::{engine_on, served_database};
use crate::project::BlokProjectConfig;

/// Who the run says asked, for a request from the terminal.
const BY: &str = "blokctl";

/// What the command was given.
#[derive(Debug)]
pub struct Again<'a> {
    pub run: &'a str,
    pub original: bool,
    /// `/body/password=value`, one per value the run no longer keeps.
    pub fill: &'a [String],
    pub key: Option<String>,
    pub dry_run: bool,
}

pub async fn cmd_rerun(
    project_dir: &Path,
    again: Again<'_>,
    db: Option<&str>,
    as_json: bool,
) -> Result<String, BlokError> {
    let ask = RerunAsk {
        key: again.key,
        by: Some(BY.to_owned()),
        original_version: again.original,
        fill: filled(again.fill)?,
        batch: None,
    };
    let project = BlokProjectConfig::load(project_dir)?;
    let served = served_database(db);
    let engine = engine_on(project_dir, &project, served.as_deref(), true)
        .await?
        .engine;
    let run = again.run;
    if again.dry_run {
        let plan = engine.plan_rerun(run, &ask).await?;
        if as_json {
            let answer =
                json!({ "retryOf": run, "missing": plan.missing, "repeats": plan.repeats });
            return Ok(format!("{answer}\n"));
        }
        let missing = plan.missing.iter().map(|place| {
            format!("  Needs {place}, which it no longer keeps: --fill '{place}=...'\n")
        });
        let missing: String = missing.collect();
        let again = repeats(&plan.repeats);
        return Ok(format!("Run {run} would run again.\n{again}{missing}"));
    }
    if !as_json {
        // Said before there is a new run, which a worker may take at once.
        let plan = engine.plan_rerun(run, &ask).await?;
        eprint!("{}", repeats(&plan.repeats));
    }
    let new = engine.rerun(run, &ask, false).await?;
    let id = &new.record.run_id;
    if as_json {
        let answer = json!({ "runId": id, "retryOf": run, "created": new.created,
            "repeats": new.repeats });
        return Ok(format!("{answer}\n"));
    }
    if !new.created {
        return Ok(format!("Run {id} already runs {run} again: same --key.\n"));
    }
    Ok(format!(
        "Run {id} runs {run} again once a worker (`serve --workers`) takes it.\n"
    ))
}

fn repeats(steps: &[String]) -> String {
    match steps {
        [] => String::new(),
        steps => format!("  These steps act again: {}\n", steps.join(", ")),
    }
}

/// A value is read as JSON when it is JSON, else as text.
fn filled(pairs: &[String]) -> Result<Map<String, Value>, BlokError> {
    let one = |pair: &String| {
        let (place, value) = pair.split_once('=').ok_or_else(|| {
            let message = format!("--fill takes /body/field=value, not \"{pair}\".");
            BlokError::invalid_input(message, "cli.rerun")
        })?;
        let value = serde_json::from_str(value).unwrap_or_else(|_| Value::from(value));
        Ok((place.to_owned(), value))
    };
    pairs.iter().map(one).collect()
}
