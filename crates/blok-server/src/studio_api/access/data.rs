//! The answers without the data of a run, for who may see the app and not what goes through it.

use axum::body::Body;
use axum::http::{Response, header};
use serde_json::{Value, json};

/// The largest answer that is read back to take its data out; a page of runs is far smaller.
const MOST: usize = 64 << 20;

/// Takes out what steps, queues and signals carried: every kept value and payload, and the text of
/// each error, which may repeat one. Codes, times, tags and the workflow stay.
pub(crate) fn without_data(value: &mut Value) {
    match value {
        Value::Object(map) => {
            if map.get("kept") == Some(&Value::Bool(true)) {
                *value = json!({ "kept": true, "hidden": true });
                return;
            }
            for (key, inner) in map {
                match (key.as_str(), &mut *inner) {
                    ("payload", Value::Null) | ("workflow" | "definition", _) => {}
                    ("payload", _) => *inner = json!({ "kept": true, "hidden": true }),
                    // As the routes before v1 answer them, with no word of whether they were kept.
                    ("input" | "output" | "result", bare) if bare.get("kept").is_none() => {
                        if !bare.is_null() {
                            *inner = json!({ "kept": true, "hidden": true });
                        }
                    }
                    ("message", Value::String(_)) => *inner = Value::Null,
                    ("error" | "lastError", Value::String(text)) => cut_to_code(text),
                    _ => without_data(inner),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(without_data),
        _ => {}
    }
}

/// `card_refused: the card 4242..` is told as `card_refused`; a text with no code, not at all.
fn cut_to_code(text: &mut String) {
    let code = text.split(':').next().unwrap_or_default().trim();
    let is_code = !code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    *text = if is_code { code } else { "failed" }.to_owned();
}

/// A JSON answer without the data. `None` when it cannot be read back.
pub(crate) async fn hidden(answer: Response<Body>) -> Option<Response<Body>> {
    let (mut head, body) = answer.into_parts();
    let bytes = axum::body::to_bytes(body, MOST).await.ok()?;
    let mut value: Value = serde_json::from_slice(&bytes).ok()?;
    without_data(&mut value);
    head.headers.remove(header::CONTENT_LENGTH);
    Some(Response::from_parts(head, Body::from(value.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_that_went_through_a_step_is_left() {
        let mut run = json!({
            "run": { "id": "run_1", "status": "failed", "error": "refused: card 4242",
                "input": { "kept": true, "value": { "card": "4242" } },
                "output": { "kept": false }, "tags": { "order": "9" } },
            "workflow": { "steps": [{ "error": "a: b", "inputs": { "payload": 1 } }] },
            "steps": [{ "path": "pay", "state": "failed", "error": "refused",
                "message": "card 4242 refused", "output": { "kept": false, "why": "too_large" } }],
            "resumed": { "output": { "card": "4242" } },
            "dead": [{ "payload": { "card": "4242" },
                "error": { "code": "refused", "message": "4242" } }, { "error": "The card 4242" }],
        });
        without_data(&mut run);
        assert!(!run.to_string().contains("4242"), "{run}");
        assert_eq!(run["run"]["error"], "refused");
        assert_eq!(run["run"]["input"], json!({ "kept": true, "hidden": true }));
        assert_eq!(run["run"]["output"], json!({ "kept": false }));
        assert_eq!(run["run"]["tags"]["order"], "9");
        assert_eq!(run["steps"][0]["output"]["why"], "too_large");
        assert_eq!(run["dead"][0]["error"]["code"], "refused");
        assert_eq!(run["dead"][1]["error"], "failed");
        assert_eq!(run["workflow"]["steps"][0]["inputs"]["payload"], 1);
    }
}
