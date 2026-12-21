//! One alert: a label set a rule's expression returned, and where it is in its life.

use serde::{Deserialize, Serialize};

use crate::labels::Labels;

/// Prometheus' alert states. `Inactive` is an alert that fired and ended (resolved): it is kept
/// a while so its end is notified and shown, then forgotten.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertState {
    Pending,
    Firing,
    Inactive,
}

impl AlertState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Firing => "firing",
            Self::Inactive => "inactive",
        }
    }
}

/// An alert, as the evaluator keeps it and `blok_tsdb_alerts` stores it. Times in unix ms.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Alert {
    /// `<group>/<alert>` of its rule.
    pub rule: String,
    pub fingerprint: String,
    pub labels: Labels,
    pub annotations: Labels,
    pub state: AlertState,
    /// The last value the expression gave it (`None`: not a finite number).
    pub value: Option<f64>,
    /// When it first showed in this episode (became pending, or firing with no `for`).
    pub active_at: i64,
    pub fired_at: Option<i64>,
    pub resolved_at: Option<i64>,
    /// The last evaluation that returned it.
    pub last_seen_at: i64,
    /// The first evaluation that no longer returned a firing alert held by `keepFiringFor`.
    pub keep_firing_since: Option<i64>,
    /// The last firing notification sent for this episode.
    pub last_sent_at: Option<i64>,
    /// Whether a firing notification of this episode went out (its end is then notified).
    pub notified: bool,
    /// Whether its end was handled (notified, or nothing to notify).
    pub resolved_sent: bool,
}

impl Alert {
    /// The value as a float (`NaN` when it was not a finite number).
    pub fn value_f64(&self) -> f64 {
        self.value.unwrap_or(f64::NAN)
    }
}

/// An alert as Studio and the API show it: its state, and the silences holding it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertView {
    #[serde(flatten)]
    pub alert: Alert,
    /// `pending`, `firing`, `silenced` (firing but held by a silence) or `resolved`.
    pub status: String,
    pub silenced_by: Vec<String>,
}

/// How a rule's last evaluation went.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleHealth {
    pub rule: String,
    /// `ok`, `err` or `unknown` (not evaluated yet).
    pub health: String,
    pub last_error: Option<String>,
    pub last_evaluated_at: Option<i64>,
}
