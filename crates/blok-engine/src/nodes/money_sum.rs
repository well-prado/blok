//! `money/sum@1`: adds a list of `{amount, currency}` (minor units) per currency, so BRL and
//! USD are never added together. With `currency` every item must be in it (`currency_mismatch`
//! else) and `amount` is the total. A total beyond 64 bits fails with `overflow`, never wraps.

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text};
use crate::stdlib_money::{amount_in, currency_in, currency_schema};

pub const ID: &str = "money/sum@1";

/// The most items one call adds.
const MAX_ITEMS: usize = 10_000;

/// Input `{items, currency?}`; output `{totals, byCurrency, amount, count}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Sums a list of {amount, currency} in minor units per currency, with overflow checked.",
            "input": { "type": "object", "additionalProperties": false, "required": ["items"],
                "properties": {
                    "items": { "type": "array", "items": { "type": "object", "required": ["amount", "currency"],
                        "properties": { "amount": { "type": "integer" }, "currency": currency_schema() } } },
                    "currency": { "type": "string", "pattern": "^[A-Z]{3}$",
                        "description": "When given, every item must be in this currency and amount is their total." }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["totals", "byCurrency", "amount", "count"],
                "properties": {
                    "totals": { "type": "array", "description": "One entry per currency, by code.",
                        "items": { "type": "object", "additionalProperties": false, "required": ["currency", "amount", "count"],
                            "properties": { "currency": { "type": "string" }, "amount": { "type": "integer" }, "count": { "type": "integer" } } } },
                    "byCurrency": { "type": "object", "additionalProperties": { "type": "integer" },
                        "description": "The total of each currency by code, like {\"BRL\": 1500}." },
                    "amount": { "type": ["integer", "null"], "description": "The total in currency, when given (0 for no items)." },
                    "count": { "type": "integer" }
                } },
            "errors": ["invalid_amount", "unknown_currency", "currency_mismatch", "too_large", "overflow"],
            "errorMeanings": {
                "invalid_amount": "An item's amount is not an integer within 64 bits.",
                "unknown_currency": "A currency is not an ISO 4217 code this node knows.",
                "currency_mismatch": "An item is not in the currency the input names.",
                "too_large": "More than 10000 items.",
                "overflow": "A total does not fit a 64-bit integer of minor units."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let items = input
        .get("items")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    if items.len() > MAX_ITEMS {
        return Err(call.fail(
            "too_large",
            format!("{} items is more than {MAX_ITEMS}.", items.len()),
        ));
    }
    let only = opt_text(input, "currency");
    if only.is_some() {
        currency_in(input, "currency", call)?;
    }
    // Added in i128 (10000 i64 cannot overflow it), so only a total that does not fit fails.
    let mut sums: BTreeMap<&str, (i128, u64)> = BTreeMap::new();
    for (i, item) in items.iter().enumerate() {
        let amount = amount_in(item, "amount", call)?;
        let (code, _) = currency_in(item, "currency", call)?;
        if only.is_some_and(|c| c != code) {
            return Err(call.fail(
                "currency_mismatch",
                format!("items[{i}] is in {code}, not {}.", only.unwrap_or_default()),
            ));
        }
        let entry = sums.entry(code).or_insert((0, 0));
        entry.0 += i128::from(amount);
        entry.1 += 1;
    }
    let mut totals: BTreeMap<&str, (i64, u64)> = BTreeMap::new();
    for (code, (sum, n)) in sums {
        let total = i64::try_from(sum).map_err(|_| {
            call.fail(
                "overflow",
                format!("The {code} total does not fit a 64-bit integer of minor units."),
            )
        })?;
        totals.insert(code, (total, n));
    }
    let list: Vec<Value> = totals
        .iter()
        .map(|(c, (a, n))| json!({ "currency": c, "amount": a, "count": n }))
        .collect();
    let by: serde_json::Map<String, Value> = totals
        .iter()
        .map(|(c, (a, _))| ((*c).to_owned(), json!(a)))
        .collect();
    let amount = only.map(|c| totals.get(c).map_or(0, |t| t.0));
    Ok(json!({ "totals": list, "byCurrency": by, "amount": amount, "count": items.len() }))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    fn sum(input: &Value) -> Result<Value, BlokError> {
        let contract = contract();
        let connections = crate::context::ResolvedConnections::new();
        let call = Call {
            contract: &contract,
            connections: &connections,
            now_ms: 0,
        };
        run(input, &call)
    }

    #[test]
    fn a_long_list_is_refused_and_a_full_one_is_summed() {
        let item = json!({ "amount": i64::MAX / 10_000, "currency": "BRL" });
        let full = json!({ "items": vec![item.clone(); MAX_ITEMS] });
        let out = sum(&full).unwrap();
        assert_eq!(
            out["byCurrency"]["BRL"],
            json!((i64::MAX / 10_000) * 10_000)
        );
        let long = json!({ "items": vec![item; MAX_ITEMS + 1] });
        assert_eq!(sum(&long).unwrap_err().code, "too_large");
    }

    #[test]
    fn totals_are_exact_near_the_limits() {
        let items = json!({ "items": [
            { "amount": i64::MIN, "currency": "USD" }, { "amount": i64::MAX, "currency": "USD" },
            { "amount": i64::MIN, "currency": "EUR" }
        ] });
        let out = sum(&items).unwrap();
        assert_eq!(out["byCurrency"], json!({ "USD": -1, "EUR": i64::MIN }));
        let under = json!({ "items": [
            { "amount": i64::MIN, "currency": "USD" }, { "amount": -1, "currency": "USD" }
        ] });
        assert_eq!(sum(&under).unwrap_err().code, "overflow");
    }
}
