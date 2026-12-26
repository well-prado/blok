//! Named queries, `queries/<name>.sql`, for `db/query@1`, `db/write@1` and `db/touch@1`. A query takes `:name`
//! parameters, turned into `$1, $2, …` once when the engine is built; a step passes them by name
//! (`"params": { "merchant": "${auth.subject}" }`), checked against the query before any run.

use std::collections::{BTreeMap, BTreeSet};

use blok_domain::{BlokError, Branch, Entry, Problem, Step, Workflow};
use serde_json::Value;

use crate::ports::{SqlExpect, SqlStatement};

/// The system nodes that run a named query.
pub(crate) const QUERY_NODES: [&str; 3] = ["db/query@1", "db/write@1", "db/touch@1"];

/// A query with its `:name` parameters numbered, in the order they first appear.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedQuery {
    pub sql: String,
    pub params: Vec<String>,
}

/// Numbers the `:name` parameters of `text`, outside strings, quoted names and comments; `::`
/// casts stay as they are. A `$1` in the text is refused: parameters go by name.
/// shortcut: a `:name` inside a dollar-quoted body or an array slice `a[x:y]` is still read as a
/// parameter; parse those when a query needs them.
pub fn parse(text: &str) -> Result<NamedQuery, String> {
    let chars: Vec<char> = text.chars().collect();
    let (mut sql, mut params) = (String::with_capacity(text.len()), Vec::<String>::new());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        let skip_to = match (c, next) {
            ('\'' | '"', _) => closing(&chars, i + 1, &c.to_string()),
            ('-', Some('-')) => closing(&chars, i + 2, "\n"),
            ('/', Some('*')) => closing(&chars, i + 2, "*/"),
            (':', Some(':')) => i + 2,
            ('$', Some(d)) if d.is_ascii_digit() => {
                return Err("Use :name parameters, not $1.".to_owned());
            }
            (':', Some(n)) if n.is_ascii_alphabetic() || n == '_' => {
                let end = (i + 1..chars.len())
                    .find(|&j| !(chars[j].is_ascii_alphanumeric() || chars[j] == '_'))
                    .unwrap_or(chars.len());
                let name: String = chars[i + 1..end].iter().collect();
                let at = params.iter().position(|p| *p == name).unwrap_or_else(|| {
                    params.push(name);
                    params.len() - 1
                });
                sql.push('$');
                sql.push_str(&(at + 1).to_string());
                i = end;
                continue;
            }
            _ => i + 1,
        };
        sql.extend(&chars[i..skip_to.min(chars.len())]);
        i = skip_to;
    }
    Ok(NamedQuery { sql, params })
}

/// The index just past the first `end` at or after `from`, or the end of the text.
fn closing(chars: &[char], from: usize, end: &str) -> usize {
    let end: Vec<char> = end.chars().collect();
    (from..chars.len())
        .find(|&j| chars[j..].starts_with(&end))
        .map_or(chars.len(), |j| j + end.len())
}

/// Parses every query; a query that does not parse is a problem named by its file.
pub fn named_queries(
    texts: &BTreeMap<String, String>,
) -> (BTreeMap<String, NamedQuery>, Vec<Problem>) {
    let mut problems = Vec::new();
    let parsed = texts
        .iter()
        .filter_map(|(name, text)| match parse(text) {
            Ok(query) => Some((name.clone(), query)),
            Err(why) => {
                let hint = "Fix the file: a parameter is written as :name.";
                let line = format!("queries/{name}.sql: {why}");
                let mut problem = Problem::new("bad-query", hint, line);
                problem.file = Some(format!("queries/{name}.sql"));
                problems.push(problem);
                None
            }
        })
        .collect();
    (parsed, problems)
}

/// Each `db/query@1` and `db/write@1` step names a query that exists, and passes exactly its
/// parameters.
pub fn check_queries(
    workflows: &[(String, Workflow)],
    queries: &BTreeMap<String, NamedQuery>,
) -> Vec<Problem> {
    let mut problems = Vec::new();
    for (id, wf) in workflows {
        visit(&wf.steps, &mut |step| {
            if let Some(why) = step_problem(step, queries) {
                let hint = "Name the query in \"query\" and pass its parameters in \"params\".";
                let line = format!("{id}: step \"{}\": {why}", step.name);
                let mut problem = Problem::new("bad-query", hint, line).placed(workflows);
                problem.field = Some("inputs".to_owned());
                problems.push(problem);
            }
        });
    }
    problems
}

fn step_problem(step: &Step, queries: &BTreeMap<String, NamedQuery>) -> Option<String> {
    if !QUERY_NODES.contains(&step.node.as_str()) {
        return None;
    }
    let input = |key: &str| step.inputs.iter().find(|(k, _)| *k == key).map(|(_, v)| v);
    let Some(Value::String(name)) = input("query").filter(|q| !q.to_string().contains("${")) else {
        return Some(
            "\"query\" must name a file in queries/ (`portal/sales` for queries/portal/sales.sql)."
                .to_owned(),
        );
    };
    let Some(query) = queries.get(name) else {
        return Some(format!("there is no queries/{name}.sql."));
    };
    let given: BTreeSet<&str> = match input("params") {
        Some(Value::Object(map)) => map.keys().map(String::as_str).collect(),
        None => BTreeSet::new(),
        Some(_) => {
            return Some("\"params\" must be an object of the query's parameters.".to_owned());
        }
    };
    let wanted: BTreeSet<&str> = query.params.iter().map(String::as_str).collect();
    let missing: Vec<&str> = wanted.difference(&given).copied().collect();
    let extra: Vec<&str> = given.difference(&wanted).copied().collect();
    (!missing.is_empty() || !extra.is_empty()).then(|| {
        format!(
            "queries/{name}.sql takes {:?}; missing {missing:?}, unknown {extra:?}.",
            query.params
        )
    })
}

/// Calls `each` on every step of `entries`, those of blocks, branches, undos and `onError` too.
pub fn visit(entries: &[Entry], each: &mut impl FnMut(&Step)) {
    for entry in entries {
        match entry {
            Entry::Step(step) => {
                each(step);
                for nested in [&step.on_error, &step.undo].into_iter().flatten() {
                    visit(nested, each);
                }
            }
            Entry::Parallel { parallel } => visit(parallel, each),
            Entry::Transaction(tx) => visit(&tx.steps, each),
            Entry::Conditions { conditions } => {
                for branch in conditions {
                    match branch {
                        Branch::If { steps, .. } | Branch::Else { steps } => visit(steps, each),
                    }
                }
            }
            Entry::Fail(_) | Entry::Wait(_) => {}
        }
    }
}

/// The statement a step runs: its query, and its params in the query's order (a param that
/// rendered to nothing binds `null`).
pub(crate) fn statement(
    queries: &BTreeMap<String, NamedQuery>,
    input: &Value,
    expect: Option<SqlExpect>,
    node: &str,
) -> Result<SqlStatement, BlokError> {
    let name = input
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let Some(query) = queries.get(name) else {
        return Err(BlokError::invalid_input(
            format!("There is no queries/{name}.sql."),
            node,
        ));
    };
    let params = query
        .params
        .iter()
        .map(|p| {
            input
                .pointer(&format!("/params/{p}"))
                .cloned()
                .unwrap_or(Value::Null)
        })
        .collect();
    Ok(SqlStatement {
        sql: query.sql.clone(),
        params,
        expect,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_parameters_become_numbered_outside_strings_comments_and_casts() {
        let q = parse(
            "SELECT id, total::text, ':skip' AS s, \"a:b\" -- :nope\n\
             FROM sales /* :no */ WHERE merchant = :merchant AND (:status IS NULL OR status = :status) AND m = :merchant",
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(q.params, vec!["merchant", "status"]);
        assert_eq!(
            q.sql,
            "SELECT id, total::text, ':skip' AS s, \"a:b\" -- :nope\n\
             FROM sales /* :no */ WHERE merchant = $1 AND ($2 IS NULL OR status = $2) AND m = $1"
        );
        assert!(parse("SELECT * FROM t WHERE id = $1").is_err());
        assert_eq!(parse("SELECT 'it''s :x'").map(|q| q.params), Ok(vec![]));
    }
}
