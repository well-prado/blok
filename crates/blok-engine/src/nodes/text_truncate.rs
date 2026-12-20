//! `text/truncate@1`: a text cut to `max` characters (the ellipsis included) or to `max` words,
//! with an ellipsis (`…` unless `ellipsis` says otherwise) when something was cut. By characters
//! it ends on a whole word when one fits (`wholeWords`, on by default), and drops spaces and
//! punctuation left before the ellipsis. Characters are Unicode scalar values.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, int, node, opt_text, text};

pub const ID: &str = "text/truncate@1";

/// Input `{text, max, unit?, ellipsis?, wholeWords?}`; output `{text, truncated}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Shortens a text to a number of characters or words, ending with an ellipsis when cut.",
            "input": { "type": "object", "additionalProperties": false, "required": ["text", "max"],
                "properties": {
                    "text": { "type": "string" },
                    "max": { "type": "integer", "minimum": 1 },
                    "unit": { "type": "string", "enum": ["chars", "words"], "default": "chars" },
                    "ellipsis": { "type": "string", "default": "…" },
                    "wholeWords": { "type": "boolean", "default": true, "description": "With chars, end on a word boundary when one fits." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["text", "truncated"],
                "properties": { "text": { "type": "string" }, "truncated": { "type": "boolean" } } },
            "errors": ["invalid_input"],
            "errorMeanings": { "invalid_input": "The ellipsis is as long as max characters or longer, so no text would fit." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let text = text(input, "text");
    let max = usize::try_from(int(input, "max", 1)).unwrap_or(1).max(1);
    let ellipsis = opt_text(input, "ellipsis").unwrap_or("…");
    let cut = if opt_text(input, "unit") == Some("words") {
        by_words(text, max)
    } else {
        let room = max.checked_sub(ellipsis.chars().count()).filter(|r| *r > 0);
        let Some(room) = room else {
            let why = format!("The ellipsis does not fit in {max} characters.");
            return Err(call.fail("invalid_input", why));
        };
        let whole = input
            .get("wholeWords")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        by_chars(text, max, room, whole)
    };
    Ok(match cut {
        None => json!({ "text": text, "truncated": false }),
        Some(kept) => json!({ "text": format!("{kept}{ellipsis}"), "truncated": true }),
    })
}

/// The first `room` characters of `text` (ending on a word when `whole` and a word fits), or
/// `None` when `text` has no more than `max`.
fn by_chars(text: &str, max: usize, room: usize, whole: bool) -> Option<String> {
    if text.chars().count() <= max {
        return None;
    }
    let end = text.char_indices().nth(room).map_or(text.len(), |(i, _)| i);
    let mut kept = &text[..end];
    let next_is_break = text[end..].starts_with(char::is_whitespace);
    if whole
        && !next_is_break
        && let Some(space) = kept.rfind(char::is_whitespace)
    {
        kept = &kept[..space];
    }
    Some(trim_tail(kept).to_owned())
}

/// The first `max` words of `text`, or `None` when it has no more.
fn by_words(text: &str, max: usize) -> Option<String> {
    let mut words = 0;
    let mut in_word = false;
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            in_word = false;
        } else if !in_word {
            in_word = true;
            words += 1;
            if words > max {
                return Some(trim_tail(&text[..i]).to_owned());
            }
        }
    }
    None
}

/// `text` without the spaces and punctuation (`,`, `;`, `:`, `-`) it ends with.
fn trim_tail(text: &str) -> &str {
    text.trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '–' | '—')
    })
}
