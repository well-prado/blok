//! `money/parse@1`: a written amount (`R$ 1.234,56`, `1234.56`, `1,234.56`, `(10,00)`) as
//! minor units of its currency, read digit by digit (never through a float). With `locale` its
//! marks are the locale's; without one, the last of `.`/`,` is the decimal mark when both
//! appear, and a single mark followed by exactly 3 digits (`1.234`) is refused as ambiguous.
//! More decimals than the currency has are refused unless they are zeros (`1,500` BRL is 150).

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse_contract, node, opt_text, text};
use crate::stdlib_money::{LOCALES, currency_in, currency_schema, fail, locale, parse};

pub const ID: &str = "money/parse@1";

/// Input `{text, currency, locale?}`; output `{amount, currency}`.
pub fn contract() -> NodeContract {
    parse_contract(
        ID,
        json!({
            "description": "Reads a written amount (R$ 1.234,56, 1,234.56) as minor units (cents), without floats.",
            "input": { "type": "object", "additionalProperties": false, "required": ["text", "currency"],
                "properties": {
                    "text": { "type": "string" },
                    "currency": currency_schema(),
                    "locale": { "type": "string", "enum": LOCALES,
                        "description": "Whose decimal mark the text uses; without it the marks are inferred." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["amount", "currency"],
                "properties": {
                    "amount": { "type": "integer", "description": "Minor units (cents)." },
                    "currency": { "type": "string" }
                } },
            "errors": ["invalid_amount", "unknown_currency", "overflow"],
            "errorMeanings": {
                "invalid_amount": "The text is not an amount of the currency (other characters, bad digit groups, more decimals than it has, or ambiguous marks without a locale).",
                "unknown_currency": "currency is not an ISO 4217 code this node knows.",
                "overflow": "The amount does not fit a 64-bit integer of minor units."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let (code, places) = currency_in(input, "currency", call)?;
    let loc = opt_text(input, "locale").and_then(locale);
    let amount = parse(text(input, "text"), code, places, loc)
        .map_err(|e| fail(call, e, "invalid_amount"))?;
    Ok(json!({ "amount": amount, "currency": code }))
}
