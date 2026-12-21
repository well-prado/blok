//! Silences: matchers over an alert's labels and a time window. A silenced alert still shows (as
//! silenced, with the silences that hold it) but is not notified.

use serde::{Deserialize, Serialize};

use crate::labels::Labels;
use crate::matcher::{CompiledMatcher, Matcher};

/// One silence, as the API takes it and `blok_tsdb_silences` keeps it. Times in unix ms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Silence {
    pub id: String,
    pub matchers: Vec<Matcher>,
    pub starts_at: i64,
    pub ends_at: i64,
    pub created_by: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default)]
    pub updated_at: i64,
}

/// Where a silence is in its window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SilenceState {
    Pending,
    Active,
    Expired,
}

impl Silence {
    /// Checks the silence: an id, an author, a window that ends after it starts, matchers that
    /// compile, and at least one that does not match an empty value (a silence of everything is
    /// refused, as Alertmanager does).
    pub fn validate(&self) -> Result<Vec<CompiledMatcher>, String> {
        if self.id.trim().is_empty() {
            return Err("a silence needs an id".to_owned());
        }
        if self.created_by.trim().is_empty() {
            return Err("a silence needs createdBy".to_owned());
        }
        if self.ends_at <= self.starts_at {
            return Err("a silence's endsAt must be after its startsAt".to_owned());
        }
        if self.matchers.is_empty() {
            return Err("a silence needs at least one matcher".to_owned());
        }
        let compiled = self
            .matchers
            .iter()
            .map(Matcher::compile)
            .collect::<Result<Vec<_>, _>>()?;
        if compiled.iter().all(|m| m.matches_value("")) {
            return Err(
                "at least one matcher must not match an empty value (it would silence every alert)"
                    .to_owned(),
            );
        }
        Ok(compiled)
    }

    pub fn state(&self, at_ms: i64) -> SilenceState {
        if at_ms < self.starts_at {
            SilenceState::Pending
        } else if at_ms < self.ends_at {
            SilenceState::Active
        } else {
            SilenceState::Expired
        }
    }

    /// Whether the silence holds an alert with these labels at `at_ms`: active and every
    /// matcher matches. An invalid silence holds nothing.
    pub fn silences(&self, labels: &Labels, at_ms: i64) -> bool {
        if self.state(at_ms) != SilenceState::Active {
            return false;
        }
        self.validate()
            .is_ok_and(|matchers| matchers.iter().all(|m| m.matches(labels)))
    }
}

/// The silences active at one instant, their matchers compiled once for a whole evaluation.
#[derive(Debug, Default)]
pub struct ActiveSilences {
    active: Vec<(String, Vec<CompiledMatcher>)>,
}

impl ActiveSilences {
    /// The silences of `all` active at `at_ms`; an invalid one is left out.
    pub fn at(all: &[Silence], at_ms: i64) -> Self {
        let active = all
            .iter()
            .filter(|s| s.state(at_ms) == SilenceState::Active)
            .filter_map(|s| s.validate().ok().map(|m| (s.id.clone(), m)))
            .collect();
        Self { active }
    }

    /// The ids of the silences that hold an alert with these labels.
    pub fn silenced_by(&self, labels: &Labels) -> Vec<String> {
        self.active
            .iter()
            .filter(|(_, matchers)| matchers.iter().all(|m| m.matches(labels)))
            .map(|(id, _)| id.clone())
            .collect()
    }
}
