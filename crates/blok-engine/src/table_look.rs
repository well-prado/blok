//! Port: the rows of the app's own tables, as somebody looks at them in Studio (BLOK-452). It only
//! reads, a page at a time and for a short while, and gives every value back as text.

use std::time::Duration;

use async_trait::async_trait;
use blok_domain::BlokError;
use serde::{Deserialize, Serialize};

/// The question took longer than it was given, and was stopped.
pub const CODE_TABLE_TOO_SLOW: &str = "table_too_slow";
/// A filter's value is not one its column can hold, such as `abc` for an integer.
pub const CODE_TABLE_BAD_VALUE: &str = "table_bad_value";

/// What a column holds, as far as showing and comparing it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ColumnKind {
    Text,
    Number,
    Bool,
    Time,
    Json,
    Bytes,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableColumn {
    pub name: String,
    /// As the database declares it: `integer`, `character varying(80)`.
    pub declared: String,
    pub kind: ColumnKind,
    pub nullable: bool,
    /// Part of the primary key.
    pub key: bool,
    /// The table and column of a foreign key of this column alone.
    pub points_to: Option<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppTable {
    pub name: String,
    pub columns: Vec<TableColumn>,
    /// How many rows the database guesses; `None` when it does not say.
    pub guess: Option<u64>,
}

impl AppTable {
    #[must_use]
    pub fn column(&self, name: &str) -> Option<&TableColumn> {
        self.columns.iter().find(|column| column.name == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FilterOp {
    Is,
    IsNot,
    Contains,
    Over,
    Under,
    Empty,
    Filled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableFilter {
    pub column: TableColumn,
    pub op: FilterOp,
    /// Not read by [`FilterOp::Empty`] and [`FilterOp::Filled`].
    pub value: String,
}

/// A readable name for what a foreign key points to, such as the client's name beside its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameOf {
    /// The column that points.
    pub column: String,
    pub table: String,
    pub at: String,
    /// The column of `table` that names a row.
    pub named: String,
}

/// One page of a table. Every name comes from an [`AppTable`] the port gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TablePage {
    pub table: String,
    pub columns: Vec<TableColumn>,
    pub names: Vec<NameOf>,
    pub filters: Vec<TableFilter>,
    /// Columns to order by, and whether from the largest.
    pub order: Vec<(String, bool)>,
    pub from: u64,
    pub limit: u32,
    /// The most characters of a value; one more comes when there is more. A value that starts as
    /// JSON does comes whole up to [`JSON_MOST`], so the names inside it can be read.
    pub most: u32,
}

/// The most characters of a value that starts as JSON does.
pub const JSON_MOST: u32 = 65_536;

/// The values of a page's columns, then the names, in their order.
pub type TableRow = Vec<Option<String>>;

/// What the database does not take in a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SqlWrong {
    /// It names a column there is not.
    Column,
    /// It names a table there is not.
    Table,
    Syntax,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqlRefused {
    pub kind: SqlWrong,
    /// The word of the statement it is about.
    pub name: Option<String>,
    /// Where that word starts, in characters.
    pub at: Option<usize>,
    /// In the database's own words.
    pub message: String,
}

#[async_trait]
pub trait TableLook: Send + Sync {
    /// Every table of the project database, BLOK's own included.
    async fn tables(&self) -> Result<Vec<AppTable>, BlokError>;

    /// The rows of `page`, stopped with [`CODE_TABLE_TOO_SLOW`] after `within`.
    async fn rows(&self, page: &TablePage, within: Duration) -> Result<Vec<TableRow>, BlokError>;

    /// How many rows pass `filters`, counted up to `most`.
    async fn count(
        &self,
        table: &str,
        filters: &[TableFilter],
        most: u64,
        within: Duration,
    ) -> Result<u64, BlokError>;

    /// What the database would refuse in `sql`, with its parameters as `$1`. Nothing runs.
    async fn refuses(&self, sql: &str) -> Result<Option<SqlRefused>, BlokError>;
}
