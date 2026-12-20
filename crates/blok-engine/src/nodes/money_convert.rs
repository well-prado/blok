//! `money/convert@1`: an amount in minor units of one currency in another at the rate the input
//! gives (1 unit of `from` is `rate` units of `to`), as a decimal text (`"5.4321"`) or an integer
//! with `rateScale` (`54321` with scale 4), never a float. Minor-unit digits of both currencies
//! are taken into account (BRL cents to JPY yen), and the result is rounded once by `rounding`.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node};
use crate::stdlib_money::{
    MoneyError, Rounding, amount_in, currency_in, currency_schema, decimal, digits, div_round,
    fail, fit, pow10, rounding_in, rounding_schema,
};

pub const ID: &str = "money/convert@1";

/// Input `{amount, from, to, rate, rateScale?, rounding?}`; output `{amount, currency, rate}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Converts an amount in minor units to another currency at a given rate (decimal text or integer with scale), without floats.",
            "input": { "type": "object", "additionalProperties": false, "required": ["amount", "from", "to", "rate"],
                "properties": {
                    "amount": { "type": "integer", "description": "Minor units (cents) of from." },
                    "from": currency_schema(),
                    "to": currency_schema(),
                    "rate": { "type": ["string", "integer"],
                        "description": "Units of to for 1 unit of from: a decimal text like \"5.4321\", or an integer read with rateScale." },
                    "rateScale": { "type": "integer", "minimum": 0, "maximum": 18,
                        "description": "Decimal places of an integer rate (54321 with 4 is 5.4321)." },
                    "rounding": rounding_schema("half-even")
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["amount", "currency", "rate"],
                "properties": {
                    "amount": { "type": "integer", "description": "Minor units of to." },
                    "currency": { "type": "string" },
                    "rate": { "type": "string", "description": "The rate used, as a decimal text." }
                } },
            "errors": ["invalid_amount", "unknown_currency", "invalid_rate", "overflow"],
            "errorMeanings": {
                "invalid_amount": "amount is not an integer within 64 bits.",
                "unknown_currency": "from or to is not an ISO 4217 code this node knows.",
                "invalid_rate": "rate is not a positive decimal (at most 18 decimals), or a decimal text came with rateScale.",
                "overflow": "The converted amount does not fit a 64-bit integer of minor units."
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
    let (_, from) = currency_in(input, "from", call)?;
    let (to_code, to) = currency_in(input, "to", call)?;
    let (rate, scale) = rate(input).map_err(|e| fail(call, e, "invalid_rate"))?;
    let mode = rounding_in(input, Rounding::HalfEven);
    let converted = convert(amount, (rate, scale), from, to, mode)
        .map_err(|e| fail(call, e, "invalid_rate"))?;
    let shown = digits(rate.unsigned_abs(), scale, None, '.');
    Ok(json!({ "amount": converted, "currency": to_code, "rate": shown }))
}

/// The rate as `(digits, scale)`, positive.
fn rate(input: &Value) -> Result<(i128, u32), MoneyError> {
    let scale = input.get("rateScale").filter(|v| !v.is_null());
    let (digits, scale) = match (input.get("rate"), scale) {
        (Some(Value::String(text)), None) => decimal(text)?,
        (Some(Value::Number(n)), scale) => {
            let digits = n
                .as_i64()
                .map(i128::from)
                .ok_or_else(|| MoneyError::Invalid("rate is not an integer".into()))?;
            let scale = scale
                .map_or(Some(0), Value::as_u64)
                .and_then(|s| u32::try_from(s).ok())
                .filter(|s| *s <= 18);
            (
                digits,
                scale.ok_or_else(|| MoneyError::Invalid("rateScale is 0 to 18".into()))?,
            )
        }
        _ => {
            return Err(MoneyError::Invalid(
                "give rate as a decimal text, or an integer with rateScale".into(),
            ));
        }
    };
    if digits <= 0 {
        return Err(MoneyError::Invalid("rate must be more than zero".into()));
    }
    Ok((digits, scale))
}

/// `amount` minor units of a currency with `from` digits, at `rate`, in minor units of one with
/// `to` digits: `amount * rate * 10^to / (10^scale * 10^from)`, rounded once.
pub(crate) fn convert(
    amount: i64,
    rate: (i128, u32),
    from: u32,
    to: u32,
    mode: Rounding,
) -> Result<i64, MoneyError> {
    let (digits, scale) = rate;
    let num = i128::from(amount)
        .checked_mul(digits)
        .and_then(|n| n.checked_mul(pow10(to).ok()?))
        .ok_or(MoneyError::Overflow)?;
    let den = pow10(scale)?
        .checked_mul(pow10(from)?)
        .ok_or(MoneyError::Overflow)?;
    fit(div_round(num, den, mode)?)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    #[test]
    fn a_rate_of_one_between_like_currencies_is_the_same_amount() {
        for amount in [0, 1, -1, 99, i64::MAX, i64::MIN] {
            for mode in [Rounding::HalfEven, Rounding::HalfUp, Rounding::Down] {
                assert_eq!(convert(amount, (1, 0), 2, 2, mode), Ok(amount));
                assert_eq!(convert(amount, (1_000, 3), 2, 2, mode), Ok(amount));
            }
        }
    }

    #[test]
    fn digits_of_both_currencies_count() {
        // 1 KWD (1000 fils) at 3.25 USD is 325 cents; 325 cents back at 0.3077 is 100 fils.
        assert_eq!(convert(1000, (325, 2), 3, 2, Rounding::HalfEven), Ok(325));
        assert_eq!(convert(325, (3077, 4), 2, 3, Rounding::HalfEven), Ok(1000));
        // A huge rate overflows instead of wrapping.
        assert_eq!(
            convert(i64::MAX, (i128::from(i64::MAX), 0), 2, 3, Rounding::Down),
            Err(MoneyError::Overflow)
        );
        assert_eq!(convert(-7, (5, 1), 2, 2, Rounding::HalfEven), Ok(-4));
        assert_eq!(convert(-7, (5, 1), 2, 2, Rounding::HalfUp), Ok(-4));
        assert_eq!(convert(-5, (5, 1), 2, 2, Rounding::HalfEven), Ok(-2));
        assert_eq!(convert(-5, (5, 1), 2, 2, Rounding::HalfUp), Ok(-3));
        assert_eq!(convert(-5, (5, 1), 2, 2, Rounding::Down), Ok(-2));
    }
}
