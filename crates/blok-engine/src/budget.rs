//! blok.json `budgets` (CORE-14): the calls every replica together may make with a connection,
//! counted in the project database (`blok_limits`, as `limit/check@1` counts) right before each
//! one. A call over the budget is not made: it fails with the retryable `rate_limited`, so a
//! durable run waits instead of spending the quota its provider blocks the whole account for.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use blok_domain::{BlokError, ConnectionBudget, ErrorCategory, Workflow};

use crate::layers::{Next, StepCall, StepFailure, StepLayer, StepOutcome};
use crate::nodes::limit_check::{Counts, count};
use crate::ports::{Clock, SqlGateway, connection_key};
use crate::queries::visit;

/// Counts each try of a step that calls with a budgeted connection.
pub(crate) struct BudgetLayer {
    /// `(limit, window in ms)` by connection name, folded as the connection store folds it.
    windows: BTreeMap<String, (i64, i64)>,
    sql: Arc<dyn SqlGateway>,
    clock: Arc<dyn Clock>,
    /// The last count failed: one log line when the database goes and none until it is back.
    down: AtomicBool,
}

impl BudgetLayer {
    /// `budgets` that [`problems`] accepts; a broken one is not counted.
    pub(crate) fn new(
        budgets: &BTreeMap<String, ConnectionBudget>,
        sql: Arc<dyn SqlGateway>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let windows = budgets.iter().filter_map(|(name, budget)| {
            let per = i64::try_from(budget.per_ms().ok()?).ok()?;
            Some((connection_key(name), (i64::from(budget.limit), per)))
        });
        Self {
            windows: windows.collect(),
            sql,
            clock,
            down: AtomicBool::new(false),
        }
    }

    /// Counts one call with connection `name`: how long until one may pass (ms), or `None` when
    /// this one does. While the database does not answer calls pass uncounted, so a budget never
    /// stops the app by itself.
    async fn refused(&self, name: &str, req: &StepCall) -> Option<i64> {
        let (limit, per) = self.windows.get(&connection_key(name)).copied()?;
        let now = crate::stdlib_db::now(self.clock.now_ms());
        let key = counted_as(&connection_key(name));
        match count(
            Counts::Kept(self.sql.as_ref()),
            &key,
            (limit, per, true),
            1,
            now,
        )
        .await
        {
            Ok(counted) => {
                self.down.store(false, Ordering::Relaxed);
                (!counted.allowed).then_some(counted.retry_after_ms)
            }
            Err(err) => {
                if !self.down.swap(true, Ordering::Relaxed) {
                    req.log.error(&format!(
                        "the budget of connection \"{name}\" could not be counted ({}); calls pass uncounted until the database answers.",
                        err.code
                    ));
                }
                None
            }
        }
    }
}

/// The key a connection's calls are counted under.
pub(crate) fn counted_as(connection_key: &str) -> String {
    format!("budget:{connection_key}")
}

/// What is wrong with the project's budgets, one message each.
pub fn problems(budgets: &BTreeMap<String, ConnectionBudget>) -> Vec<String> {
    let broken = |(name, budget): (&String, &ConnectionBudget)| {
        let why = budget.per_ms().err()?;
        Some(format!("blok.json budgets.{name}: {why}"))
    };
    budgets.iter().filter_map(broken).collect()
}

/// [`problems`], and the budgets of connections no step of `workflows` binds: a misspelled name
/// would protect nothing.
pub fn check_budgets(
    budgets: &BTreeMap<String, ConnectionBudget>,
    workflows: &[(String, Workflow)],
) -> Vec<String> {
    let mut bound = BTreeSet::new();
    for (_, workflow) in workflows {
        let trigger = workflow.trigger.as_ref();
        let policies = [
            trigger.and_then(|t| t.http.as_ref()?.auth.as_ref()),
            trigger.and_then(|t| t.mcp.as_ref()?.auth.as_ref()),
        ];
        let verifiers = policies
            .into_iter()
            .flatten()
            .filter_map(|p| p.verify.as_ref());
        for verifier in verifiers {
            bound.extend(verifier.connect.values().map(|name| connection_key(name)));
        }
        visit(&workflow.steps, &mut |step| {
            bound.extend(step.connect.values().map(|name| connection_key(name)));
        });
    }
    let mut found = problems(budgets);
    found.extend(budgets.keys().filter(|name| !bound.contains(&connection_key(name))).map(
        |name| format!("blok.json budgets.{name}: no workflow step binds a connection \"{name}\"; name it as the steps' \"connect\" does"),
    ));
    found
}

#[async_trait]
impl StepLayer for BudgetLayer {
    fn applies(&self, req: &StepCall) -> bool {
        !req.contract.connections.is_empty()
    }

    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let contract = req.handler.contract();
        for (handle, requirement) in &contract.connections {
            // A database of the app's own has no provider quota to protect.
            if requirement.provider == "sql" {
                continue;
            }
            let Some(name) = req.options.connect.get(handle) else {
                continue;
            };
            if let Some(wait_ms) = self.refused(name, &req).await {
                return Err(StepFailure {
                    error: spent(name, &contract.id, wait_ms),
                    attempts: 1,
                });
            }
        }
        next.run(req).await
    }
}

/// The answer to a call over the budget: 503, since it is the app that is out of calls, not the
/// caller that sent too many.
fn spent(name: &str, node: &str, wait_ms: i64) -> BlokError {
    let seconds = wait_ms.max(1).saturating_add(999) / 1_000;
    BlokError::new(
        "rate_limited",
        format!(
            "The budget of connection \"{name}\" (blok.json budgets) is spent; a call may pass in {seconds} s. Nothing was sent."
        ),
        node,
        ErrorCategory::RateLimit,
    )
    .with_retryable(true)
    .with_http_status(503)
    .with_retry_after_ms(u64::try_from(wait_ms.max(1)).unwrap_or(1))
}
