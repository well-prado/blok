//! `money/allocate@1`: splits an amount in minor units into parts without losing or making a
//! cent: by `weights` (`[70, 30]`, a split), by `percentages` (decimal texts that add up to
//! exactly 100, `["33.34", "33.33", "33.33"]`) or into `parts` equal shares (installments).
//! Each part gets its truncated share and the cents left go one each to the first parts whose
//! share was not whole, so the result is deterministic, always adds up to `amount`, and every
//! part is its exact share rounded down or up (a zero weight gets nothing). A negative
//! amount (a refund) splits as its opposite, negated.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node};
use crate::stdlib_money::{MoneyError, allocate, amount_in, decimal, fail, pow10};

pub const ID: &str = "money/allocate@1";

/// The most parts one call makes.
const MAX_PARTS: usize = 10_000;

/// Input `{amount, weights? | percentages? | parts?}`; output `{parts, total}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Splits an amount in minor units by weights, percentages or into equal parts, never losing a cent (remainder to the first parts).",
            "input": { "type": "object", "additionalProperties": false, "required": ["amount"],
                "properties": {
                    "amount": { "type": "integer", "description": "Minor units (cents)." },
                    "weights": { "type": "array", "items": { "type": "integer", "minimum": 0 },
                        "description": "Relative shares, like [70, 30]." },
                    "percentages": { "type": "array", "items": { "type": ["string", "integer"] },
                        "description": "Decimal texts or integers adding up to exactly 100, like [\"33.34\", \"66.66\"]." },
                    "parts": { "type": "integer", "minimum": 1, "description": "This many equal shares (installments)." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["parts", "total"],
                "properties": {
                    "parts": { "type": "array", "items": { "type": "integer" } },
                    "total": { "type": "integer" }
                } },
            "errors": ["invalid_amount", "invalid_input", "too_large", "overflow"],
            "errorMeanings": {
                "invalid_amount": "amount is not an integer within 64 bits.",
                "invalid_input": "Not exactly one of weights, percentages or parts; an empty list; every weight zero; a weight that is not an integer; or percentages that are not decimals adding up to 100.",
                "too_large": "More than 10000 parts.",
                "overflow": "A share does not fit in 128-bit arithmetic."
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
    let weights = weights(input, call)?;
    let parts = allocate(amount, &weights).map_err(|e| fail(call, e, "invalid_input"))?;
    Ok(json!({ "parts": parts, "total": amount }))
}

fn weights(input: &Value, call: &Call<'_>) -> Result<Vec<i128>, BlokError> {
    let given: Vec<&str> = ["weights", "percentages", "parts"]
        .into_iter()
        .filter(|k| input.get(*k).is_some_and(|v| !v.is_null()))
        .collect();
    let bad = |why: &str| call.fail("invalid_input", why.to_owned());
    let [key] = given.as_slice() else {
        return Err(bad("Give exactly one of weights, percentages or parts."));
    };
    let count = match input.get(*key) {
        Some(Value::Array(list)) => list.len(),
        Some(n) => n
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0),
        None => 0,
    };
    if count > MAX_PARTS {
        return Err(call.fail(
            "too_large",
            format!("{count} parts is more than {MAX_PARTS}."),
        ));
    }
    if count == 0 {
        return Err(bad("There is nothing to split into."));
    }
    let list = || {
        input
            .get(*key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    match *key {
        "parts" => Ok(vec![1; count]),
        "weights" => list()
            .iter()
            .map(|w| w.as_i64().map(i128::from).filter(|w| *w >= 0))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| bad("Every weight must be a non-negative integer.")),
        _ => percentages(&list()).map_err(|e| fail(call, e, "invalid_input")),
    }
}

/// Percentages as integer weights on one scale, checked to add up to exactly 100.
fn percentages(list: &[Value]) -> Result<Vec<i128>, MoneyError> {
    let read = |v: &Value| match v {
        Value::String(s) => decimal(s),
        Value::Number(n) if n.is_u64() => decimal(&n.to_string()),
        _ => Err(MoneyError::Invalid(format!(
            "{v} is not a decimal percentage like \"33.33\""
        ))),
    };
    let values = list.iter().map(read).collect::<Result<Vec<_>, _>>()?;
    let scale = values.iter().map(|(_, s)| *s).max().unwrap_or(0);
    let mut weights = Vec::with_capacity(values.len());
    let mut sum: i128 = 0;
    for (digits, s) in values {
        let w = digits
            .checked_mul(pow10(scale - s)?)
            .ok_or(MoneyError::Overflow)?;
        sum = sum.checked_add(w).ok_or(MoneyError::Overflow)?;
        weights.push(w);
    }
    if sum
        != 100_i128
            .checked_mul(pow10(scale)?)
            .ok_or(MoneyError::Overflow)?
    {
        return Err(MoneyError::Invalid(
            "the percentages do not add up to exactly 100".into(),
        ));
    }
    Ok(weights)
}
