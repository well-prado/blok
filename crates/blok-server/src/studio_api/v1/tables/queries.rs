//! `/__blok/api/v1/queries`: the project's named queries (`queries/<name>.sql`), and what the
//! database says of one that is still being written (BLOK-586). It reads the text and runs nothing.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use blok_domain::nearest;
use blok_engine::queries::parse;
use blok_engine::table_look::{AppTable, SqlRefused, SqlWrong};
use serde::Deserialize;
use serde_json::{Value, json};

use super::usage::{Touched, source, touched};
use super::{Tables, failed};
use crate::studio_api::StudioState;
use crate::studio_api::v1::links::each_step;
use crate::studio_api::v1::plans::saved_queries;

/// The queries there are, with the tables each touches and the workflows that run it.
pub(super) async fn list(State(state): State<StudioState>) -> Response {
    let texts: BTreeMap<String, String> = match saved_queries(&state).await {
        Ok(Some(saved)) => saved
            .into_iter()
            .map(|(name, one)| (name, one.text))
            .collect(),
        Ok(None) => {
            let Some(shelf) = state.shelf.clone() else {
                return Json(json!({ "queries": [] })).into_response();
            };
            let names = shelf.queries().into_iter();
            let text = |name: String| {
                let sql = shelf.query(&name).unwrap_or_default();
                (name, sql)
            };
            names.map(text).collect()
        }
        Err(err) => return failed(&err),
    };
    // Without a database the queries are still there to choose from.
    let tables = Tables::read(&state).await;
    let names: BTreeSet<&str> = match &tables {
        Ok(tables) => tables.all.iter().map(|table| table.name.as_str()).collect(),
        Err(_) => BTreeSet::new(),
    };
    let mut used: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (id, workflow) in state.workflows.iter() {
        each_step(&workflow.steps, "/steps", &mut |step, _| {
            if let Some((true, query)) = source(step) {
                used.entry(query).or_default().insert(id);
            }
        });
    }
    let queries = texts.into_iter().map(|(name, sql)| {
        let Touched { writes, reads } = touched(&sql, &names);
        json!({
            "file": format!("queries/{name}.sql"),
            "params": parse(&sql).map(|query| query.params).unwrap_or_default(),
            "writes": writes,
            "reads": reads,
            "usedBy": used.get(name.as_str()),
            "name": name,
        })
    });
    Json(json!({ "queries": queries.collect::<Vec<_>>() })).into_response()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ask {
    /// What the query's file would hold.
    text: String,
}

pub(super) async fn check(State(state): State<StudioState>, Json(ask): Json<Ask>) -> Response {
    let query = match parse(&ask.text) {
        Ok(query) => query,
        Err(why) => {
            let line = ask.text.lines().position(|line| line.contains('$'));
            let line = line.map(|line| line + 1);
            let problem = json!({ "kind": "dollar", "line": line, "message": why });
            return Json(json!({ "params": [], "problem": problem })).into_response();
        }
    };
    let tables = match Tables::read(&state).await {
        Ok(tables) => tables,
        // Nothing to ask.
        Err(err) if err.code == "no_tables" => {
            return Json(json!({ "params": query.params, "problem": null })).into_response();
        }
        Err(err) => return failed(&err),
    };
    // A statement may end in `;`, which ends the one it is put into too.
    let sql = query.sql.trim_end().trim_end_matches(';');
    match tables.look.refuses(sql).await {
        Ok(refused) => {
            let problem = refused.map(|refused| told(&refused, sql, &tables.all));
            Json(json!({ "params": query.params, "problem": problem })).into_response()
        }
        Err(err) => failed(&err),
    }
}

/// What is wrong, on which line, and the name that was meant.
fn told(refused: &SqlRefused, sql: &str, tables: &[AppTable]) -> Value {
    let before = refused.at.map(|at| sql.chars().take(at));
    let line = before.map(|before| before.filter(|c| *c == '\n').count() + 1);
    let names: BTreeSet<&str> = tables.iter().map(|table| table.name.as_str()).collect();
    let Touched { writes, reads } = touched(sql, &names);
    let read: BTreeSet<&String> = writes.union(&reads).collect();
    let known: Vec<&String> = match refused.kind {
        SqlWrong::Table => tables.iter().map(|table| &table.name).collect(),
        SqlWrong::Column => tables
            .iter()
            .filter(|table| read.contains(&table.name))
            .flat_map(|table| table.columns.iter().map(|column| &column.name))
            .collect(),
        SqlWrong::Syntax | SqlWrong::Other => Vec::new(),
    };
    let meant = refused.name.as_deref();
    let suggestion = meant.and_then(|name| nearest(name, known.into_iter()));
    json!({
        "kind": refused.kind,
        "name": refused.name,
        "line": line,
        // The one table it can be about.
        "table": if read.len() == 1 { read.first() } else { None },
        "suggestion": suggestion,
        "message": refused.message,
    })
}
