//! `otp/totp-setup@1`: a new TOTP secret (RFC 6238) for two-factor sign-in, in base32 as
//! authenticator apps read it, and its `otpauth://totp/...` URI to show as a QR code. The secret
//! is the user's, so it leaves in the output: store it encrypted (`crypto/encrypt@1`) and check
//! codes with `otp/totp-verify@1`.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, int, node, opt_text, text};
use crate::stdlib_tokens::{base32, escape, random};

pub const ID: &str = "otp/totp-setup@1";

/// Input `{account, issuer, algorithm?, digits?, period?, bytes?}`; output `{secret, uri}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Makes a TOTP secret (base32) and its otpauth:// URI for an authenticator app's QR code (2FA setup).",
            "input": { "type": "object", "additionalProperties": false, "required": ["account", "issuer"],
                "properties": {
                    "account": { "type": "string", "minLength": 1, "description": "Who signs in, shown in the app (an e-mail)." },
                    "issuer": { "type": "string", "minLength": 1, "description": "The app's name, shown in the authenticator." },
                    "algorithm": { "type": "string", "enum": ["SHA1", "SHA256", "SHA512"], "default": "SHA1" },
                    "digits": { "type": "integer", "enum": [6, 8], "default": 6 },
                    "period": { "type": "integer", "minimum": 15, "maximum": 300, "default": 30 },
                    "bytes": { "type": "integer", "minimum": 16, "maximum": 64, "default": 20 }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["secret", "uri"],
                "properties": {
                    "secret": { "type": "string", "description": "Base32, no padding: store it encrypted." },
                    "uri": { "type": "string", "description": "otpauth://totp/... for the QR code." }
                } },
            "errors": ["random_unavailable"],
            "errorMeanings": { "random_unavailable": "The system's random source failed; nothing was made." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let len = usize::try_from(int(input, "bytes", 20).clamp(16, 64)).unwrap_or(20);
    let secret = base32(&random(len, call)?);
    let issuer = text(input, "issuer");
    let uri = format!(
        "otpauth://totp/{}:{}?secret={secret}&issuer={}&algorithm={}&digits={}&period={}",
        escape(issuer),
        escape(text(input, "account")),
        escape(issuer),
        opt_text(input, "algorithm").unwrap_or("SHA1"),
        int(input, "digits", 6),
        int(input, "period", 30),
    );
    Ok(json!({ "secret": secret, "uri": uri }))
}
