//! `br/pix-payload@1`: the Pix BR Code ("Pix copia e cola", the text of the QR code), as the
//! Banco Central's "Manual de Padrões para Iniciação do Pix" lays it out on EMV MPM: static
//! (`key`, an optional `description` and `txid`) or dynamic (`url` of the payload the PSP
//! serves), with an optional amount, merchant name (25) and city (15) with accents removed, and
//! the CRC16-CCITT (init 0xFFFF, polynomial 0x1021) in field 63.

use std::fmt::Write as _;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text, text};

pub const ID: &str = "br/pix-payload@1";

/// Input `{key | url, name, city, amountCents?, txid?, description?, singleUse?}`; output
/// `{payload, crc}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Builds the Pix BR Code (copia e cola) of a static key or a dynamic payload URL, with its CRC16.",
            "input": { "type": "object", "additionalProperties": false, "required": ["name", "city"],
                "properties": {
                    "key": { "type": "string", "description": "Static Pix: the receiver's key (CPF, CNPJ, e-mail, +55 phone or random key)." },
                    "url": { "type": "string", "description": "Dynamic Pix: the payload location the PSP gave (with or without https://)." },
                    "name": { "type": "string", "description": "Receiver's name; accents removed, cut to 25 characters." },
                    "city": { "type": "string", "description": "Receiver's city; accents removed, cut to 15 characters." },
                    "amountCents": { "type": "integer", "minimum": 1, "maximum": 999_999_999_999_i64 },
                    "txid": { "type": "string", "description": "Static Pix only: up to 25 letters and digits; *** when absent." },
                    "description": { "type": "string", "description": "Static Pix only: a message shown to the payer." },
                    "singleUse": { "type": "boolean", "default": false, "description": "Marks the code as not reusable (field 01 = 12)." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["payload", "crc"],
                "properties": {
                    "payload": { "type": "string", "description": "The BR Code text, to copy or render as a QR code." },
                    "crc": { "type": "string", "description": "Its CRC16 in four upper case hex digits (the payload's end)." }
                } },
            "errors": ["invalid_key", "invalid_input"],
            "errorMeanings": {
                "invalid_key": "key is not a valid Pix key.",
                "invalid_input": "Neither or both of key and url, a txid or description with url, a txid that is not 1-25 letters and digits, an empty name or city, or a field too long for the code."
            }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let bad = |why: &str| call.fail("invalid_input", why);
    let account = account(input, call)?;
    let name = ascii(text(input, "name"), 25);
    let city = ascii(text(input, "city"), 15);
    if name.is_empty() || city.is_empty() {
        return Err(bad("name and city need at least one letter or digit."));
    }
    let txid = opt_text(input, "txid").unwrap_or("***");
    let txid_ok = txid == "***"
        || (!txid.is_empty()
            && txid.len() <= 25
            && txid.chars().all(|c| c.is_ascii_alphanumeric()));
    if !txid_ok {
        return Err(bad("txid takes 1 to 25 letters and digits."));
    }
    let mut out = field("00", "01");
    if input.get("singleUse").and_then(Value::as_bool) == Some(true) {
        out.push_str(&field("01", "12"));
    }
    out.push_str(&field("26", &account));
    out.push_str(&field("52", "0000"));
    out.push_str(&field("53", "986"));
    if let Some(cents) = input.get("amountCents").and_then(Value::as_i64) {
        out.push_str(&field("54", &format!("{}.{:02}", cents / 100, cents % 100)));
    }
    out.push_str(&field("58", "BR"));
    out.push_str(&field("59", &name));
    out.push_str(&field("60", &city));
    out.push_str(&field("62", &field("05", txid)));
    out.push_str("6304");
    let crc = format!("{:04X}", crc16(out.as_bytes()));
    out.push_str(&crc);
    Ok(json!({ "payload": out, "crc": crc }))
}

/// Field 26, the merchant account information: GUI, then key and description, or the URL.
fn account(input: &Value, call: &Call<'_>) -> Result<String, BlokError> {
    let bad = |why: &str| call.fail("invalid_input", why);
    let mut out = field("00", "br.gov.bcb.pix");
    match (opt_text(input, "key"), opt_text(input, "url")) {
        (Some(key), None) => {
            let (_, key) = super::pix_key::classify(key);
            let key = key.ok_or_else(|| call.fail("invalid_key", "key is not a valid Pix key."))?;
            out.push_str(&field("01", &key));
            let description = ascii(opt_text(input, "description").unwrap_or_default(), 99);
            if !description.is_empty() {
                out.push_str(&field("02", &description));
            }
        }
        (None, Some(url)) => {
            if input.get("txid").is_some() || input.get("description").is_some() {
                return Err(bad(
                    "A dynamic Pix takes its txid and description from its payload.",
                ));
            }
            let url = url.trim();
            let url = url.strip_prefix("https://").unwrap_or(url);
            if url.is_empty() || url.len() > 77 || url.chars().any(|c| !c.is_ascii_graphic()) {
                return Err(bad("url must be 1 to 77 visible ASCII characters."));
            }
            out.push_str(&field("25", url));
        }
        _ => return Err(bad("Give key (static Pix) or url (dynamic Pix), not both.")),
    }
    if out.len() > 99 {
        return Err(bad(
            "key, description and url together are too long for field 26 (99).",
        ));
    }
    Ok(out)
}

/// An EMV field: id, length in two digits, value (callers keep values under 100 bytes).
fn field(id: &str, value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 4);
    let _ = write!(out, "{id}{:02}{value}", value.len());
    out
}

/// `text` in printable ASCII (accents removed, other letters dropped), trimmed, cut to `max`.
fn ascii(text: &str, max: usize) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_graphic() || c == ' ' {
            out.push(c);
        } else if let Some(folded) = c.to_lowercase().next().and_then(crate::stdlib_text::fold) {
            if c.is_uppercase() {
                out.push_str(&folded.to_ascii_uppercase());
            } else {
                out.push_str(folded);
            }
        }
    }
    out.trim()
        .chars()
        .take(max)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// CRC16-CCITT (init 0xFFFF, polynomial 0x1021, no reflection, no final xor).
fn crc16(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for byte in bytes {
        crc ^= u16::from(*byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x1021
            };
        }
    }
    crc
}
