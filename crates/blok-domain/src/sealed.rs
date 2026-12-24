//! A step's `sealed` (ADR 0068): fields of a node's connection that live in a row, one per
//! customer, encrypted by `crypto/encrypt@1`. The host opens them at the call, so the run and its
//! journal only ever hold the encrypted text.

use serde::{Deserialize, Serialize};

/// Where a connection handle's fields come from, when a row holds them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Sealed {
    /// A `${}` template of the encrypted text (`crypto/encrypt@1`'s `ciphertext`).
    pub value: String,
    /// The managed connection that holds the key, as `crypto/decrypt@1` takes it.
    pub key: String,
    /// The field the opened text is. Without it the text is a JSON object of fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// The `aad` the text was encrypted with, a template (the customer's id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aad: Option<String>,
}

impl Sealed {
    /// What is wrong with the declaration itself, for a handle of `provider`.
    pub(crate) fn problem(&self, provider: &str) -> Option<&'static str> {
        if provider == "sql" {
            return Some(
                "is a database, which only a managed connection can name; use \"connect\"",
            );
        }
        if !self.value.contains("${") {
            return Some(
                "has a \"value\" that reads nothing: name the row's encrypted text, as \"${row.rows.0.token}\"",
            );
        }
        if self.key.trim().is_empty() || self.key.contains("${") {
            return Some("needs a \"key\": the name of the connection that holds the key");
        }
        if self.field.as_deref().is_some_and(|f| f.trim().is_empty()) {
            return Some("has an empty \"field\"");
        }
        None
    }
}
