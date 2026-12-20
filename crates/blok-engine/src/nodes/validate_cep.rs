//! `validate/cep@1`: whether a text is a Brazilian postal code (CEP) in form: 8 digits, with or
//! without the hyphen (`01310-100`, `01310100`, also the old `01.310-100`), and its normal form
//! `00000-000`. It checks the form only; finding the address is the brasilapi connector's job.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};

pub const ID: &str = "validate/cep@1";

/// Input `{cep}`; output `{valid, cep}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Checks a Brazilian CEP's form (8 digits, hyphen optional) and gives it as 00000-000.",
            "input": { "type": "object", "additionalProperties": false, "required": ["cep"],
                "properties": { "cep": { "type": "string" } } },
            "output": { "type": "object", "additionalProperties": false, "required": ["valid", "cep"],
                "properties": {
                    "valid": { "type": "boolean" },
                    "cep": { "type": "string", "description": "00000-000; empty when not valid." }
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
    Ok(match normal(text(input, "cep").trim()) {
        Some(cep) => json!({ "valid": true, "cep": cep }),
        None => json!({ "valid": false, "cep": "" }),
    })
}

/// `00000-000` from `00000000`, `00000-000` or `00.000-000`; `None` for anything else or zeros.
fn normal(cep: &str) -> Option<String> {
    let bare = match cep.len() {
        8 => cep.to_owned(),
        9 if cep.as_bytes()[5] == b'-' => cep.replacen('-', "", 1),
        10 if cep.as_bytes()[2] == b'.' && cep.as_bytes()[6] == b'-' => {
            cep.replacen('.', "", 1).replacen('-', "", 1)
        }
        _ => return None,
    };
    let ok = bare.len() == 8 && bare.bytes().all(|b| b.is_ascii_digit()) && bare != "00000000";
    ok.then(|| format!("{}-{}", &bare[..5], &bare[5..]))
}
