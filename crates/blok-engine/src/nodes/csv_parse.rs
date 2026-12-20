//! `csv/parse@1`: CSV text (RFC 4180: quoted fields, `""` for a quote, CRLF or LF) into a list of
//! objects keyed by the header (or by `columns`, or by column letters `A`, `B`, ...). Every value
//! is a text. A bad line (a quote never closed, text after a closing quote, another number of
//! fields than the header) does not stop the parse: it goes to `errors` with its line number
//! and the other lines are still read.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Map, Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text, text};
use crate::stdlib_files::{MAX_BYTES, MAX_ITEMS, header_names, names_for, too_large};

pub const ID: &str = "csv/parse@1";

/// Input `{text, separator?, header?, columns?, trim?, skipEmptyLines?}`; output
/// `{columns, rows, errors}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Parses CSV text into a list of objects (values as text); bad lines are collected in errors, not fatal. Text up to 5 MB and 10,000 rows.",
            "input": { "type": "object", "additionalProperties": false, "required": ["text"],
                "properties": {
                    "text": { "type": "string" },
                    "separator": { "type": "string", "default": ",", "description": "One character: , ; \\t | ..." },
                    "header": { "type": "boolean", "default": true, "description": "The first line names the columns." },
                    "columns": { "type": "array", "items": { "type": "string" },
                        "description": "Column names to use instead of the header (or, without a header, of the letters A, B, ...)." },
                    "trim": { "type": "boolean", "default": false, "description": "Trims spaces around every value." },
                    "skipEmptyLines": { "type": "boolean", "default": true }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["columns", "rows", "errors"],
                "properties": {
                    "columns": { "type": "array", "items": { "type": "string" } },
                    "rows": { "type": "array", "items": { "type": "object" } },
                    "errors": { "type": "array", "items": { "type": "object", "additionalProperties": false,
                        "required": ["line", "message"],
                        "properties": { "line": { "type": "integer" }, "message": { "type": "string" } } } }
                } },
            "errors": ["too_large", "invalid_input"],
            "errorMeanings": {
                "too_large": "The text is over 5 MB or has over 10,000 rows.",
                "invalid_input": "The separator is not one character (nor a quote or line break), or the header is unreadable or names a column twice."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

/// One record of the text: the line it starts on, its fields, what is wrong with it.
#[derive(Debug, Default)]
struct Record {
    line: usize,
    fields: Vec<String>,
    quoted: bool,
    error: Option<String>,
}

impl Record {
    fn is_blank(&self) -> bool {
        !self.quoted && self.fields.len() == 1 && self.fields.iter().all(String::is_empty)
    }
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let body = text(input, "text");
    if body.len() > MAX_BYTES {
        return Err(too_large(call, "text is over 5 MB."));
    }
    let sep = separator(opt_text(input, "separator").unwrap_or(","), call)?;
    let flag =
        |key: &str, default: bool| input.get(key).and_then(Value::as_bool).unwrap_or(default);
    let (trim, skip_empty) = (flag("trim", false), flag("skipEmptyLines", true));
    let mut records = records(body.strip_prefix('\u{feff}').unwrap_or(body), sep)
        .into_iter()
        .filter(|r| !(skip_empty && r.is_blank()));
    let given: Vec<String> = input
        .get("columns")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let fixed = if flag("header", true) {
        let head = records.next().unwrap_or_default();
        if !given.is_empty() {
            Some(given.clone())
        } else if let Some(why) = head.error {
            return Err(call.fail(
                "invalid_input",
                format!("The header (line {}): {why}.", head.line),
            ));
        } else {
            Some(header_names(clean(head.fields, trim), call)?)
        }
    } else {
        (!given.is_empty()).then(|| given.clone())
    };
    let rows: Vec<Record> = records.collect();
    if rows.len() > MAX_ITEMS {
        return Err(too_large(
            call,
            &format!("The text has {} rows; the most is {MAX_ITEMS}.", rows.len()),
        ));
    }
    Ok(objects(rows, fixed, &given, trim))
}

/// The rows as objects, with the lines that could not be read in `errors`.
fn objects(rows: Vec<Record>, fixed: Option<Vec<String>>, given: &[String], trim: bool) -> Value {
    let mut out = Vec::new();
    let mut errors = Vec::new();
    let mut width = fixed.as_ref().map_or(0, Vec::len);
    for record in rows {
        let line = record.line;
        if let Some(why) = record.error {
            errors.push(json!({ "line": line, "message": why }));
            continue;
        }
        let fields = clean(record.fields, trim);
        let names = match &fixed {
            Some(names) if names.len() != fields.len() => {
                let why = format!("expected {} fields, found {}", names.len(), fields.len());
                errors.push(json!({ "line": line, "message": why }));
                continue;
            }
            Some(names) => names.clone(),
            None => names_for(given, fields.len()),
        };
        width = width.max(names.len());
        let row: Map<String, Value> = names
            .into_iter()
            .zip(fields.into_iter().map(Value::String))
            .collect();
        out.push(Value::Object(row));
    }
    let columns = fixed.unwrap_or_else(|| names_for(given, width));
    json!({ "columns": columns, "rows": out, "errors": errors })
}

fn clean(fields: Vec<String>, trim: bool) -> Vec<String> {
    if !trim {
        return fields;
    }
    fields.into_iter().map(|f| f.trim().to_owned()).collect()
}

fn separator(given: &str, call: &Call<'_>) -> Result<char, BlokError> {
    let mut chars = given.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if !matches!(c, '"' | '\r' | '\n') => Ok(c),
        _ => Err(call.fail(
            "invalid_input",
            "separator must be one character, not a quote or a line break.",
        )),
    }
}

/// The records of `text`, each with the line it starts on.
fn records(text: &str, sep: char) -> Vec<Record> {
    let mut out = Vec::new();
    let mut rec = Record {
        line: 1,
        ..Record::default()
    };
    let (mut field, mut in_quotes, mut closed, mut line) = (String::new(), false, false, 1);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => (in_quotes, closed) = (false, true),
                _ => {
                    line += usize::from(c == '\n');
                    field.push(c);
                }
            }
            continue;
        }
        match c {
            c if c == sep => {
                rec.fields.push(std::mem::take(&mut field));
                closed = false;
            }
            '\r' | '\n' => {
                if c == '\r' && chars.peek() == Some(&'\n') {
                    chars.next();
                }
                rec.fields.push(std::mem::take(&mut field));
                line += 1;
                out.push(std::mem::replace(
                    &mut rec,
                    Record {
                        line,
                        ..Record::default()
                    },
                ));
                closed = false;
            }
            '"' if field.is_empty() && !closed => (in_quotes, rec.quoted) = (true, true),
            _ if closed => {
                rec.error
                    .get_or_insert_with(|| "text after a closing quote".to_owned());
            }
            _ => field.push(c),
        }
    }
    if in_quotes {
        rec.error = Some("a quote is never closed".to_owned());
    }
    if rec.quoted || !field.is_empty() || !rec.fields.is_empty() {
        rec.fields.push(field);
        out.push(rec);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn over_10000_rows_fail() {
        let text = format!("a\n{}", "1\n".repeat(10_001));
        let out = crate::stdlib_files::call_node(&contract(), run, &json!({ "text": text }));
        assert_eq!(out.unwrap_err().code, "too_large");
    }

    #[test]
    fn quoted_fields_span_lines() {
        let recs = records("a,\"b\nc\",\"x\"\"y\"\r\n2,3,4\n", ',');
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].fields, ["a", "b\nc", "x\"y"]);
        assert_eq!((recs[1].line, recs[1].fields.len()), (3, 3));
    }

    #[test]
    fn a_quote_never_closed_marks_its_line() {
        let recs = records("a,b\n\"oops,1\n2,3", ',');
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[1].line, 2);
        assert!(recs[1].error.is_some());
    }
}
