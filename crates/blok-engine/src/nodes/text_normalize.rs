//! `text/normalize@1`: a text in the form searches and comparisons want: lower case, accents
//! removed (`São Paulo` gives `sao paulo`, the folding of `text/slug@1` plus any letter's
//! combining marks), runs of spaces, tabs and line breaks made one space, and trimmed. Each step
//! can be turned off; `removePunctuation` also turns punctuation and symbols into spaces.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};
use crate::stdlib_text::fold_accents;

pub const ID: &str = "text/normalize@1";

/// Input `{text, lowercase?, removeAccents?, collapseSpaces?, removePunctuation?}`; output `{text}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Normalizes a text for search and comparison: lower case, accents removed, spaces collapsed.",
            "input": { "type": "object", "additionalProperties": false, "required": ["text"],
                "properties": {
                    "text": { "type": "string" },
                    "lowercase": { "type": "boolean", "default": true },
                    "removeAccents": { "type": "boolean", "default": true },
                    "collapseSpaces": { "type": "boolean", "default": true, "description": "Runs of whitespace become one space; the ends are trimmed." },
                    "removePunctuation": { "type": "boolean", "default": false, "description": "Punctuation and symbols become spaces." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["text"],
                "properties": { "text": { "type": "string" } } }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

#[allow(clippy::unnecessary_wraps)] // a standard node's function has this signature (stdlib::Run)
fn run(input: &Value, _call: &Call<'_>) -> Result<Value, BlokError> {
    let flag =
        |key: &str, default: bool| input.get(key).and_then(Value::as_bool).unwrap_or(default);
    let mut out = text(input, "text").to_owned();
    if flag("removeAccents", true) {
        out = fold_accents(&out);
    }
    if flag("lowercase", true) {
        out = out.to_lowercase();
    }
    if flag("removePunctuation", false) {
        out = out
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c.is_whitespace() {
                    c
                } else {
                    ' '
                }
            })
            .collect();
    }
    if flag("collapseSpaces", true) {
        out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    Ok(json!({ "text": out }))
}
