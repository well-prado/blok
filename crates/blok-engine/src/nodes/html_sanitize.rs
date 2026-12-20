//! `html/sanitize@1`: user HTML (a comment, a rich text field, an e-mail body to show) with only
//! safe markup left: no script, style, event handler, frame, form, SVG or `MathML`, and links and
//! images only to `http`, `https` (links also `mailto`, `tel`) or relative URLs. Unknown tags
//! are dropped but keep their text; links get `rel="nofollow noopener noreferrer"`. See
//! `crate::stdlib_html` for the allowlist.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};
use crate::stdlib_html::sanitize;

pub const ID: &str = "html/sanitize@1";

/// Input `{html, images?}`; output `{html}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Cleans user HTML: removes scripts, styles, event handlers, frames, forms and dangerous URLs, keeping safe formatting.",
            "input": { "type": "object", "additionalProperties": false, "required": ["html"],
                "properties": {
                    "html": { "type": "string", "maxLength": 1_000_000 },
                    "images": { "type": "boolean", "default": true, "description": "Keep <img> (http, https or relative src)." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["html"],
                "properties": { "html": { "type": "string" } } }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

#[allow(clippy::unnecessary_wraps)] // a standard node's function has this signature (stdlib::Run)
fn run(input: &Value, _call: &Call<'_>) -> Result<Value, BlokError> {
    let images = input.get("images").and_then(Value::as_bool).unwrap_or(true);
    Ok(json!({ "html": sanitize(text(input, "html"), images) }))
}
