//! What the file-format nodes in `src/nodes/` share (`csv/*`, `xlsx/*`, `zip/create@1`,
//! `qr/generate@1`): binary values as `contentBase64` with a size cap, table columns, and zip
//! archives written the same way every time (fixed timestamps, so a replay gives the same bytes).

use std::collections::BTreeSet;
use std::io::{Cursor, Read, Write};

use blok_domain::BlokError;
use serde_json::{Map, Value};

use crate::stdlib::{Call, decode};

/// The largest file a node reads or writes: 5 MB once decoded.
pub(crate) const MAX_BYTES: usize = 5 * 1024 * 1024;
/// The most rows (or files) a node takes or gives.
pub(crate) const MAX_ITEMS: usize = 10_000;
/// The most bytes the entries of a zip read by a node may expand to (a zip bomb stops here).
pub(crate) const MAX_EXPANDED: u64 = 64 * 1024 * 1024;

/// The bytes of the base64 text at `key`: `too_large` past [`MAX_BYTES`], `invalid_base64`
/// when it is not base64.
pub(crate) fn content(input: &Value, key: &str, call: &Call<'_>) -> Result<Vec<u8>, BlokError> {
    let text: String = input
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    if text.len() / 4 * 3 > MAX_BYTES + 3 {
        return Err(too_large(call, &format!("{key} is over 5 MB.")));
    }
    let bytes = decode(&text, "base64")
        .or_else(|| decode(&text, "base64url"))
        .ok_or_else(|| call.fail("invalid_base64", format!("{key} is not base64.")))?;
    if bytes.len() > MAX_BYTES {
        return Err(too_large(call, &format!("{key} is over 5 MB.")));
    }
    Ok(bytes)
}

/// `too_large` with `why`.
pub(crate) fn too_large(call: &Call<'_>, why: &str) -> BlokError {
    call.fail("too_large", why.to_owned())
}

/// The list at `key`, `too_large` past [`MAX_ITEMS`].
pub(crate) fn items<'a>(
    input: &'a Value,
    key: &str,
    call: &Call<'_>,
) -> Result<&'a [Value], BlokError> {
    let list = input
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if list.len() > MAX_ITEMS {
        return Err(too_large(
            call,
            &format!("{key} has {} items; the most is {MAX_ITEMS}.", list.len()),
        ));
    }
    Ok(list)
}

/// The column names given at `columns`, or every key of the rows in alphabetical order.
pub(crate) fn columns(input: &Value, rows: &[Value]) -> Vec<String> {
    if let Some(given) = input.get("columns").and_then(Value::as_array) {
        return given
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
    }
    let keys: BTreeSet<&String> = rows
        .iter()
        .filter_map(Value::as_object)
        .flat_map(Map::keys)
        .collect();
    keys.into_iter().cloned().collect()
}

/// A spreadsheet column name: 0 is `A`, 25 `Z`, 26 `AA`.
pub(crate) fn column_letter(index: usize) -> String {
    let mut n = index + 1;
    let mut out = Vec::new();
    while n > 0 {
        let rem = (n - 1) % 26;
        out.push(char::from(b'A' + u8::try_from(rem).unwrap_or(0)));
        n = (n - 1) / 26;
    }
    out.iter().rev().collect()
}

/// The names of a row read without a header: given `columns` first, letters for the rest.
pub(crate) fn names_for(given: &[String], width: usize) -> Vec<String> {
    (0..width.max(given.len()))
        .map(|i| given.get(i).cloned().unwrap_or_else(|| column_letter(i)))
        .collect()
}

/// A header row's names, `invalid_input` when two are the same.
pub(crate) fn header_names(cells: Vec<String>, call: &Call<'_>) -> Result<Vec<String>, BlokError> {
    let mut seen = BTreeSet::new();
    for name in &cells {
        if !name.is_empty() && !seen.insert(name.as_str()) {
            return Err(call.fail(
                "invalid_input",
                format!("The header names column \"{name}\" twice; give `columns`."),
            ));
        }
    }
    Ok(cells
        .into_iter()
        .enumerate()
        .map(|(i, n)| if n.is_empty() { column_letter(i) } else { n })
        .collect())
}

/// A cell value as text: strings as they are, null as empty, other values as JSON.
pub(crate) fn cell_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// A zip archive of `files` (`(name, bytes)`), deflated or stored, dated 1980-01-01.
pub(crate) fn zip_files(files: &[(String, Vec<u8>)], deflate: bool) -> Result<Vec<u8>, String> {
    use zip::write::SimpleFileOptions;
    let method = if deflate {
        zip::CompressionMethod::Deflated
    } else {
        zip::CompressionMethod::Stored
    };
    let options = SimpleFileOptions::default()
        .compression_method(method)
        .last_modified_time(zip::DateTime::default())
        .unix_permissions(0o644);
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        writer
            .start_file(name.as_str(), options)
            .map_err(|e| e.to_string())?;
        writer.write_all(bytes).map_err(|e| e.to_string())?;
    }
    writer
        .finish()
        .map(Cursor::into_inner)
        .map_err(|e| e.to_string())
}

/// Whether every entry of the zip in `bytes` opens and all of them expand to at most
/// [`MAX_EXPANDED`] bytes, counted by decompressing them (sizes in the headers can lie).
pub(crate) fn zip_expands_within(bytes: &[u8]) -> Result<bool, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let mut total = 0_u64;
    for i in 0..archive.len() {
        let entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let left = MAX_EXPANDED.saturating_sub(total);
        let read = std::io::copy(&mut entry.take(left + 1), &mut std::io::sink())
            .map_err(|e| e.to_string())?;
        total = total.saturating_add(read);
        if total > MAX_EXPANDED {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Runs a standard node's function on `input` (what the nodes' unit tests call).
#[cfg(test)]
pub(crate) fn call_node(
    contract: &blok_domain::NodeContract,
    run: crate::stdlib::Run,
    input: &Value,
) -> Result<Value, BlokError> {
    let connections = crate::context::ResolvedConnections::new();
    let call = Call {
        contract,
        connections: &connections,
        now_ms: 0,
    };
    run(input, &call)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_letters() {
        let names: Vec<String> = [0, 25, 26, 51, 52, 701, 702]
            .iter()
            .map(|i| column_letter(*i))
            .collect();
        assert_eq!(names, ["A", "Z", "AA", "AZ", "BA", "ZZ", "AAA"]);
    }

    #[test]
    fn zips_are_the_same_every_time() {
        let files = vec![("a.txt".to_owned(), b"hello hello hello".to_vec())];
        let one = zip_files(&files, true).unwrap();
        assert_eq!(one, zip_files(&files, true).unwrap());
        assert_eq!(zip_expands_within(&one), Ok(true));
    }

    #[test]
    fn a_zip_bomb_is_caught() {
        let big = vec![0_u8; usize::try_from(MAX_EXPANDED).unwrap() + 10];
        let bomb = zip_files(&[("zeros".to_owned(), big)], true).unwrap();
        assert!(bomb.len() < MAX_BYTES);
        assert_eq!(zip_expands_within(&bomb), Ok(false));
    }
}
