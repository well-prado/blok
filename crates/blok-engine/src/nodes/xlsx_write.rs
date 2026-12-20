//! `xlsx/write@1`: a list of objects as an Excel workbook (.xlsx, base64) with one sheet: a bold
//! header row with the column names, then a row per object. Texts are text cells (a text that
//! starts with `=` stays text, never a formula), numbers are numbers, booleans are booleans, null
//! or a missing key is an empty cell, objects and lists are JSON text. The workbook is written
//! by hand (a few XML parts in a zip dated 1980-01-01), so the same rows give the same bytes. At
//! most 10,000 rows and 5 MB, given inline (a `{storageKey}` form waits for a storage interface).

use std::fmt::Write as _;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, encode, opt_text, slow_node};
use crate::stdlib_files::{MAX_BYTES, column_letter, columns, items, too_large, zip_files};

pub const ID: &str = "xlsx/write@1";

const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PKG: &str = "http://schemas.openxmlformats.org/package/2006";
const HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
/// The most characters Excel keeps in a cell, and columns in a sheet.
const MAX_CELL: usize = 32_767;
const MAX_COLUMNS: usize = 16_384;

/// Input `{rows, columns?, sheetName?, header?}`; output `{contentBase64, bytes, rowCount}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Writes a list of objects into an .xlsx workbook (base64) with a header row. Up to 10,000 rows and 5 MB, inline only (no storageKey yet).",
            "input": { "type": "object", "additionalProperties": false, "required": ["rows"],
                "properties": {
                    "rows": { "type": "array", "items": { "type": "object" } },
                    "columns": { "type": "array", "items": { "type": "string" },
                        "description": "Which keys to write, in this order (default: every key, alphabetically)." },
                    "sheetName": { "type": "string", "default": "Sheet1" },
                    "header": { "type": "boolean", "default": true }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["contentBase64", "bytes", "rowCount"],
                "properties": {
                    "contentBase64": { "type": "string" },
                    "bytes": { "type": "integer" },
                    "rowCount": { "type": "integer" }
                } },
            "errors": ["too_large", "invalid_input"],
            "errorMeanings": {
                "too_large": "rows has over 10,000 items or the workbook is over 5 MB.",
                "invalid_input": "The sheet name is empty, over 31 characters or holds [ ] : * ? / \\, a text is over 32,767 characters, or there are over 16,384 columns."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(slow_node(contract(), run, &deps.clock))
}

pub(crate) fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let rows = items(input, "rows", call)?;
    let sheet = opt_text(input, "sheetName").unwrap_or("Sheet1");
    if sheet.is_empty()
        || sheet.chars().count() > 31
        || sheet.contains(['[', ']', ':', '*', '?', '/', '\\'])
    {
        return Err(call.fail(
            "invalid_input",
            "sheetName must have 1 to 31 characters and none of [ ] : * ? / \\.",
        ));
    }
    let names = columns(input, rows);
    if names.len() > MAX_COLUMNS {
        return Err(call.fail("invalid_input", "There are over 16,384 columns."));
    }
    let header = input.get("header").and_then(Value::as_bool).unwrap_or(true);
    let data = sheet_xml(rows, &names, header).map_err(|cell| {
        call.fail(
            "invalid_input",
            format!("Cell {cell} is over 32,767 characters."),
        )
    })?;
    let files = vec![
        (
            "[Content_Types].xml".to_owned(),
            content_types().into_bytes(),
        ),
        ("_rels/.rels".to_owned(), root_rels().into_bytes()),
        ("xl/workbook.xml".to_owned(), workbook(sheet).into_bytes()),
        (
            "xl/_rels/workbook.xml.rels".to_owned(),
            workbook_rels().into_bytes(),
        ),
        ("xl/styles.xml".to_owned(), styles().into_bytes()),
        ("xl/worksheets/sheet1.xml".to_owned(), data.into_bytes()),
    ];
    let zip = zip_files(&files, true).map_err(|e| BlokError::unexpected(e, ID))?;
    if zip.len() > MAX_BYTES {
        return Err(too_large(call, "The workbook is over 5 MB."));
    }
    Ok(json!({
        "contentBase64": encode(&zip, "base64").unwrap_or_default(),
        "bytes": zip.len(),
        "rowCount": rows.len()
    }))
}

/// The worksheet, or the reference of a cell whose text is too long.
fn sheet_xml(rows: &[Value], names: &[String], header: bool) -> Result<String, String> {
    let mut out = format!("{HEAD}<worksheet xmlns=\"{MAIN}\"><sheetData>");
    let mut r = 0_usize;
    if header {
        r += 1;
        let _ = write!(out, "<row r=\"{r}\">");
        for (c, name) in names.iter().enumerate() {
            cell(
                &mut out,
                &format!("{}{r}", column_letter(c)),
                &Value::String(name.clone()),
                true,
            )?;
        }
        out.push_str("</row>");
    }
    for row in rows {
        r += 1;
        let _ = write!(out, "<row r=\"{r}\">");
        for (c, name) in names.iter().enumerate() {
            if let Some(value) = row.get(name) {
                cell(&mut out, &format!("{}{r}", column_letter(c)), value, false)?;
            }
        }
        out.push_str("</row>");
    }
    out.push_str("</sheetData></worksheet>");
    Ok(out)
}

fn cell(out: &mut String, at: &str, value: &Value, bold: bool) -> Result<(), String> {
    let style = if bold { " s=\"1\"" } else { "" };
    match value {
        Value::Null => {}
        Value::Bool(b) => {
            let _ = write!(
                out,
                "<c r=\"{at}\"{style} t=\"b\"><v>{}</v></c>",
                u8::from(*b)
            );
        }
        Value::Number(n) => {
            let _ = write!(out, "<c r=\"{at}\"{style}><v>{n}</v></c>");
        }
        other => {
            let text = match other {
                Value::String(s) => s.clone(),
                _ => other.to_string(),
            };
            if text.chars().count() > MAX_CELL {
                return Err(at.to_owned());
            }
            let _ = write!(
                out,
                "<c r=\"{at}\"{style} t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
                xml(&text)
            );
        }
    }
    Ok(())
}

/// Text escaped for XML, without the characters XML 1.0 cannot hold.
fn xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if c < ' ' || c == '\u{fffe}' || c == '\u{ffff}' => {}
            c => out.push(c),
        }
    }
    out
}

fn content_types() -> String {
    let ct = "application/vnd.openxmlformats-officedocument.spreadsheetml";
    format!(
        "{HEAD}<Types xmlns=\"{PKG}/content-types\">\
         <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
         <Default Extension=\"xml\" ContentType=\"application/xml\"/>\
         <Override PartName=\"/xl/workbook.xml\" ContentType=\"{ct}.sheet.main+xml\"/>\
         <Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"{ct}.worksheet+xml\"/>\
         <Override PartName=\"/xl/styles.xml\" ContentType=\"{ct}.styles+xml\"/></Types>"
    )
}

fn root_rels() -> String {
    format!(
        "{HEAD}<Relationships xmlns=\"{PKG}/relationships\">\
         <Relationship Id=\"rId1\" Type=\"{REL}/officeDocument\" Target=\"xl/workbook.xml\"/>\
         </Relationships>"
    )
}

fn workbook(sheet: &str) -> String {
    format!(
        "{HEAD}<workbook xmlns=\"{MAIN}\" xmlns:r=\"{REL}\"><sheets>\
         <sheet name=\"{}\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>",
        xml(sheet)
    )
}

fn workbook_rels() -> String {
    format!(
        "{HEAD}<Relationships xmlns=\"{PKG}/relationships\">\
         <Relationship Id=\"rId1\" Type=\"{REL}/worksheet\" Target=\"worksheets/sheet1.xml\"/>\
         <Relationship Id=\"rId2\" Type=\"{REL}/styles\" Target=\"styles.xml\"/></Relationships>"
    )
}

/// Two cell styles: 0 plain, 1 bold (the header).
fn styles() -> String {
    format!(
        "{HEAD}<styleSheet xmlns=\"{MAIN}\">\
         <fonts count=\"2\"><font><sz val=\"11\"/><name val=\"Calibri\"/></font>\
         <font><b/><sz val=\"11\"/><name val=\"Calibri\"/></font></fonts>\
         <fills count=\"2\"><fill><patternFill patternType=\"none\"/></fill>\
         <fill><patternFill patternType=\"gray125\"/></fill></fills>\
         <borders count=\"1\"><border><left/><right/><top/><bottom/><diagonal/></border></borders>\
         <cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>\
         <cellXfs count=\"2\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/>\
         <xf numFmtId=\"0\" fontId=\"1\" fillId=\"0\" borderId=\"0\" xfId=\"0\" applyFont=\"1\"/></cellXfs>\
         <cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles>\
         </styleSheet>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stdlib_files::call_node;
    use calamine::{Data, Reader, Xlsx};

    #[test]
    fn calamine_reads_what_it_writes() {
        let input = json!({
            "rows": [
                { "nome": "Ana & <Bia>", "idade": 31, "ativo": true, "obs": "=1+1" },
                { "nome": "João", "saldo": 10.5, "tags": ["a"] }
            ],
            "sheetName": "Clientes"
        });
        let out = call_node(&contract(), run, &input).unwrap();
        let bytes =
            crate::stdlib::decode(out["contentBase64"].as_str().unwrap(), "base64").unwrap();
        let mut book: Xlsx<_> = Xlsx::new(std::io::Cursor::new(bytes)).unwrap();
        assert_eq!(book.sheet_names(), ["Clientes"]);
        let range = book.worksheet_range("Clientes").unwrap();
        let rows: Vec<&[Data]> = range.rows().collect();
        let s = |t: &str| Data::String(t.to_owned());
        assert_eq!(
            rows[0],
            [
                s("ativo"),
                s("idade"),
                s("nome"),
                s("obs"),
                s("saldo"),
                s("tags")
            ]
        );
        assert_eq!(
            rows[1][..4],
            [
                Data::Bool(true),
                Data::Float(31.0),
                s("Ana & <Bia>"),
                s("=1+1")
            ]
        );
        assert_eq!(rows[2][2], s("João"));
        assert_eq!(rows[2][4], Data::Float(10.5));
        assert_eq!(rows[2][5], s("[\"a\"]"));
    }

    #[test]
    fn too_many_rows_fail() {
        let rows = vec![json!({}); 10_001];
        let err = call_node(&contract(), run, &json!({ "rows": rows })).unwrap_err();
        assert_eq!(err.code, "too_large");
    }
}
