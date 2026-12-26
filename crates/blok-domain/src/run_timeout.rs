//! How long a whole run may take (BLOK-421): a workflow's `timeout`, or blok.json's default.

use serde::{Deserialize, Serialize};

use crate::ir::parse_duration_ms;

/// What a workflow writes to go without the project's default.
const NONE: &str = "none";

/// `"10m"` counts everything since the run was made; `{ "total", "running" }` sets that and the
/// time without the waits, either or both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RunTimeout {
    Total(String),
    Limits(RunLimits),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunLimits {
    /// Since the run was made, waits included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<String>,
    /// Without what the run spent in `wait` entries or in line for its key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<String>,
}

/// The limits of a run in milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunLimitsMs {
    pub total: Option<u64>,
    pub running: Option<u64>,
}

impl RunLimitsMs {
    /// The shorter one, which bounds a step.
    pub fn shortest(self) -> Option<u64> {
        [self.total, self.running].into_iter().flatten().min()
    }
}

impl RunTimeout {
    /// The limits, or why they say none.
    pub fn limits(&self) -> Result<RunLimitsMs, String> {
        let ms = |text: &String| match parse_duration_ms(text) {
            Ok(0) => Err("\"timeout\" is 0: no run could finish.".to_owned()),
            Ok(ms) => Ok(ms),
            Err(_) => Err(format!(
                "invalid \"timeout\" duration \"{text}\". Write \"10m\", {{ \"running\": \"10m\" }} to leave the waits out, or \"none\"."
            )),
        };
        match self {
            Self::Total(text) if text == NONE => Ok(RunLimitsMs::default()),
            Self::Total(text) => Ok(RunLimitsMs {
                total: Some(ms(text)?),
                running: None,
            }),
            Self::Limits(limits) => {
                let found = RunLimitsMs {
                    total: limits.total.as_ref().map(ms).transpose()?,
                    running: limits.running.as_ref().map(ms).transpose()?,
                };
                if found.shortest().is_none() {
                    return Err("\"timeout\" sets neither \"total\" nor \"running\".".to_owned());
                }
                Ok(found)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_timeout_says_what_it_counts() {
        let limits = |raw| serde_json::from_value::<RunTimeout>(raw).map(|t| t.limits());
        let ms = |total, running| Ok(RunLimitsMs { total, running });
        assert_eq!(limits(json!("10m")).ok(), Some(ms(Some(600_000), None)));
        let both = json!({ "total": "1d", "running": "10m" });
        let both = limits(both).ok();
        assert_eq!(both, Some(ms(Some(86_400_000), Some(600_000))));
        assert_eq!(limits(json!("none")).ok(), Some(ms(None, None)));
        for wrong in [
            json!("soon"),
            json!("0s"),
            json!({}),
            json!({ "running": "x" }),
        ] {
            assert!(limits(wrong.clone()).is_ok_and(|l| l.is_err()), "{wrong}");
        }
        assert!(limits(json!({ "waits": false })).is_err());
    }
}
