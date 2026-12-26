//! Opens a step's `sealed` connection fields (ADR 0068) right before its node is called.

use std::collections::BTreeMap;

use blok_domain::{BlokError, ErrorCategory, Lookup, Scope, Sealed, Step, render_json};
use serde_json::{Value, json};

use crate::context::ResolvedConnections;
use crate::nodes::decrypt;
use crate::ports::{SecretReader, SecretStore};
use crate::stdlib::Call;

/// A step's `sealed` entry with its templates rendered: still encrypted.
#[derive(Debug, Clone)]
pub struct SealedFields {
    from: Sealed,
    text: Value,
    aad: Value,
}

/// The step's `sealed`, rendered with what the run knows.
pub(crate) fn render(
    step: &Step,
    scope: &Scope,
    wf_id: &str,
) -> Result<BTreeMap<String, SealedFields>, BlokError> {
    let read = |template: &str| -> Result<Value, BlokError> {
        match render_json(&json!(template), scope, wf_id)? {
            Lookup::Present(value) => Ok(value),
            Lookup::Absent => Ok(Value::Null),
        }
    };
    let entry = |(handle, from): (&String, &Sealed)| {
        let fields = SealedFields {
            from: from.clone(),
            text: read(&from.value)?,
            aad: from.aad.as_deref().map_or(Ok(json!("")), read)?,
        };
        Ok((handle.clone(), fields))
    };
    step.sealed.iter().map(entry).collect()
}

impl SealedFields {
    /// The connection's fields, for `handle` of `node`. No error holds any of the text.
    pub(crate) async fn open(
        &self,
        handle: &str,
        node: &str,
        secrets: &dyn SecretStore,
        reader: &SecretReader,
    ) -> Result<BTreeMap<String, String>, BlokError> {
        let fail = |code: &str, why: String| {
            let message = format!("Sealed connection \"{handle}\" {why}");
            BlokError::new(code, message, node, ErrorCategory::Configuration)
        };
        let text = filled(&self.text).ok_or_else(|| {
            let why = format!("has no value: {} read nothing.", self.from.value);
            fail("missing_connection", why)
        })?;
        let aad = match &self.aad {
            Value::String(aad) => aad.clone(),
            Value::Number(id) => id.to_string(),
            _ => {
                let why = "has an \"aad\" that is not a text.".to_owned();
                return Err(fail("sealed_connection_invalid", why));
            }
        };
        let name = &self.from.key;
        let key = secrets.resolve_for_step(name, reader).await?.ok_or_else(|| {
            let why = format!(
                "needs the key in connection \"{name}\", which was not found. Run: blokctl connection add secret --name {name}"
            );
            fail("missing_connection", why)
        })?;
        let connections = ResolvedConnections::from([("key".to_owned(), key)]);
        let call = Call {
            contract: &decrypt::contract(),
            connections: &connections,
            now_ms: 0,
        };
        let plain = decrypt::open(text, &aad, &call).map_err(|err| {
            let why = format!("could not be opened with \"{name}\": {}", err.message);
            fail("sealed_connection_invalid", why)
        })?;
        self.fields(plain).ok_or_else(|| {
            let why = "opened to something else than a JSON object of texts; give it a \"field\" when it is one value.";
            fail("sealed_connection_invalid", why.to_owned())
        })
    }

    fn fields(&self, plain: String) -> Option<BTreeMap<String, String>> {
        match &self.from.field {
            Some(field) => Some(BTreeMap::from([(field.clone(), plain)])),
            None => serde_json::from_str(&plain).ok(),
        }
    }
}

fn filled(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}
