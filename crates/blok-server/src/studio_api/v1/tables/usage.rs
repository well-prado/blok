//! Which workflows write and read each table: from the SQL of their queries and of the handlers
//! they run. What a handler puts together as it runs is not seen.

use std::collections::{BTreeMap, BTreeSet};

use blok_domain::{Step, Workflow};
use serde_json::Value;

use crate::studio_api::shelf::Shelf;
use crate::studio_api::v1::links::each_step;

type ByTable = BTreeMap<String, BTreeSet<String>>;

#[derive(Debug, Default)]
pub(super) struct Usage {
    writes: ByTable,
    reads: ByTable,
}

/// The tables one text of SQL touches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Touched {
    pub(super) writes: BTreeSet<String>,
    pub(super) reads: BTreeSet<String>,
}

impl Usage {
    pub(super) fn of<'a>(
        workflows: &[(String, Workflow)],
        shelf: Option<&dyn Shelf>,
        tables: impl Iterator<Item = &'a str>,
    ) -> Self {
        let mut usage = Self::default();
        let Some(shelf) = shelf else {
            return usage;
        };
        let tables: BTreeSet<&str> = tables.collect();
        let code = shelf.code_of(&nodes_of(workflows));
        // A query or a handler many steps use is read once.
        let mut known: BTreeMap<(bool, &str), Touched> = BTreeMap::new();
        for (id, workflow) in workflows {
            each_step(&workflow.steps, "/steps", &mut |step, _| {
                let Some((is_query, name)) = source(step) else {
                    return;
                };
                let touched = known.entry((is_query, name)).or_insert_with(|| {
                    let sql = is_query.then(|| shelf.query(name)).flatten();
                    let text = sql.as_ref().or_else(|| code.get(name));
                    touched(text.map_or("", String::as_str), &tables)
                });
                add(&mut usage.writes, &touched.writes, id);
                add(&mut usage.reads, &touched.reads, id);
            });
        }
        usage
    }

    pub(super) fn writes(&self, table: &str) -> Vec<&String> {
        self.writes.get(table).into_iter().flatten().collect()
    }

    pub(super) fn reads(&self, table: &str) -> Vec<&String> {
        self.reads.get(table).into_iter().flatten().collect()
    }
}

/// The nodes whose code the workflows run.
fn nodes_of(workflows: &[(String, Workflow)]) -> BTreeSet<&str> {
    let mut nodes = BTreeSet::new();
    for (_, workflow) in workflows {
        each_step(&workflow.steps, "/steps", &mut |step, _| {
            if let Some((false, node)) = source(step) {
                nodes.insert(node);
            }
        });
    }
    nodes
}

fn add(by_table: &mut ByTable, tables: &BTreeSet<String>, workflow: &str) {
    for table in tables {
        let workflows = by_table.entry(table.clone()).or_default();
        workflows.insert(workflow.to_owned());
    }
}

/// The query a step runs, or the node whose code it runs.
pub(super) fn source(step: &Step) -> Option<(bool, &str)> {
    if !step.node.starts_with("db/") {
        return Some((false, &step.node));
    }
    // Another database: its tables are not these.
    if step.connect.contains_key("db") {
        return None;
    }
    let mut inputs = step.inputs.iter();
    let query = inputs.find_map(|(name, value)| match value {
        Value::String(query) if name == "query" => Some(query),
        _ => None,
    });
    query.map(|query| (true, query.as_str()))
}

pub(super) fn touched(text: &str, tables: &BTreeSet<&str>) -> Touched {
    let mut touched = Touched::default();
    let text = without_comments(text);
    let mut before = "";
    let words = text
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .filter(|word| !word.is_empty());
    let mut verb = "";
    for word in words {
        // `public.orders`, `UPDATE ONLY orders`: the word before still counts.
        if word.eq_ignore_ascii_case("public") || word.eq_ignore_ascii_case("only") {
            continue;
        }
        if tables.contains(word) {
            let is = |word: &str| before.eq_ignore_ascii_case(word);
            if is("into") || is("update") || (is("from") && verb.eq_ignore_ascii_case("delete")) {
                touched.writes.insert(word.to_owned());
            } else if is("from") || is("join") {
                touched.reads.insert(word.to_owned());
            }
        }
        (verb, before) = (before, word);
    }
    touched
}

fn without_comments(text: &str) -> String {
    let lines = text.lines().map(|line| {
        let line = line.split("--").next().unwrap_or_default();
        line.split("//").next().unwrap_or_default()
    });
    lines.collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(text: &str) -> (Vec<String>, Vec<String>) {
        let tables = BTreeSet::from(["orders", "clients", "items"]);
        let touched = touched(text, &tables);
        let list = |set: BTreeSet<String>| set.into_iter().collect();
        (list(touched.writes), list(touched.reads))
    }

    #[test]
    fn a_statement_says_what_it_writes_and_reads() {
        let sql = "INSERT INTO orders (id) SELECT i.id FROM public.items i JOIN \"clients\" c";
        let (writes, reads) = of(sql);
        assert_eq!(writes, ["orders"]);
        assert_eq!(reads, ["clients", "items"]);
        assert_eq!(of("DELETE FROM orders WHERE id = :id").0, ["orders"]);
        assert_eq!(of("update only orders set items = 1").0, ["orders"]);
    }

    #[test]
    fn a_name_that_is_no_table_there_counts_for_nothing() {
        let sql = "-- reads FROM clients\nSELECT orders FROM (SELECT 1) x";
        assert_eq!(of(sql), (Vec::new(), Vec::new()));
        let code = "const orders = await ctx.sql(`SELECT id FROM items`, []); // FROM clients";
        assert_eq!(of(code).1, ["items"]);
    }
}
