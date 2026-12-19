//! `text/slug@1`: a text as a URL slug: lower case ASCII letters and digits joined by `-` (or
//! `separator`), accents folded (`Promoção de Natal!` gives `promocao-de-natal`), cut to
//! `maxLength` on a word boundary when it can. Letters with no ASCII form are dropped.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, int, node, opt_text, text};

pub const ID: &str = "text/slug@1";

/// Input `{text, separator?, maxLength?}`; output `{slug}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Turns a text into a URL slug (lower case, accents removed, words joined by -).",
            "input": { "type": "object", "additionalProperties": false, "required": ["text"],
                "properties": {
                    "text": { "type": "string" },
                    "separator": { "type": "string", "enum": ["-", "_", "."], "default": "-" },
                    "maxLength": { "type": "integer", "minimum": 1, "default": 80 }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["slug"],
                "properties": { "slug": { "type": "string" } } }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

#[allow(clippy::unnecessary_wraps)] // a standard node's function has this signature (stdlib::Run)
fn run(input: &Value, _call: &Call<'_>) -> Result<Value, BlokError> {
    let sep = opt_text(input, "separator").unwrap_or("-");
    let max = usize::try_from(int(input, "maxLength", 80))
        .unwrap_or(80)
        .max(1);
    Ok(json!({ "slug": slug(text(input, "text"), sep, max) }))
}

fn slug(text: &str, sep: &str, max: usize) -> String {
    let mut words: Vec<String> = vec![String::new()];
    for c in text.chars().flat_map(char::to_lowercase) {
        if let Some(ascii) = fold(c) {
            if let Some(word) = words.last_mut() {
                word.push_str(ascii);
            }
        } else if c.is_ascii_alphanumeric() {
            if let Some(word) = words.last_mut() {
                word.push(c);
            }
        } else if !c.is_alphanumeric() && words.last().is_some_and(|w| !w.is_empty()) {
            words.push(String::new());
        }
    }
    let mut out = String::new();
    for word in words.iter().filter(|w| !w.is_empty()) {
        let extra = if out.is_empty() { 0 } else { sep.len() };
        if out.len() + extra + word.len() > max {
            if out.is_empty() {
                out = word.chars().take(max).collect();
            }
            break;
        }
        if !out.is_empty() {
            out.push_str(sep);
        }
        out.push_str(word);
    }
    out
}

/// The ASCII form of a lower case Latin letter with a mark.
fn fold(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'ç' | 'ć' | 'č' | 'ĉ' => "c",
        'ď' | 'đ' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => "e",
        'ğ' => "g",
        'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ı' => "i",
        'ł' | 'ľ' => "l",
        'ñ' | 'ń' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => "o",
        'ř' => "r",
        'ś' | 'š' | 'ş' | 'ș' => "s",
        'ť' | 'ț' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' | 'ų' => "u",
        'ý' | 'ÿ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        'ß' => "ss",
        'æ' => "ae",
        'œ' => "oe",
        'þ' => "th",
        _ => return None,
    })
}
