//! `markdown/render@1`: Markdown (`CommonMark` with tables, strikethrough and task lists) as HTML
//! safe to put in a page: the HTML pulldown-cmark makes goes through the same allowlist as
//! `html/sanitize@1`, so raw HTML or a `javascript:` link in the Markdown does no harm.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use pulldown_cmark::{Options, Parser, html};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};
use crate::stdlib_html::sanitize;

pub const ID: &str = "markdown/render@1";

/// Input `{markdown, images?}`; output `{html}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Renders Markdown (CommonMark, tables, strikethrough, task lists) as sanitized HTML.",
            "input": { "type": "object", "additionalProperties": false, "required": ["markdown"],
                "properties": {
                    "markdown": { "type": "string", "maxLength": 1_000_000 },
                    "images": { "type": "boolean", "default": true, "description": "Keep images (http, https or relative URLs)." }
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
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let markdown = text(input, "markdown");
    let mut raw = String::with_capacity(markdown.len() * 3 / 2);
    html::push_html(&mut raw, Parser::new_ext(markdown, options));
    Ok(json!({ "html": sanitize(&raw, images) }))
}
