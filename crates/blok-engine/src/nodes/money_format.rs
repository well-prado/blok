//! `money/format@1`: an amount in minor units (cents) written as a locale writes money:
//! `123456` BRL in `pt-BR` is `R$ 1.234,56`, `123456` USD in `en-US` is `$1,234.56`, in `de-DE`
//! EUR `1.234,56 €`. A negative amount starts with `-`. Spaces are plain U+0020. Also gives the
//! plain decimal (`1234.56`) a PSP API that wants decimals reads.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text};
use crate::stdlib_money::{
    Display, LOCALES, amount_in, currency_in, currency_schema, digits, format, locale,
};

pub const ID: &str = "money/format@1";

/// Input `{amount, currency, locale?, display?}`; output `{text, decimal}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Writes an amount in minor units (cents) as money in a locale (pt-BR R$ 1.234,56, en-US $1,234.56).",
            "input": { "type": "object", "additionalProperties": false, "required": ["amount", "currency"],
                "properties": {
                    "amount": { "type": "integer", "description": "Minor units (cents) of currency." },
                    "currency": currency_schema(),
                    "locale": { "type": "string", "enum": LOCALES, "default": "pt-BR" },
                    "display": { "type": "string", "enum": ["symbol", "code", "none"], "default": "symbol",
                        "description": "symbol: R$; code: BRL; none: the number alone." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["text", "decimal"],
                "properties": {
                    "text": { "type": "string" },
                    "decimal": { "type": "string", "description": "The amount as a plain decimal, like -1234.56." }
                } },
            "errors": ["invalid_amount", "unknown_currency"],
            "errorMeanings": {
                "invalid_amount": "amount is not an integer within 64 bits.",
                "unknown_currency": "currency is not an ISO 4217 code this node knows."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let amount = amount_in(input, "amount", call)?;
    let (code, places) = currency_in(input, "currency", call)?;
    let loc = opt_text(input, "locale")
        .and_then(locale)
        .or_else(|| locale("pt-BR"));
    let display = match opt_text(input, "display") {
        Some("code") => Display::Code,
        Some("none") => Display::None,
        _ => Display::Symbol,
    };
    let text = loc.map(|l| format(amount, code, places, l, display));
    let sign = if amount < 0 { "-" } else { "" };
    let plain = digits(u128::from(amount.unsigned_abs()), places, None, '.');
    Ok(json!({ "text": text.unwrap_or_default(), "decimal": format!("{sign}{plain}") }))
}
