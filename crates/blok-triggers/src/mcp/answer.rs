//! What a tool call answers: the run's result, the run still under way, or why there is none.

use blok_domain::{BlokError, CODE_LEASE_LOST, CODE_WORKFLOW_SUSPENDED};
use blok_engine::{CODE_RUN_KEY_BUSY, CODE_RUN_RETRYING};
use serde_json::{Value, json};

/// What a run answered, as the agent reads it, and whether it is a refusal: the JSON of its
/// result, or the text the workflow wrote (`$http.rawText`). A `response`, or a result of its own,
/// may give a status (`$http.status`), and one of 400 or more is an error, as it is over HTTP.
fn said(output: &Value) -> (String, bool) {
    let Some(http) = output.get("$http").filter(|http| http.is_object()) else {
        return (output.to_string(), false);
    };
    let refused = http["status"].as_u64().is_some_and(|status| status >= 400);
    let text = match &http["rawText"] {
        Value::String(text) => text.clone(),
        _ => http["body"].to_string(),
    };
    (text, refused)
}

/// A tool call's answer: the output, the run still under way (an http route's 202), or the error.
pub(super) fn tool_result(
    id: &Value,
    outcome: Result<Value, BlokError>,
    run_id: Option<&str>,
) -> Value {
    let (text, is_error) = match outcome {
        Ok(output) => said(&output),
        Err(err) => pending(&err, run_id).map_or_else(
            || (public_error(&err).to_string(), true),
            |run| (run.to_string(), false),
        ),
    };
    content(id, &text, is_error)
}

/// Arguments the tool's schema refused: a tool error, which the agent reads and corrects.
pub(super) fn invalid_arguments(id: &Value, why: &Value) -> Value {
    content(id, &why.to_string(), true)
}

fn content(id: &Value, text: &str, is_error: bool) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "content": [{ "type": "text", "text": text }],
            "isError": is_error,
        }
    })
}

/// A run that goes on (waiting, released for a retry, or held by another call of the same
/// arguments): the caller gets its id, never an error it would answer with a second run.
fn pending(err: &BlokError, run_id: Option<&str>) -> Option<Value> {
    let status = match err.code.as_str() {
        CODE_WORKFLOW_SUSPENDED => "suspended",
        CODE_RUN_RETRYING => "retrying",
        CODE_LEASE_LOST | CODE_RUN_KEY_BUSY => "running",
        _ => return None,
    };
    let details = err.extra.as_ref().and_then(|ex| ex.details.as_ref());
    let run = details
        .and_then(|d| d.get("runId"))
        .cloned()
        .or_else(|| run_id.map(Value::from))
        .unwrap_or(Value::Null);
    let mut out = json!({ "status": status, "runId": run });
    if let Some(at) = details.and_then(|d| d.get("wakeupAtMs")) {
        out["wakeupAtMs"] = at.clone();
    }
    Some(out)
}

fn public_error(err: &BlokError) -> Value {
    let message = if err.category == blok_domain::ErrorCategory::Internal {
        "Internal server error."
    } else {
        err.message.as_str()
    };
    json!({ "error": err.code, "message": message })
}
