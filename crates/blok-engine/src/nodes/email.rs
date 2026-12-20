//! `validate/email@1`: whether a text is an e-mail address worth sending to, and its normal form
//! (trimmed, lower case) to store and compare: sign-up, checkout, invites. Answers `{valid}`
//! with a `reason` instead of failing, so the workflow picks the error its form shows. It checks
//! the form only: whether the mailbox exists is for a confirmation e-mail.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, text};

pub const ID: &str = "validate/email@1";

/// Input `{email}`; output `{valid, email, domain, reason?}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Checks an e-mail address's form and gives its normal form (trimmed, lower case) and domain.",
            "input": { "type": "object", "additionalProperties": false, "required": ["email"],
                "properties": { "email": { "type": "string" } } },
            "output": { "type": "object", "additionalProperties": false, "required": ["valid", "email", "domain"],
                "properties": {
                    "valid": { "type": "boolean" },
                    "email": { "type": "string", "description": "Trimmed and lower case; empty when not valid." },
                    "domain": { "type": "string" },
                    "reason": { "type": "string", "enum": ["empty", "no_at", "local_part", "domain", "too_long"] }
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
    let email = text(input, "email").trim().to_lowercase();
    Ok(match check(&email) {
        Ok(domain) => json!({ "valid": true, "email": email, "domain": domain }),
        Err(reason) => json!({ "valid": false, "email": "", "domain": "", "reason": reason }),
    })
}

pub(crate) fn check(email: &str) -> Result<&str, &'static str> {
    if email.is_empty() {
        return Err("empty");
    }
    if email.len() > 254 {
        return Err("too_long");
    }
    let (local, domain) = email.rsplit_once('@').ok_or("no_at")?;
    let local_char = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+/=?^_`{|}~.-".contains(c);
    if local.is_empty()
        || local.len() > 64
        || !local.chars().all(local_char)
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
    {
        return Err("local_part");
    }
    let labels: Vec<&str> = domain.split('.').collect();
    let label_ok = |l: &&str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    let tld_ok = labels
        .last()
        .is_some_and(|t| t.len() >= 2 && t.chars().all(|c| c.is_ascii_alphabetic()));
    if labels.len() < 2 || !labels.iter().all(label_ok) || !tld_ok {
        return Err("domain");
    }
    Ok(domain)
}
