//! `/__blok/api/v1/tables`: the app's own tables, to look at and never to write (BLOK-452). The
//! list and the columns come with `see`; rows hold the app's customers, so they ask for
//! `seeTables`, never carry a secret, and each reading is recorded with what it looked for.

mod hide;
mod queries;
mod usage;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::table_look::{
    AppTable, CODE_TABLE_BAD_VALUE, CODE_TABLE_TOO_SLOW, ColumnKind, FilterOp, NameOf, TableColumn,
    TableFilter, TableLook, TablePage, TableRow,
};
use serde::Deserialize;
use serde_json::{Value, json};

use self::hide::Hidden;
use self::usage::Usage;
use crate::studio_api::StudioState;
use crate::studio_api::access::{Caller, recorded_as, refuse};

const ROWS: &str = "/__blok/api/v1/tables/:table/rows";
const ROW: &str = "/__blok/api/v1/tables/:table/row";

/// Rows of a page.
const PAGE: u32 = 50;
/// How long the database may take over what somebody waits for.
const PATIENCE: Duration = Duration::from_secs(2);
/// How long it may take over a count, which the page does without.
const COUNTING: Duration = Duration::from_secs(1);
/// Counted one by one up to here; past it, the database's own guess or "more than".
const COUNT_MOST: u64 = 10_000;
/// Rows that point to an open one, counted up to here.
const LINKS_MOST: u64 = 100;
/// Characters of a value in the list, and in an open row.
const CUT: u32 = 160;
const CUT_OPEN: u32 = 65_536;
const FILTERS_MOST: usize = 8;
/// Names of a column that says what a row is, the best first.
const NAMES: &[&str] = &[
    "name",
    "nome",
    "full_name",
    "nome_completo",
    "display_name",
    "title",
    "titulo",
    "label",
    "email",
    "slug",
    "sku",
];

pub(super) fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1/tables", get(list))
        .route("/__blok/api/v1/tables/:table", get(one))
        .route("/__blok/api/v1/tables/:table/rows", post(rows))
        .route("/__blok/api/v1/tables/:table/row", post(row))
        .route("/__blok/api/v1/queries", get(queries::list))
        .route("/__blok/api/v1/queries/check", post(queries::check))
}

fn failed(err: &BlokError) -> Response {
    let status = match (err.code.as_str(), err.category) {
        (CODE_TABLE_TOO_SLOW, _) => StatusCode::GATEWAY_TIMEOUT,
        (CODE_TABLE_BAD_VALUE, _) | (_, ErrorCategory::Validation) => StatusCode::BAD_REQUEST,
        ("not_found", _) => StatusCode::NOT_FOUND,
        ("no_tables", _) => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    if status == StatusCode::INTERNAL_SERVER_ERROR {
        // The database's own words may repeat a value of a row.
        eprintln!("[blok-studio] a table was not read: {}", err.message);
        return refuse(
            status,
            "table_unreadable",
            "The database refused to read this table.",
        );
    }
    refuse(status, &err.code, &err.message)
}

fn invalid(message: &str) -> BlokError {
    BlokError::new(
        "invalid_request",
        message,
        "studio.tables",
        ErrorCategory::Validation,
    )
}

/// The app's tables as they are now, without BLOK's own.
struct Tables<'a> {
    state: &'a StudioState,
    look: &'a dyn TableLook,
    all: Vec<AppTable>,
    /// The table a migration makes, and the block it is of.
    made: BTreeMap<String, Option<String>>,
    hidden: Hidden,
}

impl<'a> Tables<'a> {
    async fn read(state: &'a StudioState) -> Result<Self, BlokError> {
        let look = state.tables.as_deref().ok_or_else(|| {
            let message = "This Studio does not open the tables of the app.";
            BlokError::business("no_tables", message, "studio.tables")
        })?;
        let shelf = state.shelf.as_ref();
        let made = shelf.map(|shelf| shelf.tables_made()).unwrap_or_default();
        let mut all = look.tables().await?;
        // BLOK keeps its runs, keys and secrets in tables named so; a block's come from a
        // migration the project has.
        all.retain(|table| !table.name.starts_with("blok_") || made.contains_key(&table.name));
        let hidden = Hidden::of(&all, state.engine.redactor());
        Ok(Self {
            state,
            look,
            all,
            made,
            hidden,
        })
    }

    fn table(&self, name: &str) -> Result<&AppTable, BlokError> {
        let found = self.all.iter().find(|table| table.name == name);
        found.ok_or_else(|| {
            BlokError::business("not_found", "The app has no such table.", "studio.tables")
        })
    }

    fn hides(&self, table: &AppTable, column: &TableColumn) -> bool {
        self.hidden.hides(&table.name, &column.name)
    }

    /// A column of `table` that may be shown, looked for and ordered by.
    fn open_column(&self, table: &AppTable, name: &str) -> Result<TableColumn, BlokError> {
        let column = table.column(name);
        let open = column.filter(|column| !self.hides(table, column));
        open.cloned()
            .ok_or_else(|| invalid("The table shows no such column."))
    }

    fn open_columns(&self, table: &AppTable) -> Vec<TableColumn> {
        let open = |column: &&TableColumn| !self.hides(table, column);
        table.columns.iter().filter(open).cloned().collect()
    }

    /// Where a column points, when the app shows that table.
    fn target<'t>(&'t self, column: &'t TableColumn) -> Option<(&'t AppTable, &'t str)> {
        let (table, at) = column.points_to.as_ref()?;
        Some((self.table(table).ok()?, at))
    }

    /// The name of what each foreign key points to, where the other table has one.
    fn names(&self, columns: &[TableColumn]) -> Vec<NameOf> {
        let name = |column: &TableColumn| {
            let (table, at) = self.target(column)?;
            let named = NAMES
                .iter()
                .filter_map(|name| self.open_column(table, name).ok())
                .find(|named| named.kind == ColumnKind::Text && named.name != at)?;
            Some(NameOf {
                column: column.name.clone(),
                table: table.name.clone(),
                at: at.to_owned(),
                named: named.name,
            })
        };
        columns.iter().filter_map(name).collect()
    }

    /// `{ count, sure }`: `exact`, the database's `guess`, or `atLeast`. `null`: it took too long.
    async fn count(&self, table: &AppTable, filters: &[TableFilter], within: Duration) -> Value {
        let guess = table.guess.filter(|_| filters.is_empty());
        if let Some(guess) = guess.filter(|guess| *guess > COUNT_MOST) {
            return json!({ "count": guess, "sure": "guess" });
        }
        let most = COUNT_MOST + 1;
        match self.look.count(&table.name, filters, most, within).await {
            Ok(count) if count > COUNT_MOST => json!({ "count": COUNT_MOST, "sure": "atLeast" }),
            Ok(count) => json!({ "count": count, "sure": "exact" }),
            Err(_) => Value::Null,
        }
    }

    fn block(&self, table: &str) -> Option<&String> {
        self.made.get(table)?.as_ref()
    }

    fn usage(&self) -> Usage {
        let names = self.all.iter().map(|table| table.name.as_str());
        Usage::of(&self.state.workflows, self.state.shelf.as_deref(), names)
    }
}

async fn list(State(state): State<StudioState>) -> Response {
    let tables = match Tables::read(&state).await {
        Ok(tables) => tables,
        Err(err) => return failed(&err),
    };
    let usage = tables.usage();
    let started = Instant::now();
    let mut listed = Vec::with_capacity(tables.all.len());
    for table in &tables.all {
        let left = PATIENCE.saturating_sub(started.elapsed());
        let rows = if left.is_zero() {
            Value::Null
        } else {
            tables.count(table, &[], left.min(COUNTING)).await
        };
        listed.push(json!({
            "name": table.name,
            "block": tables.block(&table.name),
            "rows": rows,
            "writes": usage.writes(&table.name),
            "reads": usage.reads(&table.name),
        }));
    }
    Json(json!({ "tables": listed })).into_response()
}

async fn one(State(state): State<StudioState>, Path(name): Path<String>) -> Response {
    match described(&state, &name).await {
        Ok(body) => Json(body).into_response(),
        Err(err) => failed(&err),
    }
}

async fn described(state: &StudioState, name: &str) -> Result<Value, BlokError> {
    let tables = Tables::read(state).await?;
    let table = tables.table(name)?;
    let usage = tables.usage();
    let column = |column: &TableColumn| {
        let target = tables.target(column);
        json!({
            "name": column.name,
            "type": column.declared,
            "kind": column.kind,
            "nullable": column.nullable,
            "key": column.key,
            "pointsTo": target.map(|(table, at)| json!({ "table": table.name, "column": at })),
            "hidden": tables.hides(table, column),
        })
    };
    Ok(json!({
        "name": table.name,
        "block": tables.block(name),
        "rows": tables.count(table, &[], COUNTING).await,
        "columns": table.columns.iter().map(column).collect::<Vec<_>>(),
        "writes": usage.writes(name),
        "reads": usage.reads(name),
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskedFilter {
    column: String,
    op: FilterOp,
    #[serde(default)]
    value: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskedOrder {
    column: String,
    #[serde(default)]
    down: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct AskedRows {
    from: u64,
    filters: Vec<AskedFilter>,
    order: Option<AskedOrder>,
}

/// The columns somebody looked by, for the record: never what they looked for.
fn looked(path: &str, name: &str, by: &[&str]) -> String {
    let path = path.replace(":table", name);
    if by.is_empty() {
        path
    } else {
        format!("{path}?by={}", by.join(","))
    }
}

/// What a request asked for; an empty body asks for what comes by itself.
fn asked<T: Default + serde::de::DeserializeOwned>(body: &Bytes) -> Option<T> {
    if body.is_empty() {
        return Some(T::default());
    }
    serde_json::from_slice(body).ok()
}

async fn rows(
    State(state): State<StudioState>,
    caller: Option<Extension<Caller>>,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let Some(asked) = asked::<AskedRows>(&body) else {
        let message = "Send {\"from\": 0, \"filters\": [{\"column\": \"state\", \"op\": \"is\", \"value\": \"paid\"}], \"order\": {\"column\": \"id\", \"down\": true}}.";
        return failed(&invalid(message));
    };
    // Before the record, so it never keeps a name somebody made up.
    let (tables, page) = match page_of(&state, &name, &asked).await {
        Ok(page) => page,
        Err(err) => return failed(&err),
    };
    let by: Vec<&str> = page
        .filters
        .iter()
        .map(|f| f.column.name.as_str())
        .collect();
    let target = looked(ROWS, &name, &by);
    let caller = caller.map(|Extension(caller)| caller);
    let work = async {
        match page_read(&tables, &page).await {
            Ok(body) => Json(body).into_response(),
            Err(err) => failed(&err),
        }
    };
    recorded_as(&state, caller.as_ref(), ("POST", ROWS), target, work).await
}

async fn page_of<'a>(
    state: &'a StudioState,
    name: &str,
    asked: &AskedRows,
) -> Result<(Tables<'a>, TablePage), BlokError> {
    let tables = Tables::read(state).await?;
    let table = tables.table(name)?;
    if asked.filters.len() > FILTERS_MOST {
        return Err(invalid("Look by up to 8 columns at a time."));
    }
    let filters = asked.filters.iter();
    let filters = filters.map(|filter| filter_of(&tables, table, filter));
    let filters: Result<Vec<_>, _> = filters.collect();
    let columns = tables.open_columns(table);
    let mut order = Vec::new();
    if let Some(by) = &asked.order {
        let column = tables.open_column(table, &by.column)?;
        let kind = column.kind;
        if matches!(
            kind,
            ColumnKind::Json | ColumnKind::Bytes | ColumnKind::Other
        ) {
            return Err(invalid("This column has no order."));
        }
        order.push((column.name, by.down));
    }
    // The key makes the order one, so no row is missed or seen twice between two pages.
    let keys = table.columns.iter().filter(|column| column.key);
    for key in keys.filter(|key| !tables.hides(table, key)) {
        if order.iter().all(|(column, _)| *column != key.name) {
            order.push((key.name.clone(), true));
        }
    }
    let page = TablePage {
        table: table.name.clone(),
        names: tables.names(&columns),
        columns,
        filters: filters?,
        order,
        from: asked.from,
        limit: PAGE + 1,
        most: CUT,
    };
    Ok((tables, page))
}

fn filter_of(
    tables: &Tables<'_>,
    table: &AppTable,
    asked: &AskedFilter,
) -> Result<TableFilter, BlokError> {
    let column = tables.open_column(table, &asked.column)?;
    let valued = !matches!(asked.op, FilterOp::Empty | FilterOp::Filled);
    // Letter by letter, what is inside a JSON could be found though it is hidden.
    let inside = matches!(column.kind, ColumnKind::Json | ColumnKind::Bytes);
    if valued && inside {
        return Err(invalid(
            "Look by whether this column is empty, not by what is in it.",
        ));
    }
    let fits = match column.kind {
        ColumnKind::Number => asked.value.trim().parse::<f64>().is_ok_and(f64::is_finite),
        ColumnKind::Bool => matches!(asked.value.as_str(), "true" | "false"),
        _ => true,
    };
    if valued && asked.op != FilterOp::Contains && !fits {
        let message = "The column cannot hold this value.";
        let code = CODE_TABLE_BAD_VALUE;
        return Err(BlokError::new(
            code,
            message,
            "studio.tables",
            ErrorCategory::Validation,
        ));
    }
    let number = column.kind == ColumnKind::Number;
    let value = if number {
        asked.value.trim()
    } else {
        &asked.value
    };
    Ok(TableFilter {
        op: asked.op,
        value: value.to_owned(),
        column,
    })
}

async fn page_read(tables: &Tables<'_>, page: &TablePage) -> Result<Value, BlokError> {
    let mut found = tables.look.rows(page, PATIENCE).await?;
    let full = usize::try_from(PAGE).unwrap_or(usize::MAX);
    let more = found.len() > full;
    found.truncate(full);
    let table = tables.table(&page.table)?;
    let total = if more || page.from > 0 {
        tables.count(table, &page.filters, COUNTING).await
    } else {
        json!({ "count": found.len(), "sure": "exact" })
    };
    let columns: Vec<&str> = page.columns.iter().map(|c| c.name.as_str()).collect();
    let rows = found.into_iter().map(|row| shown(tables, page, row));
    Ok(json!({
        "columns": columns,
        "rows": rows.collect::<Vec<_>>(),
        "from": page.from,
        "more": more,
        "total": total,
    }))
}

/// `{ cells, names, cut, hidden }`: the values in the order of `columns`, the names beside foreign
/// keys by column, and the columns whose value goes on or was kept back.
fn shown(tables: &Tables<'_>, page: &TablePage, row: TableRow) -> Value {
    let (mut cells, mut cut, mut hidden) = (Vec::new(), Vec::new(), Vec::new());
    let mut row = row.into_iter();
    for (column, value) in page.columns.iter().zip(row.by_ref()) {
        let cell = tables.hidden.cell(value, page.most);
        if cell.cut {
            cut.push(&column.name);
        }
        if cell.hidden {
            hidden.push(&column.name);
        }
        cells.push(cell.text);
    }
    let names: BTreeMap<&str, String> = page
        .names
        .iter()
        .zip(row)
        .filter_map(|(name, text)| Some((name.column.as_str(), text?)))
        .collect();
    json!({ "cells": cells, "names": names, "cut": cut, "hidden": hidden })
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AskedRow {
    /// The value of each column of the primary key.
    key: BTreeMap<String, String>,
}

async fn row(
    State(state): State<StudioState>,
    caller: Option<Extension<Caller>>,
    Path(name): Path<String>,
    body: Bytes,
) -> Response {
    let Some(asked) = asked::<AskedRow>(&body) else {
        return failed(&invalid("Send {\"key\": {\"id\": \"42\"}}."));
    };
    let (tables, page) = match page_of_one(&state, &name, &asked).await {
        Ok(page) => page,
        Err(err) => return failed(&err),
    };
    let caller = caller.map(|Extension(caller)| caller);
    let work = async {
        match row_read(&tables, &page).await {
            Ok(body) => Json(body).into_response(),
            Err(err) => failed(&err),
        }
    };
    let target = looked(ROW, &name, &[]);
    recorded_as(&state, caller.as_ref(), ("POST", ROW), target, work).await
}

async fn page_of_one<'a>(
    state: &'a StudioState,
    name: &str,
    asked: &AskedRow,
) -> Result<(Tables<'a>, TablePage), BlokError> {
    let tables = Tables::read(state).await?;
    let table = tables.table(name)?;
    let keys = table.columns.iter().filter(|column| column.key);
    let keys: BTreeSet<&str> = keys.map(|column| column.name.as_str()).collect();
    if keys.is_empty() || !keys.into_iter().eq(asked.key.keys().map(String::as_str)) {
        return Err(invalid("Name the row by its whole primary key."));
    }
    let filters = asked.key.iter().map(|(column, value)| {
        let is = AskedFilter {
            column: column.clone(),
            op: FilterOp::Is,
            value: value.clone(),
        };
        filter_of(&tables, table, &is)
    });
    let filters: Result<Vec<_>, _> = filters.collect();
    let columns = tables.open_columns(table);
    let page = TablePage {
        table: table.name.clone(),
        names: tables.names(&columns),
        columns,
        filters: filters?,
        order: Vec::new(),
        from: 0,
        limit: 1,
        most: CUT_OPEN,
    };
    Ok((tables, page))
}

async fn row_read(tables: &Tables<'_>, page: &TablePage) -> Result<Value, BlokError> {
    let started = Instant::now();
    let found = tables.look.rows(page, PATIENCE).await?.into_iter().next();
    let Some(found) = found else {
        let message = "The row is not there any more.";
        return Err(BlokError::business("not_found", message, "studio.tables"));
    };
    let columns: Vec<&str> = page.columns.iter().map(|c| c.name.as_str()).collect();
    let links = links(tables, page, &found, started).await;
    let mut body = shown(tables, page, found);
    body["columns"] = json!(columns);
    body["links"] = json!(links);
    Ok(body)
}

/// The rows of other tables this one points to, and the ones that point to it.
async fn links(
    tables: &Tables<'_>,
    page: &TablePage,
    row: &TableRow,
    started: Instant,
) -> Vec<Value> {
    let mut links = Vec::new();
    let value = |name: &str| {
        let at = page.columns.iter().position(|column| column.name == name)?;
        row.get(at)?.as_deref()
    };
    for column in &page.columns {
        if let (Some((table, at)), Some(value)) = (tables.target(column), value(&column.name)) {
            links.push(json!({ "table": table.name, "column": at, "value": value, "count": 1 }));
        }
    }
    for table in &tables.all {
        for column in tables.open_columns(table) {
            let Some((_, at)) = tables
                .target(&column)
                .filter(|(to, _)| to.name == page.table)
            else {
                continue;
            };
            let Some(value) = value(at) else { continue };
            let filter = TableFilter {
                op: FilterOp::Is,
                value: value.to_owned(),
                column: column.clone(),
            };
            let left = PATIENCE.saturating_sub(started.elapsed());
            let most = LINKS_MOST + 1;
            let count = if left.is_zero() {
                None
            } else {
                let count = tables.look.count(&table.name, &[filter], most, left).await;
                count.ok()
            };
            if count != Some(0) {
                links.push(json!({
                    "table": table.name,
                    "column": column.name,
                    "value": value,
                    "count": count.map(|n| n.min(LINKS_MOST)),
                    "more": count.is_some_and(|n| n > LINKS_MOST),
                }));
            }
        }
    }
    links
}
