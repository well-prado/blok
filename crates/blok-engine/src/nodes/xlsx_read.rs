//! `xlsx/read@1`: one sheet of an Excel workbook (.xlsx, given as base64) into a list of objects
//! keyed by its header row (or by `columns`, or by column letters `A`, `B`, ...). Numbers stay
//! numbers (whole ones as integers), booleans booleans, texts texts, an empty cell is null, a
//! date is ISO 8601 text (`2026-12-19`, or `2026-12-19T14:30:00` with a time), a duration a
//! number of days and an error cell its text (`#DIV/0!`). The workbook is read with calamine,
//! after every part of it was unpacked once with a cap, so a zip bomb fails with `too_large`.
//! Given inline, at most 5 MB (a `{storageKey}` form waits for a storage interface).

use std::io::Cursor;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use calamine::{Data, Reader, Xlsx};
use serde_json::{Map, Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, opt_text, slow_node};
use crate::stdlib_files::{
    MAX_ITEMS, column_letter, content, header_names, too_large, zip_expands_within,
};

pub const ID: &str = "xlsx/read@1";

/// Input `{contentBase64, sheet?, header?, columns?, skipEmptyRows?}`; output
/// `{sheet, sheets, columns, rows}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Reads the first (or a named) sheet of an .xlsx file (base64) into a list of objects. Inline content only, up to 5 MB and 10,000 rows (no storageKey yet).",
            "input": { "type": "object", "additionalProperties": false, "required": ["contentBase64"],
                "properties": {
                    "contentBase64": { "type": "string" },
                    "sheet": { "type": "string", "description": "The sheet's name (default: the first one)." },
                    "header": { "type": "boolean", "default": true, "description": "The first row names the columns." },
                    "columns": { "type": "array", "items": { "type": "string" },
                        "description": "Column names to use instead of the header (or of the letters A, B, ...)." },
                    "skipEmptyRows": { "type": "boolean", "default": true }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["sheet", "sheets", "columns", "rows"],
                "properties": {
                    "sheet": { "type": "string", "description": "The sheet that was read." },
                    "sheets": { "type": "array", "items": { "type": "string" } },
                    "columns": { "type": "array", "items": { "type": "string" } },
                    "rows": { "type": "array", "items": { "type": "object" } }
                } },
            "errors": ["invalid_base64", "invalid_file", "sheet_not_found", "too_large", "invalid_input"],
            "errorMeanings": {
                "invalid_base64": "contentBase64 is not base64.",
                "invalid_file": "The bytes are not an .xlsx workbook.",
                "sheet_not_found": "The workbook has no sheet with that name.",
                "too_large": "The file is over 5 MB, unpacks to over 64 MB, or the sheet has over 10,000 rows.",
                "invalid_input": "The header row names a column twice (give columns)."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(slow_node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let bytes = content(input, "contentBase64", call)?;
    if !zip_expands_within(&bytes).map_err(|_| not_xlsx(call))? {
        return Err(too_large(call, "The workbook unpacks to over 64 MB."));
    }
    let mut book: Xlsx<_> = Xlsx::new(Cursor::new(bytes)).map_err(|_| not_xlsx(call))?;
    let sheets = book.sheet_names();
    let name = match opt_text(input, "sheet") {
        Some(want) if !sheets.iter().any(|s| s == want) => {
            let why = format!("No sheet \"{want}\"; the workbook has {sheets:?}.");
            return Err(call.fail("sheet_not_found", why));
        }
        Some(want) => want.to_owned(),
        None => sheets
            .first()
            .cloned()
            .ok_or_else(|| call.fail("invalid_file", "The workbook has no sheet."))?,
    };
    let range = book.worksheet_range(&name).map_err(|_| not_xlsx(call))?;
    let first_col = range.start().map_or(0, |(_, c)| c as usize);
    let skip_empty = input
        .get("skipEmptyRows")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut rows = range
        .rows()
        .filter(|r| !(skip_empty && r.iter().all(|c| *c == Data::Empty)));
    let header = input.get("header").and_then(Value::as_bool).unwrap_or(true);
    let head = if header {
        Some(rows.next().unwrap_or_default())
    } else {
        None
    };
    let names = column_names(input, head, range.width(), first_col, call)?;
    let rows: Vec<&[Data]> = rows.collect();
    if rows.len() > MAX_ITEMS {
        let why = format!(
            "The sheet has {} rows; the most is {MAX_ITEMS}.",
            rows.len()
        );
        return Err(too_large(call, &why));
    }
    let objects: Vec<Value> = rows
        .iter()
        .map(|r| {
            let row: Map<String, Value> = names
                .iter()
                .enumerate()
                .map(|(i, n)| (n.clone(), r.get(i).map_or(Value::Null, cell)))
                .collect();
            Value::Object(row)
        })
        .collect();
    Ok(json!({ "sheet": name, "sheets": sheets, "columns": names, "rows": objects }))
}

fn not_xlsx(call: &Call<'_>) -> BlokError {
    call.fail("invalid_file", "The file is not an .xlsx workbook.")
}

/// The keys of the rows: `columns`, else the header row's cells, else column letters.
fn column_names(
    input: &Value,
    head: Option<&[Data]>,
    width: usize,
    first_col: usize,
    call: &Call<'_>,
) -> Result<Vec<String>, BlokError> {
    let given: Vec<String> = input
        .get("columns")
        .and_then(Value::as_array)
        .map(|l| {
            l.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let Some(head) = head else {
        return Ok((0..width.max(given.len()))
            .map(|i| {
                given
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| column_letter(first_col + i))
            })
            .collect());
    };
    if !given.is_empty() {
        return Ok(given);
    }
    let cells = head
        .iter()
        .enumerate()
        .map(|(i, c)| match cell(c) {
            Value::Null => column_letter(first_col + i),
            Value::String(s) => s,
            other => other.to_string(),
        })
        .collect();
    header_names(cells, call)
}

/// A cell as JSON.
fn cell(data: &Data) -> Value {
    match data {
        Data::Empty => Value::Null,
        Data::Int(i) => json!(i),
        Data::Float(f) => number(*f),
        Data::Bool(b) => json!(b),
        Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => json!(s),
        Data::Error(e) => json!(e.to_string()),
        Data::DateTime(at) if at.is_duration() => number(at.as_f64()),
        Data::DateTime(at) => {
            let (y, mo, d, h, mi, s, ms) = at.to_ymd_hms_milli();
            let day = format!("{y:04}-{mo:02}-{d:02}");
            match (h, mi, s, ms) {
                (0, 0, 0, 0) => json!(day),
                (_, _, _, 0) => json!(format!("{day}T{h:02}:{mi:02}:{s:02}")),
                _ => json!(format!("{day}T{h:02}:{mi:02}:{s:02}.{ms:03}")),
            }
        }
    }
}

/// A float as JSON: whole values that fit as integers, others as they are.
#[allow(clippy::cast_possible_truncation)] // checked: whole and within ±2^53
fn number(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 9_007_199_254_740_992.0 {
        json!(f as i64)
    } else {
        serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::stdlib::encode;
    use crate::stdlib_files::{MAX_EXPANDED, call_node, zip_files};

    #[test]
    fn a_zip_bomb_is_too_large() {
        let zeros = vec![0_u8; usize::try_from(MAX_EXPANDED).unwrap() + 1];
        let bomb = zip_files(&[("xl/worksheets/sheet1.xml".to_owned(), zeros)], true).unwrap();
        let input = json!({ "contentBase64": encode(&bomb, "base64").unwrap() });
        assert_eq!(
            call_node(&contract(), run, &input).unwrap_err().code,
            "too_large"
        );
    }

    #[test]
    fn too_many_rows_fail() {
        let write = super::super::xlsx_write::contract();
        let rows = vec![json!({ "a": 1 }); 10_000];
        let book = call_node(
            &write,
            super::super::xlsx_write::run,
            &json!({ "rows": rows }),
        );
        let content = book.unwrap()["contentBase64"].clone();
        let input = json!({ "contentBase64": content });
        assert_eq!(
            call_node(&contract(), run, &input).unwrap()["rows"]
                .as_array()
                .unwrap()
                .len(),
            10_000
        );
        let input = json!({ "contentBase64": content, "header": false });
        assert_eq!(
            call_node(&contract(), run, &input).unwrap_err().code,
            "too_large"
        );
    }

    #[test]
    fn cells_as_json() {
        assert_eq!(number(3.0), json!(3));
        assert_eq!(number(2.5), json!(2.5));
        assert_eq!(cell(&Data::Empty), Value::Null);
        assert_eq!(cell(&Data::String("x".into())), json!("x"));
    }
}
