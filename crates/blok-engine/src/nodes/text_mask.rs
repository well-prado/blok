//! `text/mask@1`: a piece of personal data masked for a log line or a screen. Each kind keeps
//! what a person needs to recognise it and hides the rest:
//!
//! - `email`: the first letter and the domain (`j***@example.com`);
//! - `phone`: the last 4 digits, the formatting kept (`(**) *****-4321`);
//! - `cpf`: the middle six digits, as gov.br shows it (`***.982.247-**`);
//! - `cnpj`: all but the first two and the check digits (`**.222.333/0001-**`);
//! - `card`: the last 4 digits in groups of 4 (`**** **** **** 1111`), as PCI DSS allows;
//! - `secret`: nothing (`[REDACTED]`, what the engine's log redaction writes for a key such as
//!   `password` or `cardNumber`).
//!
//! `auto` (the default) tells the kind from the value (check digits for CPF and CNPJ, Luhn for a
//! card) and masks every letter and digit of a value it does not recognise. The Redactor hides
//! values by their key; this node masks one value whatever its key.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use super::br_document::{cnpj_ok, cpf_ok};
use crate::ports::NodeHandler;
use crate::redact::REDACTED;
use crate::stdlib::{Call, contract as parse, node, opt_text, text};

pub const ID: &str = "text/mask@1";

const KINDS: [&str; 7] = ["auto", "email", "phone", "cpf", "cnpj", "card", "secret"];

/// Input `{value, kind?, maskChar?}`; output `{masked, kind}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Masks personal data for logs and screens: e-mail, phone, CPF, CNPJ, card number or a secret.",
            "input": { "type": "object", "additionalProperties": false, "required": ["value"],
                "properties": {
                    "value": { "type": "string", "maxLength": 1000 },
                    "kind": { "type": "string", "enum": KINDS, "default": "auto" },
                    "maskChar": { "type": "string", "minLength": 1, "maxLength": 1, "default": "*" }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["masked", "kind"],
                "properties": {
                    "masked": { "type": "string" },
                    "kind": { "type": "string", "enum": ["email", "phone", "cpf", "cnpj", "card", "secret", "unknown"] }
                } },
            "errors": ["invalid_value"],
            "errorMeanings": { "invalid_value": "The value does not have the form of the kind given (an e-mail without @, a CPF without 11 digits)." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let value = text(input, "value").trim();
    let star = opt_text(input, "maskChar")
        .and_then(|m| m.chars().next())
        .unwrap_or('*');
    let kind = match opt_text(input, "kind").unwrap_or("auto") {
        "auto" => detect(value),
        given => given,
    };
    let masked = match kind {
        "secret" => Some(REDACTED.to_owned()),
        "unknown" => Some(
            value
                .chars()
                .map(|c| if c.is_alphanumeric() { star } else { c })
                .collect(),
        ),
        "email" => email(value, star),
        _ => digits_kind(kind, value, star),
    };
    let Some(masked) = masked else {
        let why = format!("The value is not a {kind}.");
        return Err(call.fail("invalid_value", why));
    };
    Ok(json!({ "masked": masked, "kind": kind }))
}

/// The kind `value` looks like, `unknown` when none.
fn detect(value: &str) -> &'static str {
    if value.contains('@') {
        return if email(value, '*').is_some() {
            "email"
        } else {
            "unknown"
        };
    }
    let Some(bare) = bare(value) else {
        return "unknown";
    };
    let digits = bare.bytes().all(|b| b.is_ascii_digit());
    match bare.len() {
        11 if cpf_ok(&bare) => "cpf",
        14 if cnpj_ok(&bare) => "cnpj",
        12..=19 if digits && luhn(&bare) => "card",
        8..=15 if digits => "phone",
        _ => "unknown",
    }
}

/// The letters and digits of `value` (upper case) when its other characters are only the
/// separators numbers are written with.
fn bare(value: &str) -> Option<String> {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_uppercase());
        } else if !matches!(c, ' ' | '.' | '-' | '/' | '(' | ')' | '+') {
            return None;
        }
    }
    Some(out)
}

fn email(value: &str, star: char) -> Option<String> {
    let (local, domain) = value.rsplit_once('@')?;
    let first = local.chars().next()?;
    if domain.is_empty()
        || local.contains(char::is_whitespace)
        || domain.contains(char::is_whitespace)
    {
        return None;
    }
    let stars: String = std::iter::repeat_n(star, 3).collect();
    Some(format!("{first}{stars}@{domain}"))
}

fn digits_kind(kind: &str, value: &str, star: char) -> Option<String> {
    let bare = bare(value)?;
    let digits = bare.bytes().all(|b| b.is_ascii_digit());
    let hide = |range: std::ops::Range<usize>| -> String {
        bare.chars()
            .enumerate()
            .map(|(i, c)| if range.contains(&i) { c } else { star })
            .collect()
    };
    match kind {
        "cpf" if digits && bare.len() == 11 => {
            Some(groups(&hide(3..9), &[3, 3, 3, 2], &[".", ".", "-"]))
        }
        "cnpj" if bare.len() == 14 => Some(groups(
            &hide(2..12),
            &[2, 3, 3, 4, 2],
            &[".", ".", "/", "-"],
        )),
        "card" if digits && (12..=19).contains(&bare.len()) => {
            Some(card(&hide(bare.len() - 4..bare.len())))
        }
        "phone" if digits && (8..=15).contains(&bare.len()) => Some(phone(value, star)),
        _ => None,
    }
}

/// The characters of `text` cut in groups of `sizes`, joined by `seps`.
fn groups(text: &str, sizes: &[usize], seps: &[&str]) -> String {
    let mut chars = text.chars();
    let mut out = String::with_capacity(text.len() + seps.len());
    for (i, size) in sizes.iter().enumerate() {
        if i > 0 {
            out.push_str(seps.get(i - 1).copied().unwrap_or_default());
        }
        out.extend(chars.by_ref().take(*size));
    }
    out
}

/// A masked card number in groups of four.
fn card(masked: &str) -> String {
    let chars: Vec<char> = masked.chars().collect();
    chars
        .chunks(4)
        .map(|g| g.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `value` with every digit but the last four masked, its formatting kept.
fn phone(value: &str, star: char) -> String {
    let total = value.chars().filter(char::is_ascii_digit).count();
    let mut seen = 0;
    value
        .chars()
        .map(|c| {
            if !c.is_ascii_digit() {
                return c;
            }
            seen += 1;
            if seen + 4 > total { c } else { star }
        })
        .collect()
}

/// Whether `digits` pass the Luhn check of card numbers.
fn luhn(digits: &str) -> bool {
    let sum: u32 = digits
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let d = u32::from(b - b'0');
            if i % 2 == 1 {
                if d * 2 > 9 { d * 2 - 9 } else { d * 2 }
            } else {
                d
            }
        })
        .sum();
    sum.is_multiple_of(10)
}
