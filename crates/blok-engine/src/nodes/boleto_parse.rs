//! `br/boleto-parse@1`: reads a Brazilian boleto from its typed line (linha digitável) or its bar
//! code, either way: a bank boleto (47-digit line, FEBRABAN "cobrança") or a utility/tax
//! "convênio" (arrecadação, 48 digits starting with 8). Checks every check digit (mod 10 and mod
//! 11), and gives both forms, the amount in cents and the due date from the "fator de
//! vencimento", which counts days from 1997-10-07 and restarted at 1000 on 2025-02-22: the
//! cycle picked is the one whose date falls 3000 days before to 6000 days after `today`.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use chrono::{DateTime, Days, NaiveDate};
use chrono_tz::America::Sao_Paulo;
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, date, node, text};

pub const ID: &str = "br/boleto-parse@1";

/// Input `{code, today?}`; output `{kind, barcode, line, formatted, amountCents, dueDate, bank,
/// segment}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Reads a boleto's typed line or bar code (bank or convênio), checks its digits and gives both forms, amount and due date.",
            "input": { "type": "object", "additionalProperties": false, "required": ["code"],
                "properties": {
                    "code": { "type": "string", "description": "Typed line (47 or 48 digits) or bar code (44), punctuation and spaces allowed." },
                    "today": { "type": "string", "description": "The date the due date's cycle is read from (YYYY-MM-DD); today in Brasília when absent." }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["kind", "barcode", "line", "formatted", "amountCents", "dueDate", "bank", "segment"],
                "properties": {
                    "kind": { "type": "string", "enum": ["bank", "collection"], "description": "bank (cobrança) or collection (convênio / arrecadação)." },
                    "barcode": { "type": "string", "description": "The 44 digits of the bar code." },
                    "line": { "type": "string", "description": "The typed line's digits (47 or 48)." },
                    "formatted": { "type": "string", "description": "The typed line as printed." },
                    "amountCents": { "type": ["integer", "null"], "description": "Null when the boleto states no amount, or a convênio's value is a reference (identifier 7 or 9)." },
                    "dueDate": { "type": ["string", "null"], "description": "YYYY-MM-DD of a bank boleto; null when its factor is 0000 and for convênios." },
                    "bank": { "type": ["string", "null"], "description": "A bank boleto's three-digit bank code." },
                    "segment": { "type": ["string", "null"], "description": "A convênio's segment digit (1 prefeituras, 2 saneamento, 3 energia e gás, 4 telecom, 5 órgãos governamentais, 6 carnês, 7 multas de trânsito, 9 uso exclusivo do banco)." }
                } },
            "errors": ["invalid_boleto", "invalid_date"],
            "errorMeanings": {
                "invalid_boleto": "code has not the digits of a boleto, or a check digit does not match.",
                "invalid_date": "today is not a date."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let today = if input.get("today").is_some() {
        date(input, "today", Sao_Paulo, call)?
    } else {
        i64::try_from(call.now_ms)
            .ok()
            .and_then(DateTime::from_timestamp_millis)
            .unwrap_or_default()
    }
    .with_timezone(&Sao_Paulo)
    .date_naive();
    let raw = text(input, "code");
    let digits: String = raw
        .chars()
        .filter(|c| !matches!(c, '.' | '-' | ' '))
        .collect();
    let bad = |why: &str| call.fail("invalid_boleto", why);
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad(
            "A boleto has digits only (dots, hyphens and spaces aside).",
        ));
    }
    let parsed = match (digits.len(), digits.starts_with('8')) {
        (44, true) => collection(&digits, None),
        (48, true) => line_to_collection(&digits).and_then(|b| collection(&b, Some(&digits))),
        (44, false) => bank(&digits, None, today),
        (47, false) => line_to_bank(&digits).and_then(|b| bank(&b, Some(&digits), today)),
        _ => Err(
            "A boleto has 44 digits (bar code), 47 (bank line) or 48 (convênio line, starting with 8).",
        ),
    };
    parsed.map_err(bad)
}

/// A bank boleto's fields from its bar code (`line`, when given, already checked against it).
fn bank(code: &str, line: Option<&str>, today: NaiveDate) -> Result<Value, &'static str> {
    let general = format!("{}{}", &code[..4], &code[5..]);
    if mod11_bank(&general) != digit(code, 4) {
        return Err("The bar code's general check digit does not match.");
    }
    let line = line.map_or_else(|| bank_line(code), str::to_owned);
    let factor = code[5..9].parse::<u64>().unwrap_or_default();
    let amount = code[9..19].parse::<u64>().unwrap_or_default();
    let formatted = format!(
        "{}.{} {}.{} {}.{} {} {}",
        &line[..5],
        &line[5..10],
        &line[10..15],
        &line[15..21],
        &line[21..26],
        &line[26..32],
        &line[32..33],
        &line[33..]
    );
    Ok(json!({
        "kind": "bank", "barcode": code, "line": line, "formatted": formatted,
        "amountCents": (amount > 0).then_some(amount),
        "dueDate": due_date(factor, today), "bank": &code[..3], "segment": null
    }))
}

/// The date of a "fator de vencimento" in the cycle that falls near `today` (`None` for 0).
fn due_date(factor: u64, today: NaiveDate) -> Option<String> {
    let base = NaiveDate::from_ymd_opt(1997, 10, 7)?;
    if factor == 0 {
        return None;
    }
    let earliest = today.checked_sub_days(Days::new(3000))?;
    let mut due = base.checked_add_days(Days::new(factor))?;
    while due < earliest {
        due = due.checked_add_days(Days::new(9000))?;
    }
    Some(due.format("%Y-%m-%d").to_string())
}

/// The bar code of a bank line, its three field check digits checked.
fn line_to_bank(line: &str) -> Result<String, &'static str> {
    let fields = [(0, 9), (10, 20), (21, 31)];
    for (start, end) in fields {
        if mod10(&line[start..end]) != digit(line, end) {
            return Err("A check digit of the typed line does not match.");
        }
    }
    Ok(format!(
        "{}{}{}{}{}{}",
        &line[..4],
        &line[32..33],
        &line[33..47],
        &line[4..9],
        &line[10..20],
        &line[21..31]
    ))
}

/// The typed line of a bank bar code.
fn bank_line(code: &str) -> String {
    let free = &code[19..];
    let f1 = format!("{}{}", &code[..4], &free[..5]);
    let (f2, f3) = (&free[5..15], &free[15..]);
    format!(
        "{f1}{}{f2}{}{f3}{}{}{}",
        mod10(&f1),
        mod10(f2),
        mod10(f3),
        &code[4..5],
        &code[5..19]
    )
}

/// A convênio's fields from its bar code (`line`, when given, already checked against it).
fn collection(code: &str, line: Option<&str>) -> Result<Value, &'static str> {
    let check = checker(code)?;
    if check(&format!("{}{}", &code[..3], &code[4..])) != digit(code, 3) {
        return Err("The bar code's general check digit does not match.");
    }
    let line = line.map_or_else(
        || {
            (0..4)
                .map(|i| block(&code[i * 11..i * 11 + 11], check))
                .collect()
        },
        str::to_owned,
    );
    let formatted: Vec<String> = (0..4)
        .map(|i| {
            format!(
                "{}-{}",
                &line[i * 12..i * 12 + 11],
                &line[i * 12 + 11..i * 12 + 12]
            )
        })
        .collect();
    let amount = code[4..15].parse::<u64>().unwrap_or_default();
    let real = matches!(code.as_bytes()[2], b'6' | b'8');
    Ok(json!({
        "kind": "collection", "barcode": code, "line": line, "formatted": formatted.join(" "),
        "amountCents": real.then_some(amount), "dueDate": null, "bank": null,
        "segment": &code[1..2]
    }))
}

type Check = fn(&str) -> u32;

/// The check-digit rule a convênio's value identifier (third digit) names.
fn checker(code: &str) -> Result<Check, &'static str> {
    match code.as_bytes().get(2) {
        Some(b'6' | b'7') => Ok(mod10),
        Some(b'8' | b'9') => Ok(mod11_collection),
        _ => Err("A convênio's third digit (value identifier) is 6, 7, 8 or 9."),
    }
}

/// The bar code of a convênio line, the check digit of each of its four blocks checked.
fn line_to_collection(line: &str) -> Result<String, &'static str> {
    let check = checker(line)?;
    let mut code = String::with_capacity(44);
    for i in 0..4 {
        let part = &line[i * 12..i * 12 + 11];
        if check(part) != digit(line, i * 12 + 11) {
            return Err("A check digit of the typed line does not match.");
        }
        code.push_str(part);
    }
    Ok(code)
}

fn block(part: &str, check: Check) -> String {
    format!("{part}{}", check(part))
}

fn digit(text: &str, at: usize) -> u32 {
    text.as_bytes()
        .get(at)
        .map_or(u32::MAX, |b| u32::from(b.wrapping_sub(b'0')))
}

/// Weighted digits from the right, weights 2 to 9 again and again.
fn mod11_sum(digits: &str) -> u32 {
    digits
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| u32::from(b - b'0') * (2 + u32::try_from(i % 8).unwrap_or_default()))
        .sum()
}

/// A bank bar code's general digit: 11 - sum mod 11, and 1 instead of 0, 10 or 11.
fn mod11_bank(digits: &str) -> u32 {
    match 11 - mod11_sum(digits) % 11 {
        0 | 10 | 11 => 1,
        dv => dv,
    }
}

/// A convênio's mod 11 digit: 0 when the rest is 0 or 1, else 11 - rest.
fn mod11_collection(digits: &str) -> u32 {
    match mod11_sum(digits) % 11 {
        0 | 1 => 0,
        rest => 11 - rest,
    }
}

/// Mod 10: weights 2, 1, 2, ... from the right, a two-digit product's digits added.
fn mod10(digits: &str) -> u32 {
    let sum: u32 = digits
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let v = u32::from(b - b'0') * if i % 2 == 0 { 2 } else { 1 };
            if v > 9 { v - 9 } else { v }
        })
        .sum();
    (10 - sum % 10) % 10
}
