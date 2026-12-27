//! What a round answered, kept in `evals/<workflow>/<time>.json` for the next one to be compared
//! with, and that comparison.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use super::SCOPE;
use super::metrics::ratio;
use crate::project::cli_io;

const FOLDER: &str = "evals";
/// An answer longer than this is not kept: the round is read by people, in a repository.
const LONGEST_OUTPUT: usize = 8_000;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Round {
    pub workflow: String,
    /// `2026-12-26T21:41:39Z`.
    pub at: String,
    /// The plan of the workflow it ran: another one means the workflow changed.
    pub plan: String,
    pub models: Vec<String>,
    pub spent: Spent,
    pub metrics: BTreeMap<String, Mean>,
    pub cases: Vec<CaseResult>,
}

/// Tokens and money, that of the scoring nodes too.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Spent {
    pub calls: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    /// In the currency of blok.json `ai.prices`.
    pub cost: f64,
    /// Calls to a model without a price, so not in the cost.
    #[serde(default)]
    pub unpriced_calls: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mean {
    pub average: f64,
    /// How many cases it scored.
    pub cases: usize,
    /// The metric itself: two rounds that score in two ways are not compared.
    pub key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CaseResult {
    pub name: String,
    /// What it asked and expected: a case that changed is not compared.
    pub key: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub scores: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub why: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub output: Value,
}

/// How a metric moved over the cases both rounds asked.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Moved {
    pub before: f64,
    pub now: f64,
    pub cases: usize,
}

/// A round against the one before.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Comparison {
    pub at: String,
    pub metrics: BTreeMap<String, Moved>,
    /// The cases with another score: name, metric, before, now.
    pub cases: Vec<(String, String, f64, f64)>,
    /// Cases asked now that the round before did not ask in the same way.
    pub not_compared: usize,
    pub workflow_changed: bool,
    pub models_before: Vec<String>,
    pub cost_before: f64,
}

/// A short name for what a value holds.
pub(crate) fn key_of(value: &impl Serialize) -> String {
    let text = serde_json::to_string(value).unwrap_or_default();
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().take(6).fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// Four decimals: enough to compare, and the same text for the same round.
pub(crate) fn rounded(score: f64) -> f64 {
    (score * 1e4).round() / 1e4
}

pub(crate) fn means(
    cases: &[CaseResult],
    keys: impl Iterator<Item = (String, String)>,
) -> BTreeMap<String, Mean> {
    keys.map(|(name, key)| {
        let scores: Vec<f64> = cases
            .iter()
            .filter_map(|c| c.scores.get(&name))
            .copied()
            .collect();
        let mean = Mean {
            average: rounded(average(&scores)),
            cases: scores.len(),
            key,
        };
        (name, mean)
    })
    .collect()
}

fn average(scores: &[f64]) -> f64 {
    if scores.is_empty() {
        return 0.0;
    }
    scores.iter().sum::<f64>() * ratio(1, scores.len())
}

impl Round {
    pub(crate) fn against(&self, before: &Self) -> Comparison {
        let old: BTreeMap<(&str, &str), &CaseResult> = before
            .cases
            .iter()
            .map(|case| ((case.name.as_str(), case.key.as_str()), case))
            .collect();
        let pairs: Vec<(&CaseResult, &CaseResult)> = self
            .cases
            .iter()
            .filter_map(|case| {
                let old = old.get(&(case.name.as_str(), case.key.as_str()))?;
                Some((*old, case))
            })
            .collect();
        let mut out = Comparison {
            at: before.at.clone(),
            not_compared: self.cases.len() - pairs.len(),
            workflow_changed: before.plan != self.plan,
            models_before: before.models.clone(),
            cost_before: before.spent.cost,
            ..Comparison::default()
        };
        for (name, mean) in &self.metrics {
            if before.metrics.get(name).is_none_or(|b| b.key != mean.key) {
                continue;
            }
            let both: Vec<(&str, f64, f64)> = pairs
                .iter()
                .filter_map(|(old, new)| {
                    let (was, is) = (old.scores.get(name)?, new.scores.get(name)?);
                    Some((new.name.as_str(), *was, *is))
                })
                .collect();
            if both.is_empty() {
                continue;
            }
            let (was, is): (Vec<f64>, Vec<f64>) = both.iter().map(|(_, a, b)| (*a, *b)).unzip();
            let moved = Moved {
                before: rounded(average(&was)),
                now: rounded(average(&is)),
                cases: both.len(),
            };
            out.metrics.insert(name.clone(), moved);
            let changed = both.iter().filter(|(_, a, b)| (a - b).abs() >= 1e-4);
            let changed = changed.map(|(case, a, b)| ((*case).to_owned(), name.clone(), *a, *b));
            out.cases.extend(changed);
        }
        out
    }
}

/// `evals/ai/classify@1` for `workflows/ai/classify@1`.
pub(crate) fn folder(project_dir: &Path, workflow: &str) -> PathBuf {
    let name = workflow.strip_prefix("workflows/").unwrap_or(workflow);
    project_dir.join(FOLDER).join(name)
}

/// The newest round kept, by its file's name, or the one named.
pub(crate) fn before(folder: &Path, named: Option<&str>) -> Result<Option<Round>, BlokError> {
    let path = match named {
        Some(name) => Some(folder.join(format!("{}.json", name.trim_end_matches(".json")))),
        None => newest(folder)?,
    };
    let Some(path) = path else { return Ok(None) };
    let raw = std::fs::read_to_string(&path).map_err(|e| {
        BlokError::invalid_input(format!("No round {}: {e}", path.display()), SCOPE)
    })?;
    serde_json::from_str(&raw).map(Some).map_err(|e| {
        BlokError::invalid_input(format!("{} is not a round: {e}", path.display()), SCOPE)
    })
}

fn newest(folder: &Path) -> Result<Option<PathBuf>, BlokError> {
    if !folder.is_dir() {
        return Ok(None);
    }
    let entries = std::fs::read_dir(folder).map_err(|e| cli_io("read the rounds", &e))?;
    let paths = entries.filter_map(|entry| Some(entry.ok()?.path()));
    Ok(paths
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .max())
}

/// Writes the round and answers where.
pub(crate) fn keep(folder: &Path, round: &Round) -> Result<PathBuf, BlokError> {
    let mut kept = round.clone();
    for case in &mut kept.cases {
        if case.output.to_string().len() > LONGEST_OUTPUT {
            case.output = Value::from("(too long to keep)");
        }
    }
    let name = round.at.replace(':', "-");
    let path = folder.join(format!("{name}.json"));
    let text = serde_json::to_string_pretty(&kept)
        .map_err(|e| BlokError::unexpected(e.to_string(), SCOPE))?;
    std::fs::create_dir_all(folder).map_err(|e| cli_io("make the rounds' folder", &e))?;
    std::fs::write(&path, format!("{text}\n")).map_err(|e| cli_io("keep the round", &e))?;
    Ok(path)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn case(name: &str, key: &str, score: f64) -> CaseResult {
        CaseResult {
            name: name.to_owned(),
            key: key.to_owned(),
            scores: BTreeMap::from([("label".to_owned(), score)]),
            ..CaseResult::default()
        }
    }

    fn round(key: &str, cases: Vec<CaseResult>) -> Round {
        let keys = [("label".to_owned(), key.to_owned())].into_iter();
        Round {
            metrics: means(&cases, keys),
            cases,
            ..Round::default()
        }
    }

    #[test]
    fn only_what_both_rounds_asked_in_the_same_way_is_compared() {
        let before = round(
            "m",
            vec![
                case("a", "1", 1.0),
                case("b", "1", 1.0),
                case("c", "1", 0.0),
            ],
        );
        let now = round(
            "m",
            vec![
                case("a", "1", 0.0),
                case("b", "1", 1.0),
                case("c", "2", 1.0),
            ],
        );
        assert!((now.metrics["label"].average - 0.6667).abs() < 1e-9);
        let found = now.against(&before);
        let moved = &found.metrics["label"];
        assert_eq!((moved.before, moved.now, moved.cases), (1.0, 0.5, 2));
        assert_eq!(found.not_compared, 1);
        assert_eq!(
            found.cases,
            vec![("a".to_owned(), "label".to_owned(), 1.0, 0.0)]
        );
        // Scored in another way: nothing to compare.
        let other = round("n", vec![case("a", "1", 1.0)]);
        assert!(now.against(&other).metrics.is_empty());
    }

    #[test]
    fn the_newest_round_is_the_one_before() {
        let dir = std::env::temp_dir().join(format!("blok-rounds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(before(&dir, None).unwrap(), None);
        for at in [
            "2026-12-26T10:00:00Z",
            "2026-12-27T09:00:00Z",
            "2026-12-26T23:00:00Z",
        ] {
            let mut one = round("m", vec![case("a", "1", 1.0)]);
            one.at = at.to_owned();
            one.cases[0].output = Value::from("x".repeat(9_000));
            keep(&dir, &one).unwrap();
        }
        let last = before(&dir, None).unwrap().unwrap();
        assert_eq!(last.at, "2026-12-27T09:00:00Z");
        assert_eq!(last.cases[0].output, "(too long to keep)");
        let named = before(&dir, Some("2026-12-26T10-00-00Z")).unwrap().unwrap();
        assert_eq!(named.at, "2026-12-26T10:00:00Z");
        assert!(before(&dir, Some("none")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
