//! Reads of the first row of a query that may return none (BLOK-745): `${user.rows.0.email}`
//! passes the check and fails the run (`workflow_ref`) the first time nobody has that id. The
//! check reads each query's statement to tell which ones always return a row.

use std::collections::{BTreeMap, BTreeSet};

use blok_domain::{JsonSchema, NodeContract, Problem, Step, Workflow};
use serde_json::Value;

use crate::commands::query_types::visit_mut;

/// The reads of a field of a row that may not be there. `known` is what the check already found.
pub(crate) fn first_row_reads(
    workflows: &[(String, Workflow)],
    contracts: &BTreeMap<String, NodeContract>,
    queries: &BTreeMap<String, String>,
    known: &[Problem],
) -> Vec<Problem> {
    let mut workflows = workflows.to_vec();
    let mut some = false;
    for (_, workflow) in &mut workflows {
        visit_mut(&mut workflow.steps, &mut |step| {
            if may_return_none(step, queries) {
                some |= tell_rows_may_be_empty(step);
            }
        });
    }
    if !some {
        return Vec::new();
    }
    let known: BTreeSet<String> = known.iter().map(ToString::to_string).collect();
    let mut found = blok_domain::find_problems(&workflows, contracts).0;
    found.retain(|p| p.code == "may-be-null" && !known.contains(&p.to_string()));
    found
}

/// Whether `step` runs a named query whose statement may return no row, with no `expect`.
fn may_return_none(step: &Step, queries: &BTreeMap<String, String>) -> bool {
    if !["db/query@1", "db/write@1", "db/touch@1"].contains(&step.node.as_str()) {
        return false;
    }
    let input = |name: &str| step.inputs.iter().find(|(key, _)| key.as_str() == name);
    if let Some((_, expect)) = input("expect") {
        return expect == &Value::from(0);
    }
    let query = input("query").and_then(|(_, value)| value.as_str());
    let text = query.and_then(|name| queries.get(name));
    text.is_some_and(|text| !always_returns_a_row(text))
}

/// Marks the step's `rows` as a list that may be empty; false when its `output` says otherwise.
fn tell_rows_may_be_empty(step: &mut Step) -> bool {
    let output = step.output.get_or_insert_with(Box::default);
    let props = output.properties.get_or_insert_default();
    let rows = props
        .entry("rows".to_owned())
        .or_insert_with(|| JsonSchema::array(JsonSchema::any()));
    if rows.min_items.is_some() {
        return false;
    }
    rows.min_items = Some(0);
    true
}

/// Whether the statement returns a row whatever the tables hold: a total (`count(*)` with no
/// `GROUP BY`), a `SELECT` with no `FROM`, or an `INSERT` of written values that skips none.
fn always_returns_a_row(sql: &str) -> bool {
    let words = outer_words(sql);
    let at = |word: &str| words.iter().position(|(w, _)| w == word);
    let verb = words
        .iter()
        .find(|(word, _)| ["select", "insert", "update", "delete", "values"].contains(&&**word));
    let narrows = ["having", "limit", "offset", "except", "intersect"];
    match verb.map(|(word, _)| word.as_str()) {
        Some("values") => true,
        Some("insert") => {
            at("values").is_some() && at("nothing").is_none() && at("where").is_none()
        }
        Some("select") if narrows.iter().any(|word| at(word).is_some()) => {
            // `LIMIT 1` of a total still returns it.
            at("limit").is_some()
                && narrows.iter().filter(|word| at(word).is_some()).count() == 1
                && returns_a_total(&words)
        }
        Some("select") => {
            let whole = at("where").is_none();
            let from = at("from").map(|from| &words[from..]);
            returns_a_total(&words) || (whole && from.is_none_or(keeps_a_row))
        }
        _ => false,
    }
}

/// `FROM (SELECT 1 AS one) here LEFT JOIN ..`: a row whatever the joined tables hold.
fn keeps_a_row(from: &[(String, String)]) -> bool {
    let first = from.first().is_some_and(|(_, inside)| {
        let words = outer_words(inside);
        let lists = words
            .first()
            .is_some_and(|(word, _)| ["select", "values", "with"].contains(&word.as_str()));
        lists && always_returns_a_row(inside)
    });
    let before = |at: usize, back: usize| at.checked_sub(back).map(|at| from[at].0.as_str());
    let joins_keep = from
        .iter()
        .enumerate()
        .all(|(at, (word, _))| match word.as_str() {
            "," | "group" => false,
            "join" => {
                let side = match before(at, 1) {
                    Some("outer") => before(at, 2),
                    side => side,
                };
                matches!(side, Some("left" | "full"))
            }
            _ => true,
        });
    first && joins_keep
}

fn returns_a_total(words: &[(String, String)]) -> bool {
    let end = words.iter().position(|(word, _)| word == "from");
    let start = words.iter().position(|(word, _)| word == "select");
    let (Some(start), Some(end)) = (start, end) else {
        return false;
    };
    words.iter().all(|(word, _)| word != "group")
        && (start..end).any(|at| {
            let over = words.get(at + 1).is_some_and(|(next, _)| next == "over");
            let (word, inside) = &words[at];
            !over && !inside.is_empty() && (is_total(word) || holds_a_total(inside))
        })
}

/// A total inside a call or parentheses (`coalesce(sum(cents), 0)`), not one of a subselect.
fn holds_a_total(inside: &str) -> bool {
    let words = outer_words(inside);
    if words.first().is_some_and(|(word, _)| word == "select") {
        return false;
    }
    words
        .iter()
        .any(|(word, inner)| !inner.is_empty() && (is_total(word) || holds_a_total(inner)))
}

fn is_total(word: &str) -> bool {
    const TOTALS: [&str; 17] = [
        "count",
        "sum",
        "avg",
        "min",
        "max",
        "total",
        "bool_and",
        "bool_or",
        "every",
        "array_agg",
        "string_agg",
        "group_concat",
        "json_agg",
        "jsonb_agg",
        "json_object_agg",
        "jsonb_object_agg",
        "json_group_array",
    ];
    TOTALS.contains(&word)
}

/// The words and commas of `sql` outside parentheses, texts and comments, in lower case, each with what the
/// parentheses right after it hold.
fn outer_words(sql: &str) -> Vec<(String, String)> {
    let mut words: Vec<(String, String)> = Vec::new();
    let mut rest = sql;
    while let Some(first) = rest.chars().next() {
        let taken = if first == '\'' || first == '"' {
            rest[1..].find(first).map_or(rest.len(), |end| end + 2)
        } else if rest.starts_with("--") {
            rest.find('\n').unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            rest.find("*/").map_or(rest.len(), |end| end + 2)
        } else if first == '(' {
            let end = closing(rest);
            let inside = rest[1..end].to_owned();
            match words.last_mut() {
                Some((_, held)) if held.is_empty() => *held = inside,
                _ => words.push((String::new(), inside)),
            }
            (end + 1).min(rest.len())
        } else if first == '_' || first.is_alphanumeric() {
            let ends = |c: char| c != '_' && !c.is_alphanumeric();
            let end = rest.find(ends).unwrap_or(rest.len());
            words.push((rest[..end].to_ascii_lowercase(), String::new()));
            end
        } else {
            if first == ',' {
                words.push((",".to_owned(), String::new()));
            }
            first.len_utf8()
        };
        rest = &rest[taken..];
    }
    words
}

/// Where the parenthesis `text` starts with closes; its end when it does not.
fn closing(text: &str) -> usize {
    let (mut open, mut quote) = (0_usize, None);
    for (at, c) in text.char_indices() {
        if let Some(q) = quote {
            if q == c {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '(' => open += 1,
            ')' => {
                open -= 1;
                if open == 0 {
                    return at;
                }
            }
            _ => {}
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// What is told of a route that answers `email` of the first row of `sql`, run by a step with
    /// the fields of `step`, after `before`.
    fn told(node: &str, sql: &str, step: &Value, before: &Value) -> Vec<String> {
        let mut q = json!({ "name": "q", "node": node, "inputs": { "query": "find" } });
        for (key, value) in step.as_object().cloned().unwrap_or_default() {
            q[key] = value;
        }
        let mut steps = vec![q];
        steps.extend(before.as_array().cloned().unwrap_or_default());
        let workflow = json!({ "name": "find", "version": "1.0.0", "steps": steps,
            "trigger": { "http": { "method": "GET", "path": "/find", "errors": { "not_found": 404, "sql_expect_failed": 404 } } },
            "result": { "email": "${q.rows.0.email}" } });
        let workflows = [(
            "workflows/find@1".to_owned(),
            serde_json::from_value(workflow).unwrap(),
        )];
        let queries = BTreeMap::from([("find".to_owned(), sql.to_owned())]);
        let contracts = crate::project::with_system_contracts(&BTreeMap::new());
        let known = blok_domain::find_problems(&workflows, &contracts).0;
        let known_texts: Vec<String> = known.iter().map(ToString::to_string).collect();
        assert_eq!(known_texts, Vec::<String>::new());
        let found = first_row_reads(&workflows, &contracts, &queries, &known);
        found.iter().map(ToString::to_string).collect()
    }

    const FIND: &str = "SELECT email FROM users WHERE id = :id";

    #[test]
    fn a_field_of_a_row_that_may_not_be_there_is_told() {
        let found = told("db/query@1", FIND, &json!({}), &json!([]));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("${q.rows.0}, which may be null"));
        // The type of the row does not say there is one; its `output` can.
        let row = json!({ "type": "object", "properties": { "email": { "type": "string" } } });
        let output =
            |list: Value| json!({ "output": { "type": "object", "properties": { "rows": list } } });
        let list = json!({ "type": "array", "items": row });
        assert_eq!(told("db/query@1", FIND, &output(list), &json!([])).len(), 1);
        let one = json!({ "type": "array", "items": row, "minItems": 1 });
        assert_eq!(
            told("db/query@1", FIND, &output(one), &json!([])),
            Vec::<String>::new()
        );
        let one = json!({ "inputs": { "query": "find", "expect": 1 } });
        assert_eq!(
            told("db/query@1", FIND, &one, &json!([])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_row_proved_there_is_not_told() {
        let fail = |test: &str| json!([{ "fail": "not_found", "status": 404, "message": "None.", "if": test }]);
        for test in ["${q.rows.0} == null", "${q.rows.0.email} == null"] {
            assert_eq!(
                told("db/query@1", FIND, &json!({}), &fail(test)),
                Vec::<String>::new(),
                "{test}"
            );
        }
        let sql = "UPDATE users SET seen = 1 WHERE id = :id RETURNING email";
        for test in ["!= 1", "== 0", "< 1", "<= 0"] {
            let before = fail(&format!("${{q.rowsAffected}} {test}"));
            assert_eq!(
                told("db/write@1", sql, &json!({}), &before),
                Vec::<String>::new(),
                "{test}"
            );
        }
        for test in ["== 1", "> 1", "== 2"] {
            let before = fail(&format!("${{q.rowsAffected}} {test}"));
            assert_eq!(
                told("db/write@1", sql, &json!({}), &before).len(),
                1,
                "{test}"
            );
        }
    }

    #[test]
    fn a_statement_says_whether_it_always_returns_a_row() {
        for sql in [
            "SELECT count(*) AS n FROM users",
            "SELECT COALESCE(sum(cents), 0)::bigint AS n FROM paid WHERE day = :day LIMIT 1",
            "SELECT (SELECT email FROM users WHERE id = 1) AS email, 'from where' AS x -- from t",
            "WITH paid AS (SELECT * FROM o WHERE x) SELECT max(at) FILTER (WHERE y) AS at FROM paid",
            "INSERT INTO users (id) VALUES (:id) ON CONFLICT (id) DO UPDATE SET id = :id RETURNING id",
            "/* find ( */ SELECT 1 AS n",
            "SELECT w.id FROM (SELECT 1 AS one) here LEFT JOIN w ON w.id = :id LEFT OUTER JOIN x ON true",
        ] {
            assert!(always_returns_a_row(sql), "{sql}");
        }
        for sql in [
            FIND,
            "SELECT count FROM users",
            "SELECT day, count(*) AS n FROM paid GROUP BY day",
            "SELECT count(*) AS n FROM paid HAVING count(*) > 1",
            "SELECT count(*) AS n FROM paid OFFSET 1",
            "SELECT count(*) OVER () AS n FROM users",
            "SELECT id, (SELECT count(*) FROM o WHERE o.u = users.id) AS n FROM users",
            "SELECT 1 AS n WHERE :a = 1",
            "SELECT w.id FROM (SELECT 1 AS one) here JOIN w ON w.id = :id",
            "SELECT w.id FROM (SELECT 1 AS one) here, w",
            "SELECT w.id FROM (SELECT 1 AS one) here LEFT JOIN w ON true WHERE w.id = :id",
            "SELECT w.id FROM (SELECT id FROM users) here LEFT JOIN w ON true",
            "INSERT INTO users (id) VALUES (:id) ON CONFLICT DO NOTHING RETURNING id",
            "INSERT INTO users SELECT * FROM old RETURNING id",
            "UPDATE users SET a = 1 RETURNING id",
        ] {
            assert!(!always_returns_a_row(sql), "{sql}");
        }
    }
}
