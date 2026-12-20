//! `money/apply-fee@1`: the fee on an amount in minor units: a percentage in basis points (399
//! is 3.99%) rounded to a whole cent by `rounding`, plus a fixed fee. Answers the gross amount,
//! the fee and the net (`gross - fee`); a fee above the amount fails with `fee_exceeds_amount`
//! instead of answering a negative net.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, int, node};
use crate::stdlib_money::{
    MoneyError, Rounding, amount_in, div_round, fail, fit, rounding_in, rounding_schema,
};

pub const ID: &str = "money/apply-fee@1";

/// Input `{amount, bps?, fixed?, rounding?}`; output `{gross, fee, percentFee, fixedFee, net}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Applies a percentage fee (basis points) plus a fixed fee to an amount in minor units; gives gross, fee and net.",
            "input": { "type": "object", "additionalProperties": false, "required": ["amount"],
                "properties": {
                    "amount": { "type": "integer", "minimum": 0, "description": "The gross amount, in minor units (cents)." },
                    "bps": { "type": "integer", "minimum": 0, "maximum": 10000, "default": 0,
                        "description": "The percentage fee in basis points: 399 is 3.99%." },
                    "fixed": { "type": "integer", "minimum": 0, "default": 0, "description": "A fixed fee in minor units." },
                    "rounding": rounding_schema("half-even")
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["gross", "fee", "percentFee", "fixedFee", "net"],
                "properties": {
                    "gross": { "type": "integer" },
                    "fee": { "type": "integer", "description": "percentFee + fixedFee." },
                    "percentFee": { "type": "integer" },
                    "fixedFee": { "type": "integer" },
                    "net": { "type": "integer", "description": "gross - fee." }
                } },
            "errors": ["invalid_amount", "fee_exceeds_amount", "overflow"],
            "errorMeanings": {
                "invalid_amount": "amount, bps or fixed is not a non-negative integer within 64 bits (bps at most 10000).",
                "fee_exceeds_amount": "The fee is more than the amount, so the net would be negative.",
                "overflow": "The fee does not fit a 64-bit integer of minor units."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let gross = amount_in(input, "amount", call)?;
    let fixed = match input.get("fixed") {
        None | Some(Value::Null) => 0,
        Some(_) => amount_in(input, "fixed", call)?,
    };
    let bps = int(input, "bps", 0);
    if gross < 0 || fixed < 0 || !(0..=10_000).contains(&bps) {
        return Err(call.fail(
            "invalid_amount",
            "amount, bps and fixed must not be negative; bps is at most 10000.",
        ));
    }
    let mode = rounding_in(input, Rounding::HalfEven);
    let (percent, fee) =
        fee(gross, bps, fixed, mode).map_err(|e| fail(call, e, "invalid_amount"))?;
    if fee > gross {
        return Err(call.fail(
            "fee_exceeds_amount",
            format!("The fee {fee} is more than the amount {gross}."),
        ));
    }
    Ok(
        json!({ "gross": gross, "fee": fee, "percentFee": percent, "fixedFee": fixed, "net": gross - fee }),
    )
}

/// The percentage part and the whole fee.
pub(crate) fn fee(
    gross: i64,
    bps: i64,
    fixed: i64,
    mode: Rounding,
) -> Result<(i64, i64), MoneyError> {
    let product = i128::from(gross) * i128::from(bps);
    let percent = fit(div_round(product, 10_000, mode)?)?;
    let fee = percent.checked_add(fixed).ok_or(MoneyError::Overflow)?;
    Ok((percent, fee))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    #[test]
    fn the_fee_and_the_net_always_add_up_to_the_gross() {
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        for _ in 0..20_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let gross = i64::try_from(x >> 1).unwrap() >> (x % 60);
            let bps = i64::try_from(x % 10_001).unwrap();
            let fixed = i64::try_from((x >> 20) % 1000).unwrap();
            for mode in [Rounding::HalfEven, Rounding::HalfUp, Rounding::Down] {
                let (percent, fee) = fee(gross, bps, fixed, mode).unwrap();
                assert_eq!(fee, percent + fixed);
                assert!(percent >= 0 && percent <= gross, "{gross} {bps}");
                let exact = i128::from(gross) * i128::from(bps);
                assert!((i128::from(percent) * 10_000 - exact).abs() < 10_000);
            }
        }
    }
}
