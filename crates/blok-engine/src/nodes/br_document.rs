//! `validate/br-document@1`: whether a text is a valid Brazilian CPF or CNPJ (check digits),
//! which of the two, its bare form to store and its formatted form to show. Takes it with or
//! without punctuation, and reads the alphanumeric CNPJ the Receita Federal issues from July
//! 2026 (letters in the first 12 places, valued by their ASCII code minus 48).

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};

pub const ID: &str = "validate/br-document@1";

/// Input `{document}`; output `{valid, kind, digits, formatted}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Checks a Brazilian CPF or CNPJ (also the alphanumeric CNPJ) and gives its bare and formatted forms.",
            "input": { "type": "object", "additionalProperties": false, "required": ["document"],
                "properties": { "document": { "type": "string" } } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["valid", "kind", "digits", "formatted"],
                "properties": {
                    "valid": { "type": "boolean" },
                    "kind": { "type": "string", "enum": ["cpf", "cnpj", "unknown"] },
                    "digits": { "type": "string", "description": "Without punctuation, upper case; empty when not valid." },
                    "formatted": { "type": "string", "description": "000.000.000-00 or 00.000.000/0000-00; empty when not valid." }
                } }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

#[allow(clippy::unnecessary_wraps)] // a standard node's function has this signature (stdlib::Run)
fn run(input: &Value, _call: &Call<'_>) -> Result<Value, BlokError> {
    let bare: String = text(input, "document")
        .chars()
        .filter(|c| !matches!(c, '.' | '-' | '/' | ' '))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let (kind, valid) = match bare.len() {
        11 => ("cpf", cpf_ok(&bare)),
        14 => ("cnpj", cnpj_ok(&bare)),
        _ => ("unknown", false),
    };
    if !valid {
        return Ok(json!({ "valid": false, "kind": kind, "digits": "", "formatted": "" }));
    }
    let b = &bare;
    let formatted = if kind == "cpf" {
        format!("{}.{}.{}-{}", &b[..3], &b[3..6], &b[6..9], &b[9..])
    } else {
        format!(
            "{}.{}.{}/{}-{}",
            &b[..2],
            &b[2..5],
            &b[5..8],
            &b[8..12],
            &b[12..]
        )
    };
    Ok(json!({ "valid": true, "kind": kind, "digits": bare, "formatted": formatted }))
}

/// The check digit of `values` under `weights` (mod 11).
fn check_digit(values: &[u32], weights: &[u32]) -> u32 {
    let sum: u32 = values.iter().zip(weights).map(|(v, w)| v * w).sum();
    if sum % 11 < 2 { 0 } else { 11 - sum % 11 }
}

pub(crate) fn cpf_ok(bare: &str) -> bool {
    let Some(d) = bare
        .chars()
        .map(|c| c.to_digit(10))
        .collect::<Option<Vec<u32>>>()
    else {
        return false;
    };
    if d.len() != 11 {
        return false;
    }
    if d.iter().all(|x| *x == d[0]) {
        return false;
    }
    let first = check_digit(&d[..9], &[10, 9, 8, 7, 6, 5, 4, 3, 2]);
    let second = check_digit(&d[..10], &[11, 10, 9, 8, 7, 6, 5, 4, 3, 2]);
    d[9] == first && d[10] == second
}

pub(crate) fn cnpj_ok(bare: &str) -> bool {
    let chars: Vec<char> = bare.chars().collect();
    if chars.len() != 14 {
        return false;
    }
    let base_ok = chars[..12].iter().all(char::is_ascii_alphanumeric);
    let dv: Option<Vec<u32>> = chars[12..].iter().map(|c| c.to_digit(10)).collect();
    let (true, Some(dv)) = (base_ok, dv) else {
        return false;
    };
    let mut values: Vec<u32> = chars[..12].iter().map(|c| u32::from(*c) - 48).collect();
    if values.iter().all(|x| *x == values[0]) {
        return false;
    }
    let w = [6, 5, 4, 3, 2, 9, 8, 7, 6, 5, 4, 3, 2];
    let first = check_digit(&values, &w[1..]);
    values.push(first);
    let second = check_digit(&values, &w);
    dv == [first, second]
}
