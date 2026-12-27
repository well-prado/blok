//! The evaluator: Prometheus' alerting-rule state machine, with Alertmanager's decisions about
//! what to notify, over any [`QueryEngine`] and with no I/O of its own.
//!
//! Each evaluation of a rule runs its expression at one instant. Every label set it returns is an
//! alert: new ones are `pending` until they held for `for` (at once `firing` with no `for`); one
//! that stops showing is dropped while pending, and `inactive` (resolved) once firing, unless
//! `keepFiringFor` holds it firing a while longer. A firing alert is notified when it starts
//! firing and again every `repeatInterval`, unless a silence holds it; a notified alert's end is
//! notified once. While the answers lack somebody's numbers ([`QueryEngine::missing`]) an alert may
//! start and none stops. Resolved alerts are kept 15 minutes, then forgotten.

use std::collections::{BTreeMap, BTreeSet};

use blok_domain::BlokError;
use serde::{Deserialize, Serialize};

use crate::alert::{Alert, AlertState, AlertView, RuleHealth};
use crate::labels::{ALERTNAME, Labels, METRIC_NAME, fingerprint};
use crate::notify::{Notification, NotificationStatus};
use crate::rules::{CompiledGroup, CompiledRule, RuleSet};
use crate::silence::{ActiveSilences, Silence};
use crate::template::TemplateData;

/// How long a resolved alert is kept (shown as resolved) before it is forgotten.
pub const RESOLVED_RETENTION_MS: i64 = 15 * 60_000;

/// The annotation of an alert decided without the numbers of every process of the app.
pub const MISSING: &str = "missing";

/// One element of an instant vector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub labels: Labels,
    pub value: f64,
}

/// What evaluates a rule's expression: `blok-promql` over `blok-tsdb` in `blokctl serve`, a
/// fixed table in tests.
pub trait QueryEngine: Send + Sync {
    /// The instant vector `expr` gives at `at_ms` (unix ms).
    fn instant(&self, expr: &str, at_ms: i64) -> Result<Vec<Sample>, BlokError>;

    /// Whose numbers the answers lack, in words, when some are not there (BLOK-555). What they
    /// would have said is not known, so no alert ends for want of them.
    fn missing(&self) -> Option<&str> {
        None
    }
}

/// What one pass changed: notifications to deliver, alerts to store and to delete.
#[derive(Debug, Clone, Default)]
pub struct Evaluation {
    pub notifications: Vec<Notification>,
    pub changed: Vec<Alert>,
    /// `(rule, fingerprint)` of the alerts that are gone.
    pub removed: Vec<(String, String)>,
    pub evaluated_rules: usize,
    /// `(rule, message)` of the rules whose evaluation failed (their alerts stay as they were).
    pub errors: Vec<(String, String)>,
}

/// The rules and the alerts they hold.
#[derive(Debug, Default)]
pub struct Evaluator {
    rules: RuleSet,
    alerts: BTreeMap<String, BTreeMap<String, Alert>>,
    health: BTreeMap<String, RuleHealth>,
    last_group_eval: BTreeMap<String, i64>,
}

impl Evaluator {
    pub fn new(rules: RuleSet) -> Self {
        Self {
            rules,
            ..Self::default()
        }
    }

    pub fn rules(&self) -> &RuleSet {
        &self.rules
    }

    /// Takes back stored alerts (after a restart), so `for` and notifications carry on where
    /// they were. Alerts of rules that no longer exist are left out and returned for deletion.
    pub fn restore(&mut self, alerts: Vec<Alert>) -> Vec<(String, String)> {
        let keys = self.rule_keys();
        let mut gone = Vec::new();
        for alert in alerts {
            if keys.contains(&alert.rule) {
                self.alerts
                    .entry(alert.rule.clone())
                    .or_default()
                    .insert(alert.fingerprint.clone(), alert);
            } else {
                gone.push((alert.rule, alert.fingerprint));
            }
        }
        gone
    }

    /// Swaps in a new rule file; alerts of rules that kept their `<group>/<alert>` stay, the
    /// others are returned for deletion.
    pub fn replace_rules(&mut self, rules: RuleSet) -> Vec<(String, String)> {
        self.rules = rules;
        let keys = self.rule_keys();
        let mut gone = Vec::new();
        self.alerts.retain(|rule, alerts| {
            let keep = keys.contains(rule);
            if !keep {
                gone.extend(alerts.keys().map(|fp| (rule.clone(), fp.clone())));
            }
            keep
        });
        self.health.retain(|rule, _| keys.contains(rule));
        self.last_group_eval.clear();
        gone
    }

    fn rule_keys(&self) -> BTreeSet<String> {
        self.rules
            .groups
            .iter()
            .flat_map(|g| g.rules.iter().map(|r| r.key.clone()))
            .collect()
    }

    /// When the next group falls due (`None` with no rules).
    pub fn next_due_at(&self) -> Option<i64> {
        self.rules
            .groups
            .iter()
            .map(|g| {
                self.last_group_eval
                    .get(&g.name)
                    .map_or(i64::MIN, |last| last.saturating_add(g.interval_ms))
            })
            .min()
    }

    fn is_due(&self, group: &CompiledGroup, at_ms: i64) -> bool {
        self.last_group_eval
            .get(&group.name)
            .is_none_or(|last| at_ms >= last.saturating_add(group.interval_ms))
    }

    /// What [`Self::evaluate_due`] will ask at `at_ms`, each once.
    pub fn due_exprs(&self, at_ms: i64) -> BTreeSet<String> {
        let groups = self.rules.groups.iter();
        let due = groups.filter(|group| self.is_due(group, at_ms));
        due.flat_map(|group| group.rules.iter().map(|rule| rule.expr.clone()))
            .collect()
    }

    /// Evaluates every group due at `at_ms`.
    pub fn evaluate_due(
        &mut self,
        engine: &dyn QueryEngine,
        at_ms: i64,
        silences: &[Silence],
    ) -> Evaluation {
        let silences = ActiveSilences::at(silences, at_ms);
        let mut out = Evaluation::default();
        for gi in 0..self.rules.groups.len() {
            if self.is_due(&self.rules.groups[gi], at_ms) {
                self.evaluate_group(gi, engine, at_ms, &silences, &mut out);
            }
        }
        out
    }

    /// Evaluates every group now, due or not.
    pub fn evaluate_all(
        &mut self,
        engine: &dyn QueryEngine,
        at_ms: i64,
        silences: &[Silence],
    ) -> Evaluation {
        let silences = ActiveSilences::at(silences, at_ms);
        let mut out = Evaluation::default();
        for gi in 0..self.rules.groups.len() {
            self.evaluate_group(gi, engine, at_ms, &silences, &mut out);
        }
        out
    }

    fn evaluate_group(
        &mut self,
        gi: usize,
        engine: &dyn QueryEngine,
        at_ms: i64,
        silences: &ActiveSilences,
        out: &mut Evaluation,
    ) {
        let Self {
            rules,
            alerts,
            health,
            last_group_eval,
        } = self;
        let Some(group) = rules.groups.get(gi) else {
            return;
        };
        last_group_eval.insert(group.name.clone(), at_ms);
        for rule in &group.rules {
            let ctx = RuleCtx {
                rule,
                external: &rules.external_labels,
                at_ms,
                silences,
                missing: engine.missing(),
            };
            let result = engine
                .instant(&rule.expr, at_ms)
                .and_then(|samples| ctx.alerts_of(samples));
            let entry = alerts.entry(rule.key.clone()).or_default();
            let error = match result {
                Ok(found) => {
                    ctx.step(entry, found, out);
                    None
                }
                Err(err) => {
                    out.errors.push((rule.key.clone(), err.message.clone()));
                    Some(err.message)
                }
            };
            out.evaluated_rules += 1;
            health.insert(rule.key.clone(), rule_health(&rule.key, error, at_ms));
        }
    }

    /// Every alert held now.
    pub fn alerts(&self) -> impl Iterator<Item = &Alert> {
        self.alerts.values().flat_map(BTreeMap::values)
    }

    /// The alerts as Studio shows them at `at_ms`, with the silences holding each.
    pub fn views(&self, at_ms: i64, silences: &[Silence]) -> Vec<AlertView> {
        alert_views(self.alerts(), at_ms, silences)
    }

    /// The `ALERTS` and `ALERTS_FOR_STATE` series Prometheus writes for pending and firing
    /// alerts, so dashboards and other rules can read them.
    pub fn alerts_series(&self) -> Vec<Sample> {
        let mut out = Vec::new();
        for alert in self.alerts().filter(|a| a.state != AlertState::Inactive) {
            let mut labels = alert.labels.clone();
            labels.insert(METRIC_NAME.to_owned(), "ALERTS".to_owned());
            labels.insert("alertstate".to_owned(), alert.state.as_str().to_owned());
            out.push(Sample { labels, value: 1.0 });
            let mut labels = alert.labels.clone();
            labels.insert(METRIC_NAME.to_owned(), "ALERTS_FOR_STATE".to_owned());
            #[allow(clippy::cast_precision_loss)]
            let value = alert.active_at as f64 / 1000.0;
            out.push(Sample { labels, value });
        }
        out
    }

    /// Every rule's last evaluation.
    pub fn health(&self) -> Vec<RuleHealth> {
        self.rule_keys()
            .into_iter()
            .map(|key| {
                self.health.get(&key).cloned().unwrap_or(RuleHealth {
                    rule: key,
                    health: "unknown".to_owned(),
                    last_error: None,
                    last_evaluated_at: None,
                })
            })
            .collect()
    }

    /// A delivery that failed is tried again at the next evaluation: the alert forgets it was
    /// sent. Returns the alert to store, if it is still held.
    pub fn delivery_failed(&mut self, notification: &Notification) -> Option<Alert> {
        let alert = self
            .alerts
            .get_mut(&notification.rule)?
            .get_mut(&notification.fingerprint)?;
        match notification.status {
            NotificationStatus::Firing if alert.state == AlertState::Firing => {
                alert.last_sent_at = None;
            }
            NotificationStatus::Resolved if alert.state == AlertState::Inactive => {
                alert.resolved_sent = false;
            }
            _ => return None,
        }
        Some(alert.clone())
    }
}

fn rule_health(rule: &str, error: Option<String>, at_ms: i64) -> RuleHealth {
    RuleHealth {
        rule: rule.to_owned(),
        health: if error.is_some() { "err" } else { "ok" }.to_owned(),
        last_error: error,
        last_evaluated_at: Some(at_ms),
    }
}

/// `alerts` as Studio shows them at `at_ms`, with the silences holding each.
pub fn alert_views<'a>(
    alerts: impl IntoIterator<Item = &'a Alert>,
    at_ms: i64,
    silences: &[Silence],
) -> Vec<AlertView> {
    let silences = ActiveSilences::at(silences, at_ms);
    alerts
        .into_iter()
        .map(|alert| {
            let silenced_by = silences.silenced_by(&alert.labels);
            let status = match alert.state {
                AlertState::Pending => "pending",
                AlertState::Firing if silenced_by.is_empty() => "firing",
                AlertState::Firing => "silenced",
                AlertState::Inactive => "resolved",
            };
            AlertView {
                alert: alert.clone(),
                status: status.to_owned(),
                silenced_by,
            }
        })
        .collect()
}

/// An alert the expression returned this time.
struct Found {
    fingerprint: String,
    labels: Labels,
    annotations: Labels,
    value: f64,
}

/// One rule's evaluation at one instant.
struct RuleCtx<'a> {
    rule: &'a CompiledRule,
    external: &'a Labels,
    at_ms: i64,
    silences: &'a ActiveSilences,
    /// [`QueryEngine::missing`].
    missing: Option<&'a str>,
}

impl RuleCtx<'_> {
    /// The alerts of a result: the sample's labels without `__name__`, the rule's (templated)
    /// labels over them, `alertname`, the external labels it lacks; annotations templated with
    /// the sample's labels and value. Two samples with one label set are an error, as in
    /// Prometheus.
    fn alerts_of(&self, samples: Vec<Sample>) -> Result<Vec<Found>, BlokError> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::with_capacity(samples.len());
        for mut sample in samples {
            sample.labels.remove(METRIC_NAME);
            let data = TemplateData {
                labels: &sample.labels,
                external_labels: self.external,
                value: sample.value,
            };
            let mut labels = sample.labels.clone();
            for (name, template) in &self.rule.labels {
                labels.insert(name.clone(), template.render(&data));
            }
            labels.insert(ALERTNAME.to_owned(), self.rule.alert.clone());
            for (name, value) in self.external {
                labels.entry(name.clone()).or_insert_with(|| value.clone());
            }
            let mut annotations: Labels = self
                .rule
                .annotations
                .iter()
                .map(|(name, t)| (name.clone(), t.render(&data)))
                .collect();
            if let Some(missing) = self.missing {
                annotations.insert(MISSING.to_owned(), missing.to_owned());
            }
            let fp = fingerprint(&labels);
            if !seen.insert(fp.clone()) {
                return Err(BlokError::invalid_input(
                    "the expression gave two samples with the same labels once the rule's labels were applied",
                    "alerting.eval",
                ));
            }
            out.push(Found {
                fingerprint: fp,
                labels,
                annotations,
                value: sample.value,
            });
        }
        Ok(out)
    }

    /// Moves every alert of the rule one evaluation on and decides what to notify.
    fn step(&self, alerts: &mut BTreeMap<String, Alert>, found: Vec<Found>, out: &mut Evaluation) {
        let returned: BTreeSet<String> = found.iter().map(|f| f.fingerprint.clone()).collect();
        for f in found {
            self.seen(alerts, f);
        }
        let mut removed = Vec::new();
        for (fp, alert) in alerts.iter_mut() {
            let is_returned = returned.contains(fp);
            if !is_returned && self.missing.is_some() && alert.state == AlertState::Pending {
                continue;
            }
            let is_held = self.missing.is_some() && alert.state == AlertState::Firing;
            if !is_returned && !is_held && self.not_returned(alert) {
                removed.push(fp.clone());
                continue;
            }
            if alert.state == AlertState::Pending
                && self.at_ms.saturating_sub(alert.active_at) >= self.rule.for_ms
            {
                alert.state = AlertState::Firing;
                alert.fired_at = Some(self.at_ms);
            }
            self.decide(alert, out);
            out.changed.push(alert.clone());
        }
        for fp in removed {
            alerts.remove(&fp);
            out.removed.push((self.rule.key.clone(), fp));
        }
    }

    /// A label set the expression returned: an alert held goes on, else a new one starts.
    fn seen(&self, alerts: &mut BTreeMap<String, Alert>, f: Found) {
        let value = Some(f.value).filter(|v| v.is_finite());
        if let Some(alert) = alerts
            .get_mut(&f.fingerprint)
            .filter(|a| a.state != AlertState::Inactive)
        {
            alert.value = value;
            alert.annotations = f.annotations;
            alert.last_seen_at = self.at_ms;
            alert.keep_firing_since = None;
            return;
        }
        alerts.insert(
            f.fingerprint.clone(),
            Alert {
                rule: self.rule.key.clone(),
                fingerprint: f.fingerprint,
                labels: f.labels,
                annotations: f.annotations,
                state: AlertState::Pending,
                value,
                active_at: self.at_ms,
                fired_at: None,
                resolved_at: None,
                last_seen_at: self.at_ms,
                keep_firing_since: None,
                last_sent_at: None,
                notified: false,
                resolved_sent: false,
            },
        );
    }

    /// An alert the expression no longer returned; `true` when it is to be forgotten.
    fn not_returned(&self, alert: &mut Alert) -> bool {
        match alert.state {
            AlertState::Pending => true,
            AlertState::Inactive => alert
                .resolved_at
                .is_none_or(|at| self.at_ms.saturating_sub(at) >= RESOLVED_RETENTION_MS),
            AlertState::Firing => {
                let since = *alert.keep_firing_since.get_or_insert(self.at_ms);
                if self.at_ms.saturating_sub(since) < self.rule.keep_firing_for_ms {
                    return false;
                }
                alert.state = AlertState::Inactive;
                alert.resolved_at = Some(self.at_ms);
                alert.annotations.remove(MISSING);
                alert.keep_firing_since = None;
                false
            }
        }
    }

    /// Whether to notify the alert now, and to whom.
    fn decide(&self, alert: &mut Alert, out: &mut Evaluation) {
        let silenced = !self.silences.silenced_by(&alert.labels).is_empty();
        match alert.state {
            AlertState::Firing => {
                let due = alert.last_sent_at.is_none_or(|last| {
                    self.at_ms.saturating_sub(last) >= self.rule.repeat_interval_ms
                });
                if silenced || !due {
                    return;
                }
                alert.last_sent_at = Some(self.at_ms);
                alert.notified = true;
                self.notify(alert, NotificationStatus::Firing, out);
            }
            AlertState::Inactive if !alert.resolved_sent => {
                alert.resolved_sent = true;
                if alert.notified && !silenced {
                    self.notify(alert, NotificationStatus::Resolved, out);
                }
            }
            AlertState::Pending | AlertState::Inactive => {}
        }
    }

    fn notify(&self, alert: &Alert, status: NotificationStatus, out: &mut Evaluation) {
        for (i, target) in self.rule.notify.iter().enumerate() {
            if status == NotificationStatus::Resolved && !target.sends_resolved() {
                continue;
            }
            out.notifications.push(Notification {
                id: Notification::make_id(&alert.rule, &alert.fingerprint, status, self.at_ms, i),
                status,
                alert: self.rule.alert.clone(),
                rule: alert.rule.clone(),
                fingerprint: alert.fingerprint.clone(),
                labels: alert.labels.clone(),
                annotations: alert.annotations.clone(),
                value: alert.value,
                starts_at: alert.fired_at.unwrap_or(alert.active_at),
                ends_at: alert.resolved_at,
                sent_at: self.at_ms,
                target: target.clone(),
            });
        }
    }
}
