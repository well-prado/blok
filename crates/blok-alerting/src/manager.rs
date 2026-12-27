//! [`AlertManager`]: one evaluation pass with its I/O: silences from the store, the evaluator,
//! delivery through the [`Notifier`], and the alerts written back.

use blok_domain::BlokError;

use crate::evaluator::{Evaluator, QueryEngine};
use crate::notify::Notifier;
use crate::rules::RuleSet;
use crate::silence::Silence;
use crate::store::AlertStore;

/// How long an expired silence is kept (shown as expired) before it is deleted: Alertmanager's
/// 120 hours.
pub const SILENCE_RETENTION_MS: i64 = 120 * 3_600_000;

/// What one pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TickReport {
    pub evaluated_rules: usize,
    /// Notifications the notifier took.
    pub sent: usize,
    /// `(notification id, error)` of deliveries that failed; they are tried again next pass.
    pub failed: Vec<(String, String)>,
    /// `(rule, error)` of rules whose expression failed.
    pub rule_errors: Vec<(String, String)>,
    /// [`QueryEngine::missing`].
    pub missing: Option<String>,
}

/// The evaluator with its rules, run by `blokctl serve` on a timer.
#[derive(Debug)]
pub struct AlertManager {
    evaluator: Evaluator,
}

impl AlertManager {
    /// Loads the stored alerts for `rules` and deletes those of rules that are gone.
    pub async fn start(rules: RuleSet, store: &dyn AlertStore) -> Result<Self, BlokError> {
        let mut evaluator = Evaluator::new(rules);
        let gone = evaluator.restore(store.load_alerts().await?);
        if !gone.is_empty() {
            store.save_alerts(&[], &gone).await?;
        }
        Ok(Self { evaluator })
    }

    pub fn evaluator(&self) -> &Evaluator {
        &self.evaluator
    }

    /// Swaps in a new rule file (`alerts/rules.json` changed).
    pub async fn reload(
        &mut self,
        rules: RuleSet,
        store: &dyn AlertStore,
    ) -> Result<(), BlokError> {
        let gone = self.evaluator.replace_rules(rules);
        if !gone.is_empty() {
            store.save_alerts(&[], &gone).await?;
        }
        Ok(())
    }

    /// Evaluates the groups due at `at_ms`, delivers what they decided and stores the alerts.
    /// A delivery that fails is tried again next pass; a store error fails the pass.
    pub async fn tick(
        &mut self,
        at_ms: i64,
        engine: &dyn QueryEngine,
        store: &dyn AlertStore,
        notifier: &dyn Notifier,
    ) -> Result<TickReport, BlokError> {
        let silences = store.list_silences().await?;
        let mut eval = self.evaluator.evaluate_due(engine, at_ms, &silences);
        let mut report = TickReport {
            evaluated_rules: eval.evaluated_rules,
            rule_errors: std::mem::take(&mut eval.errors),
            missing: engine.missing().map(ToOwned::to_owned),
            ..TickReport::default()
        };
        for notification in &eval.notifications {
            match notifier.notify(notification).await {
                Ok(()) => report.sent += 1,
                Err(err) => {
                    report.failed.push((notification.id.clone(), err.message));
                    if let Some(alert) = self.evaluator.delivery_failed(notification) {
                        let key = (&alert.rule, &alert.fingerprint);
                        eval.changed.retain(|a| (&a.rule, &a.fingerprint) != key);
                        eval.changed.push(alert);
                    }
                }
            }
        }
        if !eval.changed.is_empty() || !eval.removed.is_empty() {
            store.save_alerts(&eval.changed, &eval.removed).await?;
        }
        store
            .delete_expired_silences(at_ms.saturating_sub(SILENCE_RETENTION_MS))
            .await?;
        Ok(report)
    }

    /// How long until the next group is due, in ms (0: now). `None` with no rules.
    pub fn next_tick_in(&self, at_ms: i64) -> Option<i64> {
        self.evaluator
            .next_due_at()
            .map(|due| due.saturating_sub(at_ms).max(0))
    }
}

/// Checks and stores a silence (the API's `POST /silences`).
pub async fn put_silence(store: &dyn AlertStore, silence: &Silence) -> Result<(), BlokError> {
    silence
        .validate()
        .map_err(|message| BlokError::invalid_input(message, "alerting.silence"))?;
    store.put_silence(silence).await
}
