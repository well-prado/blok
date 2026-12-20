//! `zip/create@1`: files given as `{name, contentBase64}` joined into one zip archive (deflate,
//! or stored), as base64. Names are relative paths with `/`: a name that is empty, absolute
//! (`/x`, `C:x`), climbs (`..`), uses `\` or repeats another fails with `invalid_name`, so the
//! archive never writes outside the folder it is unpacked in. Every entry is dated 1980-01-01,
//! so the same files give the same bytes. Files travel inline: at most 5 MB in all, decoded (a
//! `{storageKey}` form waits for a storage interface).

use std::collections::BTreeSet;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, encode, opt_text, slow_node, text};
use crate::stdlib_files::{MAX_BYTES, content, items, too_large, zip_files};

pub const ID: &str = "zip/create@1";

/// Input `{files: [{name, contentBase64}], compression?}`; output
/// `{contentBase64, bytes, fileCount}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Joins files [{name, contentBase64}] into a zip archive (base64). Inline content only, 5 MB at most in all (no storageKey yet).",
            "input": { "type": "object", "additionalProperties": false, "required": ["files"],
                "properties": {
                    "files": { "type": "array", "items": { "type": "object", "additionalProperties": false,
                        "required": ["name", "contentBase64"],
                        "properties": {
                            "name": { "type": "string", "description": "Relative path inside the zip, with / (docs/a.txt)." },
                            "contentBase64": { "type": "string" }
                        } } },
                    "compression": { "type": "string", "enum": ["deflate", "store"], "default": "deflate" }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["contentBase64", "bytes", "fileCount"],
                "properties": {
                    "contentBase64": { "type": "string" },
                    "bytes": { "type": "integer", "description": "Size of the zip." },
                    "fileCount": { "type": "integer" }
                } },
            "errors": ["invalid_name", "invalid_base64", "too_large"],
            "errorMeanings": {
                "invalid_name": "A name is empty, absolute, holds .. or \\, or repeats another.",
                "invalid_base64": "A file's contentBase64 is not base64.",
                "too_large": "The files are over 5 MB in all (or the zip is), or there are over 10,000."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(slow_node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let list = items(input, "files", call)?;
    let mut seen = BTreeSet::new();
    let mut files = Vec::with_capacity(list.len());
    let mut total = 0_usize;
    for file in list {
        let name = text(file, "name");
        if let Some(why) = bad_name(name) {
            return Err(call.fail("invalid_name", format!("\"{name}\": {why}.")));
        }
        if !seen.insert(name) {
            return Err(call.fail("invalid_name", format!("\"{name}\" is given twice.")));
        }
        let bytes = content(file, "contentBase64", call)?;
        total += bytes.len();
        if total > MAX_BYTES {
            return Err(too_large(call, "The files are over 5 MB in all."));
        }
        files.push((name.to_owned(), bytes));
    }
    let deflate = opt_text(input, "compression") != Some("store");
    let zip = zip_files(&files, deflate).map_err(|e| BlokError::unexpected(e, ID))?;
    if zip.len() > MAX_BYTES {
        return Err(too_large(call, "The zip is over 5 MB."));
    }
    Ok(json!({
        "contentBase64": encode(&zip, "base64").unwrap_or_default(),
        "bytes": zip.len(),
        "fileCount": files.len()
    }))
}

/// Why a name may not go into the zip, if it may not.
fn bad_name(name: &str) -> Option<&'static str> {
    if name.is_empty() || name.ends_with('/') {
        return Some("a file needs a name");
    }
    if name.starts_with('/') || name.as_bytes().get(1) == Some(&b':') {
        return Some("the name must be a relative path");
    }
    if name.contains('\\') || name.contains('\0') {
        return Some("use / between folders (no \\ or NUL)");
    }
    if name.split('/').any(|part| part == ".." || part.is_empty()) {
        return Some("the name may not hold .. or an empty folder");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::stdlib_files::call_node;

    #[test]
    fn too_many_or_too_big_files_fail() {
        let files: Vec<Value> = (0..10_001)
            .map(|i| json!({ "name": format!("f{i}"), "contentBase64": "" }))
            .collect();
        let err = call_node(&contract(), run, &json!({ "files": files })).unwrap_err();
        assert_eq!(err.code, "too_large");
        let big = encode(&vec![7_u8; 3 * 1024 * 1024], "base64").unwrap();
        let two = json!({ "files": [
            { "name": "a", "contentBase64": big }, { "name": "b", "contentBase64": big }
        ] });
        assert_eq!(
            call_node(&contract(), run, &two).unwrap_err().code,
            "too_large"
        );
    }

    #[test]
    fn the_zip_opens_with_its_files() {
        let input = json!({ "files": [{ "name": "docs/a.txt", "contentBase64": "b2zDoQ==" }] });
        let out = call_node(&contract(), run, &input).unwrap();
        let bytes =
            crate::stdlib::decode(out["contentBase64"].as_str().unwrap(), "base64").unwrap();
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut zip.by_name("docs/a.txt").unwrap(), &mut text).unwrap();
        assert_eq!(text, "olá");
    }

    #[test]
    fn names_stay_inside_the_folder() {
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "C:x",
            "a\\b",
            "a//b",
            "dir/",
        ] {
            assert!(bad_name(bad).is_some(), "{bad}");
        }
        for good in ["a.txt", "docs/a b.txt", "./a", "..a", "a..b/c"] {
            assert!(bad_name(good).is_none(), "{good}");
        }
    }
}
