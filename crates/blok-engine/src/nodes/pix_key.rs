//! `br/pix-key@1`: whether a text is a Pix key and of which type (`cpf`, `cnpj`, `email`,
//! `phone`, `evp`), and its normal form as the DICT stores it: CPF and CNPJ bare (upper case,
//! the alphanumeric CNPJ too), e-mail lower case, phone `+55` with DDD and number, the random
//! key (EVP) as a lower case UUID. Answers `{valid: false}` instead of failing.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use super::br_document::{cnpj_ok, cpf_ok};
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};

pub const ID: &str = "br/pix-key@1";

/// Input `{key}`; output `{valid, type, key}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Checks a Pix key, tells its type (cpf, cnpj, email, phone, evp) and gives its normal form.",
            "input": { "type": "object", "additionalProperties": false, "required": ["key"],
                "properties": { "key": { "type": "string", "description": "A CPF or CNPJ (punctuation allowed), an e-mail, a phone starting with +55, or a random key (UUID)." } } },
            "output": { "type": "object", "additionalProperties": false, "required": ["valid", "type", "key"],
                "properties": {
                    "valid": { "type": "boolean" },
                    "type": { "type": "string", "enum": ["cpf", "cnpj", "email", "phone", "evp", "unknown"],
                        "description": "The type its shape suggests, also when it is not valid." },
                    "key": { "type": "string", "description": "The normal form, as the DICT stores it; empty when not valid." }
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
    let (kind, key) = classify(text(input, "key"));
    Ok(json!({ "valid": key.is_some(), "type": kind, "key": key.unwrap_or_default() }))
}

/// The type a key's shape suggests, and its normal form when it is a valid key of that type.
pub(crate) fn classify(key: &str) -> (&'static str, Option<String>) {
    let key = key.trim();
    if key.contains('@') {
        let email = key.to_lowercase();
        let ok = email.len() <= 77 && super::email::check(&email).is_ok();
        return ("email", ok.then_some(email));
    }
    if key.starts_with('+') {
        return ("phone", phone(key));
    }
    if key.len() == 36 && key.contains('-') {
        return ("evp", evp(key));
    }
    let bare: String = key
        .chars()
        .filter(|c| !matches!(c, '.' | '-' | '/' | ' '))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    match bare.len() {
        11 => ("cpf", cpf_ok(&bare).then_some(bare)),
        14 => ("cnpj", cnpj_ok(&bare).then_some(bare)),
        _ => ("unknown", None),
    }
}

/// `+55`, a DDD of two digits 1-9, then 8 digits or 9 starting with 9 (spaces, `-`, `()` allowed).
fn phone(key: &str) -> Option<String> {
    let rest = key.strip_prefix('+')?;
    let mut digits = String::new();
    for c in rest.chars() {
        match c {
            '0'..='9' => digits.push(c),
            ' ' | '-' | '(' | ')' => {}
            _ => return None,
        }
    }
    let local = digits.strip_prefix("55")?;
    let (ddd, number) = local.split_at_checked(2)?;
    let ddd_ok = ddd.len() == 2 && !ddd.contains('0');
    let number_ok = number.len() == 8 || (number.len() == 9 && number.starts_with('9'));
    (ddd_ok && number_ok).then(|| format!("+{digits}"))
}

/// A UUID `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` (hex, any case), lower case.
fn evp(key: &str) -> Option<String> {
    let ok = key.char_indices().all(|(i, c)| {
        if matches!(i, 8 | 13 | 18 | 23) {
            c == '-'
        } else {
            c.is_ascii_hexdigit()
        }
    });
    (ok && key.len() == 36).then(|| key.to_ascii_lowercase())
}
