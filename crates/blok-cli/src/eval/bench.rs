//! Asks the workflow every case, on a throwaway database, and scores the answers.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory, Principal, Workflow};
use blok_engine::CallOptions;
use futures::StreamExt as _;
use serde_json::{Value, json};

use super::SCOPE;
use super::file::{EvalCase, EvalFile};
use super::metrics::{Metric, Scored, given};
use super::round::{CaseResult, Spent, key_of, rounded};
use crate::commands::engine_loader::{checked_request, workflow_request};
use crate::commands::node_test::TestBench;

/// How often a case is asked while the model's service says "not now".
const TRIES: u32 = 4;
const LONGEST_WAIT: Duration = Duration::from_secs(60);

pub(crate) struct Asker<'a> {
    pub(crate) bench: &'a TestBench,
    pub(crate) workflow: (&'a str, &'a Workflow),
    pub(crate) file: &'a EvalFile,
    /// No case starts once this much is spent.
    pub(crate) max_cost: Option<f64>,
    pub(crate) parallel: usize,
    pub(crate) spent: Mutex<Tally>,
    pub(crate) runs: AtomicU32,
}

/// What the round used so far, and by which models.
#[derive(Debug, Clone, Default)]
pub(crate) struct Tally {
    pub(crate) spent: Spent,
    pub(crate) models: std::collections::BTreeSet<String>,
}

/// A case that has no fair score: the service never answered, the money ended or the scoring node
/// broke. A round with one is not kept.
pub(crate) type Unscored = (String, BlokError);

impl Asker<'_> {
    /// The results of `cases` in their order, and the cases that could not be scored.
    pub(crate) async fn ask_all(&self, cases: &[EvalCase]) -> (Vec<CaseResult>, Vec<Unscored>) {
        let asked = cases.iter().map(|case| async move {
            let result = self.ask(case).await;
            result.map_err(|err| (case.name.clone(), err))
        });
        let mut answers = futures::stream::iter(asked).buffered(self.parallel.max(1));
        let (mut done, mut unscored) = (Vec::new(), Vec::new());
        while let Some(answer) = answers.next().await {
            match answer {
                Ok(result) => done.push(result),
                Err(why) => unscored.push(why),
            }
            let so_far = done.len() + unscored.len();
            if so_far.is_multiple_of(10) {
                eprintln!("{so_far} of {} cases", cases.len());
            }
        }
        (done, unscored)
    }

    async fn ask(&self, case: &EvalCase) -> Result<CaseResult, BlokError> {
        self.may_spend()?;
        let mut result = CaseResult {
            name: case.name.clone(),
            key: key_of(&(&case.input, &case.expected)),
            ..CaseResult::default()
        };
        let request = checked_request(self.workflow.1, workflow_request(case.input.clone()))?;
        match self.call(self.workflow.0, request, &BTreeMap::new()).await {
            Ok(output) => result.output = output,
            Err(err) if no_answer(&err) => return Err(err),
            Err(err) => {
                // The workflow answered with an error, which is a wrong answer to every metric.
                result.error = Some(format!("[{}] {}", err.code, err.message));
                let zero = |name: &String| (name.clone(), 0.0);
                result.scores = self.file.metrics.keys().map(zero).collect();
                return Ok(result);
            }
        }
        for (name, metric) in &self.file.metrics {
            let scored = match &metric.node {
                Some(node) => Some(self.judged(node, metric, case, &result.output).await?),
                None => metric.score(&result.output, &case.expected),
            };
            let Some((score, why)) = scored else { continue };
            result.scores.insert(name.clone(), rounded(score));
            result.why.extend(why.map(|why| (name.clone(), why)));
        }
        Ok(result)
    }

    async fn judged(
        &self,
        node: &str,
        metric: &Metric,
        case: &EvalCase,
        output: &Value,
    ) -> Result<Scored, BlokError> {
        let mut input = json!({ "input": case.input, "output": output, "expected": case.expected });
        for (name, value) in &metric.with {
            input[name] = value.clone();
        }
        if self.bench.workflows.iter().any(|(id, _)| id == node) {
            input = json!({ "body": input });
        }
        let answer = self.call(node, input, &metric.connect).await?;
        given(&answer).map_err(|why| {
            let message = format!("{node} gave no score: {why}.");
            BlokError::new("eval_no_score", message, SCOPE, ErrorCategory::Validation)
        })
    }

    /// Calls a node or workflow, again after a while when its service was busy or down.
    async fn call(
        &self,
        id: &str,
        input: Value,
        connect: &BTreeMap<String, String>,
    ) -> Result<Value, BlokError> {
        // The tries are one run: the steps that answered are not asked, and paid, again.
        let run_id = format!("eval-{}", self.runs.fetch_add(1, Ordering::Relaxed));
        let mut tried = 0;
        let answer = loop {
            tried += 1;
            let options = CallOptions {
                run_id: Some(run_id.clone()),
                connect: connect.clone(),
                auth: self.file.auth.as_deref().map(signed_in),
                caller_retries: Some(TRIES),
                ..CallOptions::default()
            };
            match self.bench.call(id, input.clone(), options).await {
                Err(err) if err.retryable && tried < TRIES => {
                    let asked = err.retry_after_ms().map(Duration::from_millis);
                    let wait = asked.unwrap_or(Duration::from_secs(1 << tried));
                    tokio::time::sleep(wait.min(LONGEST_WAIT)).await;
                }
                answer => break answer,
            }
        };
        self.count(&run_id).await?;
        answer
    }

    async fn count(&self, run_id: &str) -> Result<(), BlokError> {
        let (engine, _) = self.bench.parts();
        let Some(usage) = engine.ai_usage() else {
            return Ok(());
        };
        let used = usage.run(run_id).await?;
        let Ok(mut tally) = self.spent.lock() else {
            return Ok(());
        };
        for (model, one) in used {
            tally.spent.calls += one.calls;
            tally.spent.input_tokens +=
                one.tokens.input + one.tokens.cache_read + one.tokens.cache_write;
            tally.spent.output_tokens += one.tokens.output;
            tally.spent.cost += nanos(one.cost_nanos);
            tally.spent.unpriced_calls += one.unpriced_calls;
            tally.models.insert(model);
        }
        Ok(())
    }

    fn may_spend(&self) -> Result<(), BlokError> {
        let Some(max) = self.max_cost else {
            return Ok(());
        };
        let tally = self.tally();
        let stop = |code: &str, message: String| {
            Err(BlokError::new(
                code,
                message,
                SCOPE,
                ErrorCategory::Configuration,
            ))
        };
        if tally.spent.unpriced_calls > 0 {
            let models: Vec<String> = tally.models.into_iter().collect();
            return stop(
                "ai_price_missing",
                format!(
                    "--max-cost cannot hold: blok.json \"ai\".\"prices\" has no price for one of {}.",
                    models.join(", ")
                ),
            );
        }
        if tally.spent.cost >= max {
            return stop("eval_cost_reached", "--max-cost was reached.".to_owned());
        }
        Ok(())
    }

    pub(crate) fn tally(&self) -> Tally {
        self.spent.lock().map(|t| t.clone()).unwrap_or_default()
    }
}

/// An error that says nothing about the answer: the service or the workflow's setup is what failed.
fn no_answer(err: &BlokError) -> bool {
    let setup = matches!(
        err.category,
        ErrorCategory::Configuration | ErrorCategory::RateLimit
    );
    err.retryable
        || setup
        || err.code == super::guard::CODE_ACTS_OUTSIDE
        || err.code == blok_domain::CODE_WORKFLOW_SUSPENDED
}

fn signed_in(subject: &str) -> Principal {
    Principal {
        subject: subject.to_owned(),
        tenant_id: None,
        roles: vec!["user".to_owned()],
        scopes: Vec::new(),
        claims: BTreeMap::new(),
    }
}

#[allow(clippy::cast_precision_loss)] // money to a billionth, far below 2^53
fn nanos(cost: i64) -> f64 {
    cost as f64 / 1e9
}
