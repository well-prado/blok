//! Renders a workflow's `response` at the end of a run into the `$http` envelope the http
//! trigger answers with: its headers, and one `set-cookie` line per cookie.

use blok_domain::response::header_value_ok;
use blok_domain::{BlokError, HttpResponse, Lookup, Scope, render_string};
use serde_json::{Map, Value};

/// The answer's headers. A header or cookie whose template renders to nothing is left out;
/// errors name the header or cookie, never its value (a session token).
pub(crate) fn headers(
    response: &HttpResponse,
    scope: &Scope,
    wf_id: &str,
) -> Result<Map<String, Value>, BlokError> {
    let mut headers = Map::new();
    for (name, template) in &response.headers {
        if let Some(text) = rendered(template, scope, wf_id, name)? {
            if !header_value_ok(&text) {
                let msg = format!("Header \"{name}\" rendered a control character.");
                return Err(BlokError::invalid_output(msg, wf_id));
            }
            headers.insert(name.clone(), Value::String(text));
        }
    }
    let mut cookies = Vec::new();
    for (name, cookie) in &response.cookies {
        if let Some(value) = rendered(&cookie.value, scope, wf_id, name)? {
            let line = cookie
                .line(name, &value)
                .map_err(|msg| BlokError::invalid_output(msg, wf_id))?;
            cookies.push(Value::String(line));
        }
    }
    if !cookies.is_empty() {
        headers.insert("set-cookie".to_owned(), Value::Array(cookies));
    }
    Ok(headers)
}

/// `{ "$http": { headers, body } }`, which the http trigger unwraps.
pub(crate) fn envelope(headers: Map<String, Value>, body: Value) -> Value {
    let mut http = Map::new();
    http.insert("headers".to_owned(), Value::Object(headers));
    http.insert("body".to_owned(), body);
    let mut out = Map::new();
    out.insert("$http".to_owned(), Value::Object(http));
    Value::Object(out)
}

fn rendered(
    template: &str,
    scope: &Scope,
    wf_id: &str,
    name: &str,
) -> Result<Option<String>, BlokError> {
    Ok(match render_string(template, scope, wf_id)? {
        Lookup::Absent | Lookup::Present(Value::Null) => None,
        Lookup::Present(Value::String(text)) => Some(text),
        Lookup::Present(other @ (Value::Number(_) | Value::Bool(_))) => Some(other.to_string()),
        Lookup::Present(_) => {
            let msg = format!("\"{name}\" in \"response\" rendered an object or a list, not text.");
            return Err(BlokError::invalid_output(msg, wf_id));
        }
    })
}
