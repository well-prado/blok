//! `POST /__blok/api/v1/tests/cases` (BLOK-445): a request the app had, written as a case of the
//! workflow's `<name>.test.json`. A test file goes to Git, so nothing hidden enters it: what a run
//! hides reads `[REDACTED]`, and the answer names the places, for a made-up value.

use std::fmt::Write as _;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use blok_domain::{AuthMode, BlokError, ErrorCategory, HttpTrigger, Workflow};
use blok_engine::placeholders;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::files::{Headers, Refused, files_as, may_act};
use super::tests::{file_of, workflow};
use super::{run, tries};
use crate::studio_api::StudioState;

const NODE: &str = "studio.tests";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ask {
    workflow: String,
    /// The case's name.
    name: String,
    /// The run whose request it is; the last real one when absent.
    run: Option<String>,
    /// Or a request written for the case, as `POST /try` takes it: `{ body, query, params, headers }`.
    request: Option<Value>,
    /// What the case expects, as a test file writes it; the status that run had when absent.
    expect: Option<Value>,
    /// Who is signed in; who called that run when absent.
    auth: Option<String>,
    /// Values for what is hidden, by place: `{ "/body/password": "made up" }`.
    #[serde(default)]
    fill: Map<String, Value>,
}

fn refuse(code: &str, category: ErrorCategory, why: impl Into<String>) -> BlokError {
    BlokError::new(code, why.into(), NODE, category)
}

pub(super) async fn add(
    State(state): State<StudioState>,
    headers: Headers,
    Json(ask): Json<Ask>,
) -> Result<Response, Refused> {
    may_act(&state, &headers)?;
    let files = files_as(&state, &headers)?;
    if ask.request.is_none() && !files.stays_here() {
        let why = "What a customer sent this app may not go to its repository. Write the request of the case.";
        return Err(refuse("real_data", ErrorCategory::Validation, why).into());
    }
    let name = ask.name.trim().to_owned();
    if name.is_empty() {
        let why = "Give the case a name: what the request shows.";
        return Err(refuse("invalid_request", ErrorCategory::Validation, why).into());
    }
    let workflow = workflow(&state, &ask.workflow)?;
    let file = file_of(&state, &ask.workflow)?;
    let http = route(workflow)?;
    let written = ask.request.is_some();
    let (call, run) = call_of(&state, &ask.workflow, ask.request, ask.run).await?;
    let auth = ask.auth.or(call.auth.map(|auth| auth.subject));
    let signs_in = http.auth.as_ref().map(|auth| auth.mode);
    if signs_in == Some(AuthMode::Required) && auth.is_none() {
        let why = "Who was signed in was not kept. Say who the case signs in as, in \"auth\".";
        return Err(refuse("needs_auth", ErrorCategory::Validation, why).into());
    }
    // What a person wrote for a test is as they want it; what a run was sent may hold a secret.
    let mut input = if written {
        call.request
    } else {
        state.engine.input_to_share(&ask.workflow, &call.request)
    };
    let mut hidden = placeholders(&input);
    for (place, value) in ask.fill {
        let Some(at) = hidden.iter().position(|known| *known == place) else {
            let why = format!("\"{place}\" is not a hidden value of this request.");
            return Err(refuse("invalid_request", ErrorCategory::Validation, why).into());
        };
        hidden.swap_remove(at);
        if let Some(slot) = input.pointer_mut(&place) {
            *slot = value;
        }
    }
    hidden.sort_unstable();
    let mut request = request_of(http, &input);
    if let Some(auth) = auth {
        request.insert("auth".to_owned(), json!(auth));
    }
    let expect = match (ask.expect, &run) {
        (Some(expect), _) => expect,
        (None, Some(run)) => status_of(&state, workflow, http, run).await?,
        (None, None) => json!({}),
    };
    let case = json!({ "name": name, "request": request, "expect": expect });
    let written = tokio::task::spawn_blocking(move || {
        let answer = files.add_case(&file, &case)?;
        Ok::<_, BlokError>((answer, case))
    });
    let (mut answer, case) = written
        .await
        .map_err(|e| BlokError::unexpected(e.to_string(), NODE))??;
    answer["case"] = case;
    answer["run"] = json!(run);
    answer["hidden"] = json!(hidden);
    Ok((StatusCode::CREATED, Json(answer)).into_response())
}

/// The request the case is of, and the run it came from: the one written, or a run's.
async fn call_of(
    state: &StudioState,
    workflow: &str,
    request: Option<Value>,
    run: Option<String>,
) -> Result<(tries::Call, Option<String>), Refused> {
    let run = match (request, run) {
        (Some(request), None) if request.is_object() => {
            let auth = None;
            return Ok((tries::Call { request, auth }, None));
        }
        (Some(_), _) => {
            let why = "Send either \"run\" or \"request\", and a request as { body, query, params, headers }.";
            return Err(refuse("invalid_request", ErrorCategory::Validation, why).into());
        }
        (None, Some(run)) => run,
        (None, None) => tries::last_run(state, workflow)
            .await?
            .ok_or_else(tries::no_request)?,
    };
    Ok((tries::of_run(state, &run).await?, Some(run)))
}

/// The route a case can call.
fn route(workflow: &Workflow) -> Result<&HttpTrigger, BlokError> {
    let http = workflow.trigger.as_ref().and_then(|t| t.http.as_ref());
    let http = http.ok_or_else(|| {
        let why = "Only a workflow with an http trigger has test cases of its own.";
        refuse("no_route", ErrorCategory::Validation, why)
    })?;
    if http.lines.is_some() || http.frames.is_some() {
        let why = "This route takes its body in pieces, which its run does not keep. Write the case in the file.";
        return Err(refuse("case_not_supported", ErrorCategory::Validation, why));
    }
    Ok(http)
}

/// The request as a test file writes it: only what the route would not take by itself.
fn request_of(http: &HttpTrigger, input: &Value) -> Map<String, Value> {
    let mut request = Map::new();
    let method = input["method"].as_str().unwrap_or(http.method.as_str());
    if !method.eq_ignore_ascii_case(http.method.as_str()) {
        request.insert("method".to_owned(), json!(method));
    }
    let empty = Map::new();
    let object = |part: &str| input[part].as_object().unwrap_or(&empty);
    // The address as it came would show a param the project hides.
    let shows = |path: &&str| !path.is_empty() && placeholders(&input["params"]).is_empty();
    let path = match input["path"].as_str().filter(shows) {
        Some(path) => path.to_owned(),
        None => path_of(&http.path, object("params")),
    };
    // A name sent more than once fits only in the address.
    let single = object("query").values().all(|v| !v.is_array());
    let path = if single {
        path
    } else {
        format!("{path}?{}", query_text(object("query")))
    };
    if path != http.path {
        request.insert("path".to_owned(), json!(path));
    }
    if single && !object("query").is_empty() {
        let query = object("query").iter().filter(|(_, v)| !v.is_null());
        let query: Map<_, _> = query.map(|(k, v)| (k.clone(), json!(plain(v)))).collect();
        request.insert("query".to_owned(), json!(query));
    }
    let mut headers: Map<_, _> = object("headers")
        .iter()
        .filter(|(name, _)| *name != "cookie")
        .map(|(name, value)| (name.clone(), json!(plain(value))))
        .collect();
    let cookies = object("cookies").iter();
    let cookies: Vec<_> = cookies.map(|(k, v)| format!("{k}={}", plain(v))).collect();
    if !cookies.is_empty() {
        headers.insert("cookie".to_owned(), json!(cookies.join("; ")));
    }
    if !headers.is_empty() {
        request.insert("headers".to_owned(), json!(headers));
    }
    if !input["body"].is_null() {
        request.insert("body".to_owned(), input["body"].clone());
    }
    request
}

/// A value as a header or a query string carries it.
fn plain(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(plain).collect::<Vec<_>>().join(", "),
        other => other.to_string(),
    }
}

fn path_of(route: &str, params: &Map<String, Value>) -> String {
    let part = |own: &str| {
        let (name, rest) = match (own.strip_prefix(':'), own.strip_prefix('*')) {
            (Some(name), _) => (name, false),
            (_, Some(name)) => (name, true),
            _ => return own.to_owned(),
        };
        let value = params.get(name).map(plain).unwrap_or_default();
        if rest {
            return value.split('/').map(encoded).collect::<Vec<_>>().join("/");
        }
        encoded(&value)
    };
    route.split('/').map(part).collect::<Vec<_>>().join("/")
}

fn query_text(query: &Map<String, Value>) -> String {
    let mut pairs = Vec::new();
    for (name, value) in query {
        let values = match value {
            Value::Array(items) => items.iter().collect(),
            one => vec![one],
        };
        let pair = |value: &Value| format!("{}={}", encoded(name), encoded(&plain(value)));
        pairs.extend(values.into_iter().map(pair));
    }
    pairs.join("&")
}

/// Percent-encoded, but for what every part of an address takes as it is.
fn encoded(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// `{ "status": .. }` when the run says which one its caller got; else nothing, which holds the
/// route to nothing and the person fills in.
async fn status_of(
    state: &StudioState,
    workflow: &Workflow,
    http: &HttpTrigger,
    run: &str,
) -> Result<Value, BlokError> {
    let Some(kept) = run::read(state, run).await? else {
        return Ok(json!({}));
    };
    let response = &workflow.response;
    let elsewhere = response
        .as_ref()
        .is_some_and(|r| r.status.is_some() || r.redirect.is_some() || r.location.is_some());
    let output = &kept["run"]["output"]["value"];
    let own = output["$http"]["status"].as_u64();
    let status = match kept["run"]["status"].as_str() {
        Some("completed") if own.is_some() => own,
        Some("completed") if !elsewhere => Some(http.status.unwrap_or(200).into()),
        _ => None,
    };
    Ok(status.map_or_else(|| json!({}), |status| json!({ "status": status })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_written_with_its_params() {
        let params = json!({ "id": "a b/7", "name": "x/ç.txt" });
        let path = path_of(
            "/orders/:id/files/*name",
            params.as_object().unwrap_or(&Map::new()),
        );
        assert_eq!(path, "/orders/a%20b%2F7/files/x/%C3%A7.txt");
        let query = json!({ "tag": ["a", "b&c"], "n": 3 });
        let query = query_text(query.as_object().unwrap_or(&Map::new()));
        assert_eq!(query, "n=3&tag=a&tag=b%26c");
    }
}
