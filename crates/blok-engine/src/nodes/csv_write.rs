//! `csv/write@1`: a list of objects as CSV text (RFC 4180), columns in the order `columns` gives
//! (else every key of the rows, alphabetically), with a header line, CRLF line ends and an
//! optional UTF-8 BOM so Excel reads accents right. Texts are written as they are, numbers and
//! booleans as JSON, null or a missing key as an empty field, objects and lists as JSON text.
//! `escapeFormulas` puts a `'` before a value starting with `=`, `+`, `-`, `@`, tab or CR, so a
//! spreadsheet does not run it (CSV injection).

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text};
use crate::stdlib_files::{cell_text, columns, items};

pub const ID: &str = "csv/write@1";

/// Input `{rows, columns?, separator?, header?, bom?, lineEnding?, escapeFormulas?}`; output
/// `{text, rowCount}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Writes a list of objects as CSV text (header, column order, separator, optional BOM for Excel). Up to 10,000 rows.",
            "input": { "type": "object", "additionalProperties": false, "required": ["rows"],
                "properties": {
                    "rows": { "type": "array", "items": { "type": "object" } },
                    "columns": { "type": "array", "items": { "type": "string" },
                        "description": "Which keys to write, in this order (default: every key, alphabetically)." },
                    "separator": { "type": "string", "default": "," },
                    "header": { "type": "boolean", "default": true },
                    "bom": { "type": "boolean", "default": false, "description": "Starts the text with a UTF-8 BOM (Excel)." },
                    "lineEnding": { "type": "string", "enum": ["crlf", "lf"], "default": "crlf" },
                    "escapeFormulas": { "type": "boolean", "default": false,
                        "description": "Prefixes ' to values starting with = + - @ (CSV injection)." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["text", "rowCount"],
                "properties": { "text": { "type": "string" }, "rowCount": { "type": "integer" } } },
            "errors": ["too_large", "invalid_input"],
            "errorMeanings": {
                "too_large": "rows has over 10,000 items.",
                "invalid_input": "The separator is not one character, or is a quote or a line break."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let rows = items(input, "rows", call)?;
    let sep = opt_text(input, "separator").unwrap_or(",");
    if sep.chars().count() != 1 || sep.contains(['"', '\r', '\n']) {
        return Err(call.fail(
            "invalid_input",
            "separator must be one character, not a quote or a line break.",
        ));
    }
    let flag =
        |key: &str, default: bool| input.get(key).and_then(Value::as_bool).unwrap_or(default);
    let end = if opt_text(input, "lineEnding") == Some("lf") {
        "\n"
    } else {
        "\r\n"
    };
    let escape = flag("escapeFormulas", false);
    let names = columns(input, rows);
    let mut out = String::new();
    if flag("bom", false) {
        out.push('\u{feff}');
    }
    let mut line = |cells: Vec<String>| {
        let fields: Vec<String> = cells.iter().map(|c| quote(c, sep, escape)).collect();
        out.push_str(&fields.join(sep));
        out.push_str(end);
    };
    if flag("header", true) {
        line(names.clone());
    }
    for row in rows {
        line(
            names
                .iter()
                .map(|n| row.get(n).map(cell_text).unwrap_or_default())
                .collect(),
        );
    }
    Ok(json!({ "text": out, "rowCount": rows.len() }))
}

/// A field as CSV: quoted when it holds the separator, a quote or a line break.
fn quote(value: &str, sep: &str, escape: bool) -> String {
    let risky = escape && value.starts_with(['=', '+', '-', '@', '\t', '\r']);
    let value = if risky {
        format!("'{value}")
    } else {
        value.to_owned()
    };
    if value.contains(sep) || value.contains(['"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn over_10000_rows_fail() {
        let rows = vec![json!({}); 10_001];
        let out = crate::stdlib_files::call_node(&contract(), run, &json!({ "rows": rows }));
        assert_eq!(out.unwrap_err().code, "too_large");
    }
}
