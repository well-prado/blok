//! `<workflow>.eval.json` beside a workflow: the cases it is asked and how each answer is scored.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::SCOPE;
use super::metrics::Metric;
use crate::commands::node_test::SetupStatement;
use crate::commands::node_test_http::{FakeResponse, ListsAnswers};
use crate::project::cli_io;

pub(crate) const SUFFIX: &str = ".eval.json";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalFile {
    #[serde(default, rename = "$schema", skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// How each answer is scored, by the name the report shows.
    pub metrics: BTreeMap<String, Metric>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cases: Vec<EvalCase>,
    /// A CSV beside this file with more cases, one a line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csv: Option<String>,
    /// Signs every case in as this subject.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    /// Statements run once on the round's fresh database, after the migrations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<SetupStatement>,
    /// Answers given in place of a node, by its id: the node never runs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stubs: BTreeMap<String, Value>,
    /// Nodes that act outside and may do so for every case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// Made-up connections, by alias: the round then never uses the project's own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connections: BTreeMap<String, BTreeMap<String, String>>,
    /// Answers of a fake HTTP service; every `{{http}}` in the file is its base URL.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub http: Vec<FakeResponse>,
    #[serde(skip)]
    pub(crate) fake_base: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EvalCase {
    pub name: String,
    /// The workflow's request body, or the whole request when every key is a part of one.
    #[serde(default)]
    pub input: Value,
    /// What the metrics compare the answer with, in the shape of the workflow's result.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub expected: Value,
}

impl ListsAnswers for EvalFile {
    fn answers(&self) -> &[FakeResponse] {
        &self.http
    }

    fn served_at(&mut self, base: String) {
        self.fake_base = Some(base);
    }
}

/// `classify.json` (or `.ts`, `.rs`) -> `classify.eval.json`.
pub(crate) fn eval_path(workflow_path: &Path) -> Option<PathBuf> {
    let stem = workflow_path.file_stem()?.to_str()?;
    Some(workflow_path.with_file_name(format!("{stem}{SUFFIX}")))
}

pub(crate) fn read(path: &Path) -> Result<EvalFile, BlokError> {
    let raw = std::fs::read_to_string(path).map_err(|e| cli_io("read the evaluation", &e))?;
    let refuse =
        |why: String| BlokError::invalid_input(format!("{}: {why}", path.display()), SCOPE);
    let file: EvalFile = serde_json::from_str(&raw).map_err(|e| refuse(e.to_string()))?;
    let problems = file.problems();
    if problems.is_empty() {
        Ok(file)
    } else {
        Err(refuse(problems.join("\n")))
    }
}

impl EvalFile {
    /// Whether the round can only use what the file lends it, so it spends nothing.
    pub(crate) fn is_free(&self) -> bool {
        !self.connections.is_empty()
    }

    fn problems(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .metrics
            .iter()
            .filter_map(|(name, metric)| Some(format!("metrics.{name} {}", metric.problem()?)))
            .collect();
        if self.metrics.is_empty() {
            out.push("\"metrics\" is empty, so nothing would be scored.".to_owned());
        }
        if self.cases.is_empty() && self.csv.is_none() {
            out.push("there are no \"cases\" and no \"csv\".".to_owned());
        }
        out.extend(repeated(&self.cases));
        out
    }

    /// The cases of the CSV, read from the rows `csv/parse@1` answers, after the file's own.
    pub(crate) fn add_rows(&mut self, rows: &Value) -> Result<(), String> {
        let rows = rows.as_array().map_or(&[][..], Vec::as_slice);
        for (index, row) in rows.iter().enumerate() {
            let case = row_case(index, row)?;
            self.cases.push(case);
        }
        let problems = repeated(&self.cases);
        match problems.first() {
            Some(first) => Err(first.clone()),
            None if self.cases.is_empty() => Err("the CSV has no cases.".to_owned()),
            None => Ok(()),
        }
    }
}

/// A round is compared with the last one case by case, by name.
fn repeated(cases: &[EvalCase]) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    cases
        .iter()
        .filter(|case| !seen.insert(case.name.as_str()))
        .map(|case| format!("two cases are named \"{}\".", case.name))
        .collect()
}

/// One line of the CSV: `name`, `input.<path>`, `expected.<path>`; a header ending in `:json` holds
/// JSON, any other text. An empty cell is left out.
fn row_case(index: usize, row: &Value) -> Result<EvalCase, String> {
    let line = index + 2;
    let mut case = json!({});
    for (header, cell) in row.as_object().into_iter().flatten() {
        let text = cell.as_str().unwrap_or_default();
        if text.is_empty() {
            continue;
        }
        let (path, value) = match header.trim().strip_suffix(":json") {
            Some(path) => {
                let value = serde_json::from_str(text)
                    .map_err(|e| format!("line {line} of the CSV, {header}: {e}"))?;
                (path, value)
            }
            None => (header.trim(), Value::from(text)),
        };
        let part = path.split('.').next().unwrap_or_default();
        if path != "name" && !["input", "expected"].contains(&part) {
            return Err(format!(
                "the CSV's column \"{path}\" is not name, input.<field> or expected.<field>."
            ));
        }
        put(&mut case, path, value);
    }
    if case.get("name").is_none() {
        case["name"] = json!(format!("line {line}"));
    }
    serde_json::from_value(case).map_err(|e| format!("line {line} of the CSV: {e}"))
}

fn put(into: &mut Value, path: &str, value: Value) {
    let mut at = into;
    for part in path.split('.') {
        if !at.is_object() {
            *at = Value::Object(Map::new());
        }
        let Value::Object(map) = at else { return };
        at = map.entry(part.to_owned()).or_insert(Value::Null);
    }
    *at = value;
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn file(value: Value) -> EvalFile {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_csv_line_is_a_case() {
        let mut eval =
            file(json!({ "metrics": { "label": { "equal": "label" } }, "csv": "a.csv" }));
        assert_eq!(eval.problems(), Vec::<String>::new());
        eval.add_rows(&json!([
            { "name": "refund", "input.text": "Charged twice", "input.labels:json": "[\"a\",\"b\"]",
              "expected.label": "a" },
            { "name": "", "input.text": "12", "input.labels:json": "", "expected.label": "b" },
        ]))
        .unwrap();
        assert_eq!(eval.cases[0].input["labels"], json!(["a", "b"]));
        assert_eq!(eval.cases[0].expected, json!({ "label": "a" }));
        assert_eq!(eval.cases[1].name, "line 3");
        assert_eq!(eval.cases[1].input, json!({ "text": "12" }));
        let bad = |row: Value| file(json!({ "metrics": {} })).add_rows(&json!([row]));
        assert!(bad(json!({ "text": "x" })).unwrap_err().contains("column"));
        assert!(
            bad(json!({ "input.n:json": "{" }))
                .unwrap_err()
                .contains("line 2")
        );
    }

    #[test]
    fn a_file_that_scores_nothing_is_refused() {
        let said = file(json!({ "metrics": {} })).problems().join("\n");
        assert!(said.contains("nothing would be scored") && said.contains("no \"csv\""));
        let twice = file(
            json!({ "metrics": { "l": { "equal": "l", "similar": "l" } },
            "cases": [{ "name": "a" }, { "name": "a" }] }),
        );
        let said = twice.problems().join("\n");
        assert!(said.contains("metrics.l"), "{said}");
        assert!(said.contains("two cases are named \"a\""), "{said}");
    }
}
