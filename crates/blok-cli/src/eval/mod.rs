//! `blokctl eval <workflow>` (BLOK-425, ADR 0081): asks a workflow a list of cases, scores each
//! answer and compares the scores with the last round's, to know whether another model or another
//! text made it better. `blokctl test` says whether an answer is exactly the expected one; this says
//! how good fifty of them are.
//!
//! `file.rs` is `<workflow>.eval.json`, `metrics.rs` the scores, `guard.rs` what a case may not do,
//! `bench.rs` the asking, `round.rs` what is kept and compared, `report.rs` what is shown and
//! `from_run.rs` makes a case of a run the app kept.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use blok_domain::{BlokError, ErrorCategory, validate_and_apply_defaults};
use blok_engine::{CallOptions, EngineBuilder, SecretStore, SqlGateway};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

mod bench;
mod file;
mod from_run;
mod guard;
mod metrics;
mod report;
mod round;

use bench::{Asker, Unscored};
pub(crate) use file::SUFFIX as EVAL_SUFFIX;
use file::{EvalCase, EvalFile};
pub(crate) use from_run::cmd_eval_add_run;
use report::money;
use round::{Comparison, Round, key_of};

use crate::commands::engine_loader::project_connections;
use crate::commands::node_test::{BenchSite, NodeTestFile, TestBench, test_workers};
use crate::commands::node_test_http::with_fake_http;
use crate::project::{
    BlokProjectConfig, LoadedProject, cli_io, load_project_units, with_system_contracts,
};

const SCOPE: &str = "cli.eval";
/// The code `blokctl eval` fails with when a round is worse than what was asked for.
pub const CODE_EVAL_FAILED: &str = "eval_failed";

/// What the command was given.
#[derive(Debug, Default)]
pub struct EvalAsk<'a> {
    pub workflow: &'a str,
    /// Only the cases whose name contains this; the round is not kept.
    pub only: Option<String>,
    pub yes: bool,
    pub max_cost: Option<f64>,
    pub min: Option<f64>,
    pub max_drop: Option<f64>,
    pub against: Option<String>,
    pub no_save: bool,
    pub parallel: usize,
    pub json: bool,
    pub database: Option<&'a str>,
}

/// The project, the workflow under evaluation and its file.
struct Subject<'a> {
    dir: &'a Path,
    project: BlokProjectConfig,
    loaded: LoadedProject,
    id: String,
    path: PathBuf,
}

/// The workflow by its id, or by the id without `workflows/` and version.
fn find(dir: &Path, asked: &str) -> Result<(LoadedProject, String, PathBuf), BlokError> {
    let loaded = load_project_units(dir)?;
    let short = |id: &str| {
        let id = id.strip_prefix("workflows/").unwrap_or(id);
        id.split('@').next().unwrap_or(id).to_owned()
    };
    let ids: Vec<&String> = loaded.workflow_paths.keys().collect();
    let exact = ids.iter().copied().find(|id| id.as_str() == asked);
    let named: Vec<&String> = (ids.iter().copied())
        .filter(|id| short(id) == asked)
        .collect();
    let id = match (exact, named.as_slice()) {
        (Some(id), _) | (None, &[id]) => id.clone(),
        _ => {
            let have: Vec<&str> = ids.iter().map(|id| id.as_str()).collect();
            let message = format!(
                "There is no workflow {asked}; there are: {}",
                have.join(", ")
            );
            return Err(BlokError::invalid_input(message, SCOPE));
        }
    };
    let beside = file::eval_path(&loaded.workflow_paths[&id]);
    let path = beside.ok_or_else(|| BlokError::unexpected("a workflow without a file", SCOPE))?;
    Ok((loaded, id, path))
}

pub async fn cmd_eval(dir: &Path, ask: &EvalAsk<'_>) -> Result<String, BlokError> {
    let (loaded, id, path) = find(dir, ask.workflow)?;
    if !path.is_file() {
        let message = format!(
            "{} has no cases yet: write {} (docs/guides/evaluating-ai.md).",
            id,
            path.display()
        );
        return Err(BlokError::invalid_input(message, SCOPE));
    }
    let subject = Subject {
        dir,
        project: BlokProjectConfig::load(dir)?,
        loaded,
        id,
        path,
    };
    // Lives until the last case was scored.
    let (mut file, _fake) = with_fake_http(file::read(&subject.path)?).await?;
    subject.check(&file)?;
    let bench = subject.bench(&file, ask.database).await?;
    let outcome = subject.evaluate(&bench, &mut file, ask).await;
    bench.close().await;
    outcome
}

impl Subject<'_> {
    /// Refuses what would act outside, and stubs their nodes could not have answered.
    fn check(&self, file: &EvalFile) -> Result<(), BlokError> {
        let contracts = with_system_contracts(&self.loaded.contracts);
        for (node, answer) in &file.stubs {
            let refuse = |why: String| {
                Err(BlokError::invalid_input(
                    format!("{}: stubs.{node}: {why}", self.path.display()),
                    SCOPE,
                ))
            };
            let Some(contract) = contracts.get(node) else {
                return refuse("there is no such node.".to_owned());
            };
            if let Err(why) = validate_and_apply_defaults(&contract.output, answer.clone()) {
                return refuse(format!("its contract could not answer this: {why}"));
            }
        }
        let judges = file.metrics.values().filter_map(|m| m.node.as_deref());
        let start: Vec<&str> = std::iter::once(self.id.as_str()).chain(judges).collect();
        guard::check(file, &start, &self.loaded.workflows, &contracts)
    }

    async fn bench(&self, file: &EvalFile, database: Option<&str>) -> Result<TestBench, BlokError> {
        let secrets = if file.is_free() {
            None
        } else {
            Some(self.own_connections().await?)
        };
        let workers = test_workers();
        let site = BenchSite {
            dir: self.dir,
            project: &self.project,
            workers: &workers,
            database,
            live: crate::commands::live_report::Live::default(),
            secrets,
        };
        let lent = NodeTestFile {
            connections: file.connections.clone(),
            setup: file.setup.clone(),
            fake_base: file.fake_base.clone(),
            ..NodeTestFile::default()
        };
        let guard = guard::Guard::of(file);
        let guarded = move |builder: EngineBuilder, _: &Arc<SqlStore>| {
            builder.outer_layer(Arc::clone(&guard) as Arc<dyn blok_engine::StepLayer>)
        };
        TestBench::start_with(&site, &lent, true, &guarded).await
    }

    /// The connections `blokctl dev` uses: a round asks the real models.
    async fn own_connections(&self) -> Result<Arc<dyn SecretStore>, BlokError> {
        let (dsn, _) = crate::commands::dev::resolve_db_dsn(self.dir, None)?;
        let kept: Arc<dyn SqlGateway> = Arc::new(SqlStore::connect(&dsn).await?);
        let found =
            project_connections(self.dir, &self.project, None, Some(kept), true, false).await?;
        Ok(Arc::clone(&found.store) as Arc<dyn SecretStore>)
    }

    async fn evaluate(
        &self,
        bench: &TestBench,
        file: &mut EvalFile,
        ask: &EvalAsk<'_>,
    ) -> Result<String, BlokError> {
        self.add_csv(bench, file).await?;
        let cases = picked(&file.cases, ask.only.as_deref())?;
        let folder = round::folder(self.dir, &self.id);
        let before = round::before(&folder, ask.against.as_deref())?;
        let workflow = bench.workflows.iter().find(|(id, _)| *id == self.id);
        let Some((id, workflow)) = workflow else {
            return Err(BlokError::unexpected("the workflow did not load", SCOPE));
        };
        let asker = Asker {
            bench,
            workflow: (id, workflow),
            file,
            max_cost: ask.max_cost,
            parallel: ask.parallel,
            spent: std::sync::Mutex::default(),
            runs: std::sync::atomic::AtomicU32::new(0),
        };
        let confirm = !(file.is_free() || ask.yes || ask.max_cost.is_some());
        let (results, unscored) = asker.confirmed(&cases, before.as_ref(), confirm).await?;
        let tally = asker.tally();
        let round = Round {
            workflow: self.id.clone(),
            at: chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            plan: bench
                .parts()
                .0
                .plan_hash(&self.id)
                .unwrap_or_default()
                .to_owned(),
            models: tally.models.into_iter().collect(),
            spent: tally.spent,
            metrics: round::means(
                &results,
                file.metrics
                    .iter()
                    .map(|(name, m)| (name.clone(), key_of(m))),
            ),
            cases: results,
        };
        let compared = before.map(|before| round.against(&before));
        let mut failures = unscored_lines(&unscored);
        if unscored.is_empty() {
            failures = failed_gates(file, ask, &round, compared.as_ref());
        }
        let keep = failures.is_empty() && !ask.no_save && ask.only.is_none();
        let kept = keep.then(|| round::keep(&folder, &round)).transpose()?;
        finish(self.dir, ask, &round, compared.as_ref(), &failures, kept)
    }

    async fn add_csv(&self, bench: &TestBench, file: &mut EvalFile) -> Result<(), BlokError> {
        let Some(name) = file.csv.clone() else {
            return Ok(());
        };
        let path = self.path.with_file_name(&name);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| cli_io(&format!("read {}", path.display()), &e))?;
        let refuse =
            |why: String| BlokError::invalid_input(format!("{}: {why}", path.display()), SCOPE);
        let input = json!({ "text": text });
        let read = bench
            .call("csv/parse@1", input, CallOptions::default())
            .await?;
        let broken = read["errors"].as_array().and_then(|errors| errors.first());
        if let Some(first) = broken {
            return Err(refuse(format!("a line does not read: {first}")));
        }
        file.add_rows(&read["rows"]).map_err(refuse)
    }
}

fn picked(cases: &[EvalCase], only: Option<&str>) -> Result<Vec<EvalCase>, BlokError> {
    let chosen: Vec<EvalCase> = cases
        .iter()
        .filter(|case| only.is_none_or(|part| case.name.contains(part)))
        .cloned()
        .collect();
    if chosen.is_empty() {
        let message = format!("No case has \"{}\" in its name.", only.unwrap_or_default());
        return Err(BlokError::invalid_input(message, SCOPE));
    }
    Ok(chosen)
}

type Results = (Vec<round::CaseResult>, Vec<Unscored>);

impl Asker<'_> {
    /// Asks the cases once a person agreed to what they should cost: as the round before did, or,
    /// without one, as the first case does.
    async fn confirmed(
        &self,
        cases: &[EvalCase],
        before: Option<&Round>,
        confirm: bool,
    ) -> Result<Results, BlokError> {
        if !confirm {
            // With money to keep to, the first case goes alone: it shows a model without a price.
            let alone = usize::from(self.max_cost.is_some());
            let (first, rest) = cases.split_at(alone.min(cases.len()));
            return Ok(both(self.ask_all(first).await, self.ask_all(rest).await));
        }
        let priced = before.filter(|b| b.spent.unpriced_calls == 0 && !b.cases.is_empty());
        if let Some(before) = priced {
            let cost = before.spent.cost * metrics::ratio(cases.len(), before.cases.len());
            agree(&format!(
                "{} cases should cost about {}, as the round of {} did. Ask them?",
                cases.len(),
                money(cost),
                before.at
            ))?;
            return Ok(self.ask_all(cases).await);
        }
        let Some((first, rest)) = cases.split_first() else {
            return Ok(Results::default());
        };
        agree("No round was kept to say what this costs. Ask one case to know?")?;
        let one = self.ask_all(std::slice::from_ref(first)).await;
        if rest.is_empty() || !one.1.is_empty() {
            return Ok(one);
        }
        let spent = self.tally().spent;
        let price = if spent.unpriced_calls > 0 {
            format!(
                "used {} tokens, with no price in blok.json \"ai\".\"prices\"",
                spent.input_tokens + spent.output_tokens
            )
        } else {
            let all = spent.cost * metrics::ratio(rest.len(), 1);
            format!(
                "cost {}, so the others about {}",
                money(spent.cost),
                money(all)
            )
        };
        agree(&format!(
            "The first case {price}. Ask the other {}?",
            rest.len()
        ))?;
        Ok(both(one, self.ask_all(rest).await))
    }
}

fn both(mut first: Results, rest: Results) -> Results {
    first.0.extend(rest.0);
    first.1.extend(rest.1);
    first
}

/// Asks the person at the terminal; without one, only a flag agrees.
fn agree(question: &str) -> Result<(), BlokError> {
    let refuse = |message: String| {
        Err(BlokError::new(
            "eval_not_confirmed",
            message,
            SCOPE,
            ErrorCategory::Validation,
        ))
    };
    if !std::io::stdin().is_terminal() {
        return refuse(format!(
            "{question} Nobody is at this terminal to answer: pass --yes, or --max-cost <money> to stop there."
        ));
    }
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| cli_io("read the answer", &e))?;
    if ["y", "yes"].contains(&line.trim().to_lowercase().as_str()) {
        return Ok(());
    }
    refuse("Stopped: nothing more was asked.".to_owned())
}

/// Why each case has no score, the same reason once.
fn unscored_lines(unscored: &[Unscored]) -> Vec<String> {
    let mut by_reason: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (case, err) in unscored {
        let reason = format!("[{}] {}", err.code, err.message);
        by_reason.entry(reason).or_default().push(case);
    }
    by_reason
        .into_iter()
        .map(|(reason, cases)| match cases.as_slice() {
            [one] => format!("\"{one}\" has no score: {reason}"),
            [one, more @ ..] => {
                format!("\"{one}\" and {} more have no score: {reason}", more.len())
            }
            [] => reason,
        })
        .collect()
}

/// Every metric that averages less than it must, or fell more than it may.
fn failed_gates(
    file: &EvalFile,
    ask: &EvalAsk<'_>,
    round: &Round,
    compared: Option<&Comparison>,
) -> Vec<String> {
    let mut out = Vec::new();
    let shown = |score: f64| format!("{:.1}%", score * 100.0);
    for (name, mean) in &round.metrics {
        let min = file.metrics.get(name).and_then(|m| m.min).or(ask.min);
        if let Some(min) = min.filter(|min| mean.cases > 0 && mean.average < *min) {
            out.push(format!(
                "{name} is {}, below {}",
                shown(mean.average),
                shown(min)
            ));
        }
        let moved = compared.and_then(|c| c.metrics.get(name));
        let fell = moved.map(|m| m.before - m.now);
        // Four decimals are kept, so half of the last one is no drop.
        if let (Some(fell), Some(most)) = (fell, ask.max_drop)
            && fell > most + 5e-5
        {
            out.push(format!(
                "{name} fell {}, more than {}",
                shown(fell),
                shown(most)
            ));
        }
    }
    out
}

fn finish(
    dir: &Path,
    ask: &EvalAsk<'_>,
    round: &Round,
    compared: Option<&Comparison>,
    failures: &[String],
    kept: Option<PathBuf>,
) -> Result<String, BlokError> {
    let kept = kept.map(|path| {
        path.strip_prefix(dir)
            .unwrap_or(&path)
            .display()
            .to_string()
    });
    let text = if ask.json {
        let all = json!({ "ok": failures.is_empty(), "failures": failures, "round": round,
            "comparison": compared, "kept": kept });
        format!("{:#}\n", Value::clone(&all))
    } else {
        let mut text = report::render(round, compared);
        if let Some(kept) = &kept {
            let _ = writeln!(
                text,
                "\nKept in {kept}: commit it to compare with it later."
            );
        }
        if !failures.is_empty() {
            let _ = writeln!(text, "\nFailed, so the round was not kept:");
            for failure in failures {
                let _ = writeln!(text, "  {failure}");
            }
        }
        text
    };
    if failures.is_empty() {
        return Ok(text);
    }
    Err(BlokError::new(
        CODE_EVAL_FAILED,
        text,
        SCOPE,
        ErrorCategory::Validation,
    ))
}
