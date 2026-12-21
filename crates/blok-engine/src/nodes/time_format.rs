//! `time/format@1`: a date written for people, with a `strftime` pattern in a time zone
//! (`%d/%m/%Y %H:%M` gives `19/12/2026 11:00`): an e-mail's date, a receipt, a file name. Month
//! and weekday names are English (`%B`, `%A`); write numeric patterns for other languages.

use std::fmt::Write as _;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, date, node, text, timezone};

pub const ID: &str = "time/format@1";

/// Input `{date, format, timezone?}`; output `{text}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Formats a date with a strftime pattern (like %d/%m/%Y %H:%M) in a time zone.",
            "input": { "type": "object", "additionalProperties": false, "required": ["date", "format"],
                "properties": {
                    "date": { "type": ["string", "integer"], "description": "ISO 8601, YYYY-MM-DD, or ms since 1970." },
                    "format": { "type": "string", "minLength": 1 },
                    "timezone": { "type": "string" }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["text"],
                "properties": { "text": { "type": "string" } } },
            "errors": ["invalid_date", "unknown_timezone", "invalid_format"],
            "errorInputs": { "unknown_timezone": ["timezone"] },
            "errorMeanings": {
                "invalid_date": "`date` is not a date.",
                "unknown_timezone": "`timezone` is not an IANA time zone name.",
                "invalid_format": "`format` has a % code strftime does not know."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let tz = timezone(input, call)?;
    let at = date(input, "date", tz, call)?.with_timezone(&tz);
    let pattern = text(input, "format");
    let mut out = String::new();
    write!(out, "{}", at.format(pattern)).map_err(|_| {
        call.fail(
            "invalid_format",
            format!("\"{pattern}\" is not a strftime pattern."),
        )
    })?;
    Ok(json!({ "text": out }))
}
