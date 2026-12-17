//! Renders a workflow's `response` at the end of a run into the `$http` envelope the http
//! trigger answers with: its headers, one `set-cookie` line per cookie, the Inertia `page` and
//! the `redirect`.

use blok_domain::response::{header_value_ok, is_local_path};
use blok_domain::{BlokError, HttpResponse, Lookup, Scope, render_string};
use serde_json::{Map, Value};

/// The answer's headers. A header or cookie whose template renders to nothing is left out;
/// errors name the header or cookie, never its value (a session token).
fn headers(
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

/// The `$http` fields: `headers`, and `page` and `redirect` when the route has them.
pub(crate) fn answer(
    response: &HttpResponse,
    scope: &Scope,
    wf_id: &str,
) -> Result<Map<String, Value>, BlokError> {
    let mut http = Map::new();
    http.insert(
        "headers".to_owned(),
        Value::Object(headers(response, scope, wf_id)?),
    );
    if let Some(page) = &response.page {
        http.insert("page".to_owned(), Value::String(page.clone()));
        if !response.props.is_empty() {
            let props = serde_json::to_value(&response.props).unwrap_or(Value::Null);
            http.insert("props".to_owned(), props);
        }
    }
    for (key, map) in [("share", &response.share), ("flash", &response.flash)] {
        let values = values(map, scope, wf_id)?;
        if !values.is_empty() {
            http.insert(key.to_owned(), Value::Object(values));
        }
    }
    let to = match &response.redirect {
        Some(template) => rendered(template, scope, wf_id, "redirect")?,
        None => None,
    };
    if let Some(to) = to {
        if !is_local_path(&to) {
            let msg = "\"redirect\" rendered a URL off this site; it must be a path from the root (`/orders/7`).";
            return Err(BlokError::invalid_output(msg, wf_id));
        }
        http.insert("redirect".to_owned(), Value::String(to));
    }
    Ok(http)
}

/// The values of `share` or `flash`: any JSON a template renders, nothing for what renders to
/// nothing.
fn values(
    map: &std::collections::BTreeMap<String, String>,
    scope: &Scope,
    wf_id: &str,
) -> Result<Map<String, Value>, BlokError> {
    let mut out = Map::new();
    for (name, template) in map {
        if let Lookup::Present(value) = render_string(template, scope, wf_id)?
            && !value.is_null()
        {
            out.insert(name.clone(), value);
        }
    }
    Ok(out)
}

/// `{ "$http": { headers, page?, redirect?, body } }`, which the http trigger unwraps.
pub(crate) fn envelope(mut http: Map<String, Value>, body: Value) -> Value {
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
