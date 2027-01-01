//! `-- blok:not-null subscriber, total` in the comments a `queries/<name>.sql` starts with: columns
//! the author knows are never null where the database cannot say so (BLOK-747), as the answer of a
//! SQL function. `blokctl check` types them so for every reader, and `blokctl test` fails the case
//! in which one is null.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, Workflow};
use blok_engine::{Next, StepCall, StepFailure, StepLayer, StepOutcome};
use blok_store_sql::{DescribedColumn, DescribedQueries};
use serde_json::Value;

use crate::commands::query_types::{step_query_name, visit};

const MARKER: &str = "blok:not-null";

/// Queries a note names; the rest is a count.
const LISTED: usize = 3;

/// The columns the comments `text` starts with say are never null, as written.
pub(crate) fn not_null_columns(text: &str) -> BTreeSet<&str> {
    let mut columns = BTreeSet::new();
    let mut rest = text.trim_start();
    loop {
        if let Some(comment) = rest.strip_prefix("--") {
            let (line, after) = comment.split_once('\n').unwrap_or((comment, ""));
            let names = line.trim().strip_prefix(MARKER);
            let whole = |n: &&str| n.is_empty() || n.starts_with(char::is_whitespace);
            if let Some(names) = names.filter(whole) {
                columns.extend(names.split(',').map(str::trim));
            }
            rest = after.trim_start();
        } else if let Some(comment) = rest.strip_prefix("/*") {
            let after = comment.split_once("*/").map_or("", |(_, after)| after);
            rest = after.trim_start();
        } else {
            return columns;
        }
    }
}

/// Makes the declared columns of each described query not null.
pub(crate) fn mark(
    described: &mut BTreeMap<String, Vec<DescribedColumn>>,
    texts: &BTreeMap<String, String>,
) {
    for (name, columns) in described {
        let declared = texts.get(name).map(|text| not_null_columns(text));
        let declared = declared.unwrap_or_default();
        for column in columns {
            if declared.contains(column.name.as_str()) {
                column.nullable = Some(false);
            }
        }
    }
}

/// The declared names that are no column of their query, and a note on the queries this database
/// could not say it of: it does not describe them, or every step runs them on another one.
pub(crate) fn unknown_columns(
    texts: &BTreeMap<String, String>,
    workflows: &[(String, Workflow)],
    described: &DescribedQueries,
) -> (Vec<String>, String) {
    let elsewhere = only_elsewhere(workflows);
    let (mut problems, mut unchecked) = (Vec::new(), Vec::new());
    for (name, text) in texts {
        let declared = not_null_columns(text);
        if declared.is_empty() {
            continue;
        }
        let columns = described.columns.get(name);
        let Some(columns) = columns.filter(|_| !elsewhere.contains(name)) else {
            unchecked.push(format!("queries/{name}.sql"));
            continue;
        };
        let returned: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
        for column in declared.iter().filter(|c| !returned.contains(*c)) {
            problems.push(format!(
                "queries/{name}.sql: \"-- {MARKER}\" names \"{column}\", which is not a column of the query; it returns: {}.",
                returned.join(", ")
            ));
        }
    }
    (problems, unchecked_note(&unchecked))
}

fn unchecked_note(files: &[String]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let more = match files.len().saturating_sub(LISTED) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    let named = files[..files.len().min(LISTED)].join(", ");
    format!(
        "\nNot null: the columns \"-- {MARKER}\" names in {named}{more} were not checked: this \
         database cannot describe the query (pass --db <postgres server>), or its steps run it on \
         another one.\n"
    )
}

/// The queries steps run only through a `db` connection.
fn only_elsewhere(workflows: &[(String, Workflow)]) -> BTreeSet<String> {
    let (mut here, mut elsewhere) = (BTreeSet::new(), BTreeSet::new());
    for (_, workflow) in workflows {
        visit(&workflow.steps, &mut |step| {
            if let Some(name) = step_query_name(step) {
                let on = if step.connect.is_empty() {
                    &mut here
                } else {
                    &mut elsewhere
                };
                on.insert(name.to_owned());
            }
        });
    }
    elsewhere.retain(|name| !here.contains(name));
    elsewhere
}

/// Fails, on a test bench, the step whose query returns null in a declared column, and keeps why:
/// the case fails with it even where the workflow answers the error itself.
#[derive(Default)]
pub(crate) struct NotNullWatch {
    declared: BTreeMap<String, BTreeSet<String>>,
    broken: Mutex<Vec<String>>,
}

impl NotNullWatch {
    pub(crate) fn new(texts: &BTreeMap<String, String>) -> Arc<Self> {
        let owned = |text: &String| -> BTreeSet<String> {
            let columns = not_null_columns(text).into_iter();
            columns.map(str::to_owned).collect()
        };
        let declared = texts.iter().map(|(name, text)| (name.clone(), owned(text)));
        Arc::new(Self {
            declared: declared.filter(|(_, names)| !names.is_empty()).collect(),
            broken: Mutex::default(),
        })
    }

    /// `outcome` of a case, or the nulls found since the last call.
    pub(crate) fn judge(&self, outcome: Result<(), String>) -> Result<(), String> {
        let mut broken = self.broken.lock().unwrap_or_else(PoisonError::into_inner);
        let found = std::mem::take(&mut *broken);
        if found.is_empty() {
            return outcome;
        }
        Err(found.join("\n"))
    }

    /// What to say of the first declared column that is null in `output`.
    fn null_in(&self, query: &str, output: &Value) -> Option<String> {
        let columns = self.declared.get(query)?;
        let rows = output.get("rows")?.as_array()?;
        rows.iter().enumerate().find_map(|(at, row)| {
            let null = |column: &&String| row.get(column.as_str()) == Some(&Value::Null);
            let column = columns.iter().find(null)?;
            Some(format!(
                "queries/{query}.sql: column \"{column}\" is null in row {at}, and the file says \"-- {MARKER} {column}\". Make the query never return null there, or take the column out of the comment."
            ))
        })
    }
}

#[async_trait]
impl StepLayer for NotNullWatch {
    fn applies(&self, req: &StepCall) -> bool {
        !self.declared.is_empty()
            && ["db/query@1", "db/write@1", "db/touch@1"].contains(&req.contract.id.as_str())
    }

    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let node = req.contract.id.clone();
        let query = req.input.get("query").and_then(Value::as_str);
        let query = query.unwrap_or_default().to_owned();
        let done = next.run(req).await?;
        let Some(why) = self.null_in(&query, &done.output) else {
            return Ok(done);
        };
        let mut broken = self.broken.lock().unwrap_or_else(PoisonError::into_inner);
        broken.push(why.clone());
        Err(StepFailure {
            error: BlokError::new("not_null_broken", why, node, ErrorCategory::Validation),
            attempts: done.attempts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn columns(text: &str) -> Vec<&str> {
        not_null_columns(text).into_iter().collect()
    }

    fn described(name: &str, columns: &[&str]) -> DescribedQueries {
        let column = |name: &&str| DescribedColumn {
            name: (*name).to_owned(),
            kind: None,
            nullable: None,
        };
        let columns = columns.iter().map(column).collect();
        DescribedQueries {
            columns: BTreeMap::from([(name.to_owned(), columns)]),
            errors: BTreeMap::new(),
        }
    }

    fn texts(text: &str) -> BTreeMap<String, String> {
        BTreeMap::from([("subs/get".to_owned(), text.to_owned())])
    }

    #[test]
    fn the_leading_comments_name_one_or_more_columns() {
        let one = "-- blok:not-null total\nSELECT 1 AS total";
        assert_eq!(columns(one), ["total"]);
        let two = "-- blok:not-null subscriber, total\nSELECT f()";
        assert_eq!(columns(two), ["subscriber", "total"]);
        let several = "\n-- One subscriber.\r\n--blok:not-null b\r\n/* why:\n it builds */\n\n-- blok:not-null a ,c\nSELECT f()";
        assert_eq!(columns(several), ["a", "b", "c"]);
        let other = "-- blok:not-nullable a\nSELECT f()";
        assert_eq!(columns(other), Vec::<&str>::new());
    }

    #[test]
    fn a_comment_that_is_not_at_the_top_says_nothing() {
        for text in [
            "SELECT f() AS a\n-- blok:not-null a",
            "SELECT -- blok:not-null a\n f() AS a",
            "SELECT '\n-- blok:not-null a\n' AS a",
            "/* -- blok:not-null a */ SELECT f() AS a",
        ] {
            assert!(columns(text).is_empty(), "{text}");
        }
    }

    #[test]
    fn declared_columns_become_not_null_and_the_others_stay() {
        let mut found = described("subs/get", &["subscriber", "note"]);
        let text = texts("-- blok:not-null subscriber\nSELECT 1");
        mark(&mut found.columns, &text);
        let columns = found.columns["subs/get"].iter();
        let nullable: Vec<_> = columns.map(|c| c.nullable).collect();
        assert_eq!(nullable, [Some(false), None]);
    }

    #[test]
    fn a_name_that_is_no_column_is_a_problem_with_its_file() {
        let found = described("subs/get", &["subscriber"]);
        let of = |text: &str| unknown_columns(&texts(text), &[], &found);
        let (problems, note) = of("-- blok:not-null subscriber, totl\nSELECT 1");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].starts_with("queries/subs/get.sql:") && problems[0].contains("\"totl\""),
            "{problems:?}"
        );
        assert_eq!(note, "");
        assert_eq!(of("-- blok:not-null\nSELECT 1").0.len(), 1);
        let right = of("-- blok:not-null subscriber\nSELECT 1");
        assert_eq!(right.0, Vec::<String>::new());
    }

    #[test]
    fn a_query_the_database_cannot_describe_is_noted() {
        let text = texts("-- blok:not-null subscriber\nSELECT 1");
        let (problems, note) = unknown_columns(&text, &[], &DescribedQueries::default());
        assert!(problems.is_empty(), "{problems:?}");
        assert!(
            note.contains("queries/subs/get.sql were not checked"),
            "{note}"
        );
    }

    #[test]
    fn a_null_in_a_declared_column_is_found_and_no_row_is_not() {
        let watch = NotNullWatch::new(&texts("-- blok:not-null a\nSELECT 1"));
        let null_in = |query: &str, rows: Value| watch.null_in(query, &json!({ "rows": rows }));
        assert_eq!(null_in("subs/get", json!([])), None);
        assert_eq!(null_in("subs/get", json!([{ "a": 1, "b": null }])), None);
        let why = null_in("subs/get", json!([{ "a": 1 }, { "a": null }])).unwrap();
        assert!(
            why.contains("queries/subs/get.sql: column \"a\" is null in row 1"),
            "{why}"
        );
        assert_eq!(null_in("other", json!([{ "a": null }])), None);
    }
}
