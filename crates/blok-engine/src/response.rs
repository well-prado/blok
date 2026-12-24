//! Renders a workflow's `response` at the end of a run into the `$http` envelope the http
//! trigger answers with: its headers, one `set-cookie` line per cookie, the Inertia `page` and
//! the `redirect`.

use blok_domain::response::{Cookie, MaxAge, header_value_ok, is_local_path, is_location};
use blok_domain::{BlokError, HttpResponse, Lookup, Scope, render_json, render_string};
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
                .line(name, &value, max_age(cookie, scope, wf_id, name)?)
                .map_err(|msg| BlokError::invalid_output(msg, wf_id))?;
            cookies.push(Value::String(line));
        }
    }
    if !cookies.is_empty() {
        headers.insert("set-cookie".to_owned(), Value::Array(cookies));
    }
    Ok(headers)
}

/// The cookie's `Max-Age`; an error names the cookie.
fn max_age(
    cookie: &Cookie,
    scope: &Scope,
    wf_id: &str,
    name: &str,
) -> Result<Option<i64>, BlokError> {
    let template = match &cookie.max_age {
        None => return Ok(None),
        Some(MaxAge::Seconds(age)) => return Ok(Some(*age)),
        Some(MaxAge::From(template)) => template,
    };
    let Some(text) = rendered(template, scope, wf_id, name)? else {
        return Ok(None);
    };
    text.parse::<i64>().map(Some).map_err(|_| {
        let msg = format!("Cookie \"{name}\" got a maxAge that is not whole seconds.");
        BlokError::invalid_output(msg, wf_id)
    })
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
    let share = present(response.share.iter(), |text| {
        render_string(text, scope, wf_id)
    })?;
    let flash = present(response.flash.iter(), |value| {
        render_json(value, scope, wf_id)
    })?;
    for (key, values) in [("share", share), ("flash", flash)] {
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
            // Most often the target comes from the request (`?next=`): an off-site value is the
            // caller's, so it answers 400 `invalid_input`, not a server fault (an open redirect
            // is refused either way).
            let msg = "\"redirect\" rendered a URL off this site; it must be a path from the root (`/orders/7`).";
            return Err(BlokError::invalid_input(msg, wf_id));
        }
        http.insert("redirect".to_owned(), Value::String(to));
    }
    if let Some(encrypt) = response.encrypt_history {
        http.insert("encryptHistory".to_owned(), Value::Bool(encrypt));
    }
    if response.clear_history {
        http.insert("clearHistory".to_owned(), Value::Bool(true));
    }
    if let Some(status) = status(response, scope, wf_id)? {
        http.insert("status".to_owned(), Value::from(status));
    }
    if let Some(wait) = &response.wait
        && blok_domain::eval_condition(wait, scope, wf_id)?
    {
        http.insert("wait".to_owned(), Value::Bool(true));
    }
    let location = match &response.location {
        Some(template) => rendered(template, scope, wf_id, "location")?,
        None => None,
    };
    if let Some(to) = location {
        if !is_location(&to) {
            let msg = "\"location\" rendered no URL a browser can load; it must be an https:// or http:// URL, or a path from the root.";
            return Err(BlokError::invalid_output(msg, wf_id));
        }
        http.insert("location".to_owned(), Value::String(to));
    }
    Ok(http)
}

/// The status `"status"` rendered, when it rendered one.
fn status(response: &HttpResponse, scope: &Scope, wf_id: &str) -> Result<Option<u16>, BlokError> {
    let Some(template) = &response.status else {
        return Ok(None);
    };
    let Some(text) = rendered(template, scope, wf_id, "status")? else {
        return Ok(None);
    };
    let status = text.parse::<u16>().ok();
    if let Some(status) = status.filter(|s| (200..=599).contains(s)) {
        return Ok(Some(status));
    }
    let msg = format!("\"status\" rendered \"{text}\", which is no status from 200 to 599.");
    Err(BlokError::invalid_output(msg, wf_id))
}

/// The values of `share` or `flash`: any JSON a template renders, nothing for what renders to
/// nothing.
fn present<'a, T: 'a>(
    map: impl Iterator<Item = (&'a String, &'a T)>,
    render: impl Fn(&T) -> Result<Lookup, BlokError>,
) -> Result<Map<String, Value>, BlokError> {
    let mut out = Map::new();
    for (name, template) in map {
        if let Lookup::Present(value) = render(template)?
            && !value.is_null()
        {
            out.insert(name.clone(), value);
        }
    }
    Ok(out)
}

/// `{ "$http": { headers, page?, redirect?, body } }`, which the http trigger unwraps. A result
/// that already is such an answer (a node's HTML page) stays one: what it sets wins, and the
/// route's headers (blok.json defaults among them) fill in the names it lacks, in any case.
pub(crate) fn envelope(mut http: Map<String, Value>, body: Value) -> Value {
    match body {
        Value::Object(mut result) if result.get("$http").is_some_and(Value::is_object) => {
            if let Some(Value::Object(own)) = result.remove("$http") {
                merge_answer(&mut http, own);
            }
        }
        body => {
            http.insert("body".to_owned(), body);
        }
    }
    let mut out = Map::new();
    out.insert("$http".to_owned(), Value::Object(http));
    Value::Object(out)
}

/// Puts a node's own `$http` answer over the route's; both sides' cookies are sent.
fn merge_answer(http: &mut Map<String, Value>, mut own: Map<String, Value>) {
    let route = match http.remove("headers") {
        Some(Value::Object(route)) => route,
        _ => Map::new(),
    };
    let mut headers = match own.remove("headers") {
        Some(Value::Object(headers)) => headers,
        _ => Map::new(),
    };
    for (name, value) in route {
        let Some(key) = headers
            .keys()
            .find(|k| k.eq_ignore_ascii_case(&name))
            .cloned()
        else {
            headers.insert(name, value);
            continue;
        };
        if let (true, Some(mine), Value::Array(more)) = (
            name.eq_ignore_ascii_case("set-cookie"),
            headers.get_mut(&key),
            value,
        ) {
            let mut lines = match mine.take() {
                Value::Array(lines) => lines,
                one => vec![one],
            };
            lines.extend(more);
            *mine = Value::Array(lines);
        }
    }
    http.extend(own);
    http.insert("headers".to_owned(), Value::Object(headers));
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_result_that_is_already_an_answer_keeps_what_it_sets_and_gains_the_rest() {
        let route = json!({ "headers": {
            "cache-control": "no-store", "x-a": "route", "set-cookie": ["s=1"]
        }});
        let Value::Object(route) = route else {
            panic!("not an object")
        };
        let plain = envelope(route.clone(), json!({ "a": 1 }));
        assert_eq!(plain["$http"]["body"], json!({ "a": 1 }));
        assert_eq!(plain["$http"]["headers"]["x-a"], "route");

        let own = json!({ "$http": { "status": 303, "rawText": "hi", "headers": {
            "Cache-Control": "private", "location": "/x", "Set-Cookie": "t=2"
        }}});
        let out = envelope(route, own);
        let http = &out["$http"];
        assert_eq!(
            (&http["status"], &http["rawText"]),
            (&json!(303), &json!("hi"))
        );
        assert_eq!(http.get("body"), None, "{out}");
        assert_eq!(
            http["headers"],
            json!({
                "Cache-Control": "private", "location": "/x", "x-a": "route",
                "Set-Cookie": ["t=2", "s=1"]
            })
        );
    }
}
