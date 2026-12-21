//! Balanced lines for property checks (ADR 0040): a test file's `"balance"` rewrites each
//! generated input so the lines of a list add up to zero per group (a ledger posting's entries,
//! per currency), so a double-entry node's properties are checked on postings, not only on
//! refusals. One input in five is left as generated, so the refusal of unbalanced lines is still
//! exercised.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::property_gen::Rng;

/// Which list to balance: `{ "list": "entries", "amount": "amount", "by": "currency" }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Balance {
    /// The input field holding the lines.
    pub list: String,
    /// The integer field of each line that must add up to zero.
    pub amount: String,
    /// The field that groups the lines (each group adds up to zero on its own); none, one group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

/// Makes the lines of `input` add up to zero per group: the last line of each group with two or
/// more lines takes minus the sum of the others (never zero: when the others already add up to
/// zero, the first moves by one). A group of one line cannot balance and stays as it is.
pub fn balance(input: &mut Value, spec: &Balance, rng: &mut Rng) {
    if rng.below(5) == 0 {
        return;
    }
    let Some(lines) = input.get_mut(&spec.list).and_then(Value::as_array_mut) else {
        return;
    };
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, line) in lines.iter().enumerate() {
        let key = spec
            .by
            .as_ref()
            .and_then(|by| line.get(by))
            .map_or_else(String::new, Value::to_string);
        groups.entry(key).or_default().push(index);
    }
    for members in groups.values() {
        if let Some((last, others)) = members.split_last()
            && let Some(first) = others.first()
        {
            balance_group(lines, &spec.amount, *first, others, *last);
        }
    }
}

fn balance_group(lines: &mut [Value], amount: &str, first: usize, others: &[usize], last: usize) {
    let read = |line: &Value| line.get(amount).and_then(Value::as_i64).unwrap_or(0);
    let mut sum: i64 = others
        .iter()
        .map(|&i| read(&lines[i]))
        .fold(0, i64::saturating_add);
    if sum == 0 {
        let bumped = read(&lines[first]).saturating_add(1);
        set(&mut lines[first], amount, bumped);
        sum = 1;
    }
    set(&mut lines[last], amount, sum.saturating_neg());
}

fn set(line: &mut Value, field: &str, value: i64) {
    if let Some(object) = line.as_object_mut() {
        object.insert(field.to_owned(), Value::from(value));
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use serde_json::json;

    use super::{Balance, balance};
    use crate::property_gen::Rng;

    fn spec() -> Balance {
        serde_json::from_value(json!({ "list": "entries", "amount": "amount", "by": "currency" }))
            .unwrap()
    }

    fn sums(input: &serde_json::Value) -> Vec<(String, i64)> {
        let mut out = std::collections::BTreeMap::new();
        for line in input["entries"].as_array().unwrap() {
            *out.entry(line["currency"].as_str().unwrap().to_owned())
                .or_insert(0) += line["amount"].as_i64().unwrap();
        }
        out.into_iter().collect()
    }

    #[test]
    fn lines_add_up_to_zero_per_group_and_no_balancing_line_is_zero() {
        let mut rng = Rng::new(7);
        let mut balanced = 0;
        for round in 0..200_i64 {
            let mut input = json!({ "entries": [
                { "currency": "BRL", "amount": round - 100 },
                { "currency": "USD", "amount": 5 },
                { "currency": "BRL", "amount": 100 - round },
                { "currency": "USD", "amount": round },
                { "currency": "BRL", "amount": 3 },
                { "currency": "EUR", "amount": 9 }
            ] });
            balance(&mut input, &spec(), &mut rng);
            let s = sums(&input);
            if s.iter().filter(|(c, _)| c != "EUR").all(|(_, t)| *t == 0) {
                balanced += 1;
                assert_ne!(input["entries"][4]["amount"], json!(0), "{input}");
                assert_eq!(input["entries"][5]["amount"], json!(9), "a lone line stays");
            }
        }
        // One input in five is left as generated.
        assert!((140..=180).contains(&balanced), "{balanced}");
    }

    #[test]
    fn others_that_already_add_up_to_zero_move_the_first_line() {
        let mut rng = Rng::new(1);
        let spec = Balance { by: None, ..spec() };
        loop {
            let mut input = json!({ "entries": [
                { "currency": "BRL", "amount": 4 }, { "currency": "BRL", "amount": -4 },
                { "currency": "BRL", "amount": 1 }
            ] });
            balance(&mut input, &spec, &mut rng);
            if input["entries"][2]["amount"] != json!(1) {
                assert_eq!(input["entries"][0]["amount"], json!(5));
                assert_eq!(input["entries"][2]["amount"], json!(-1));
                break;
            }
        }
    }
}
