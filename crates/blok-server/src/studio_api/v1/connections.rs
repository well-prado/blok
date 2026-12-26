//! The Connections screen (BLOK-414, BLOK-415): which connections the app has, their versions
//! and state, who used them, and connecting an account. A value never leaves: fields are listed
//! by name, and writing one is one way.

use std::collections::{BTreeMap, BTreeSet};

use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_domain::{BlokError, Principal};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use crate::studio_api::StudioState;

/// Reads listed when not told, and the most one answer holds.
const READS: u32 = 50;
const READS_MAX: u32 = 500;

type Reply = (StatusCode, Json<Value>);

/// What starting to connect an account gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connecting {
    /// Nobody had to sign in.
    Done,
    /// The provider's address to open.
    Open(String),
}

/// What a person must still pick after signing in: a Facebook Page, one of several
/// organizations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choosing {
    /// Good once: it goes back to the callback with `choice`, a place in `options`.
    pub state: String,
    pub options: Vec<String>,
}

/// How a sign-in at a provider ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedIn {
    pub name: Option<String>,
    pub result: Result<(), String>,
    /// A path of this app to go on to.
    pub return_to: Option<String>,
    /// It has not ended: nothing is connected until the person picks.
    pub choose: Option<Choosing>,
}

/// The app's connections, as the Studio may see and change them; `blokctl` implements it.
#[async_trait::async_trait]
pub trait ConnectionsPanel: Send + Sync {
    /// Whether a connection can be written here (the `db` store).
    fn can_write(&self) -> bool;
    /// Whether blok.json declares accounts to connect.
    fn can_connect(&self) -> bool;
    /// `env`, `db` or `cloud`.
    fn store(&self) -> &'static str;
    async fn list(&self) -> Result<Vec<Value>, BlokError>;
    async fn versions(&self, name: &str) -> Result<Vec<Value>, BlokError>;
    async fn reads(&self, name: &str, limit: u32) -> Result<Vec<Value>, BlokError>;
    /// Writes a new version and answers its number.
    async fn write(
        &self,
        name: &str,
        fields: Map<String, Value>,
        actor: &str,
    ) -> Result<i64, BlokError>;
    async fn connect(
        &self,
        name: &str,
        origin: &str,
        actor: &str,
        return_to: Option<&str>,
    ) -> Result<Connecting, BlokError>;
    async fn disconnect(&self, name: &str, actor: &str) -> Result<(), BlokError>;
    /// The person is back from the provider with this query.
    async fn callback(&self, query: &BTreeMap<String, String>) -> Result<SignedIn, BlokError>;
}

pub fn router() -> Router<StudioState> {
    Router::new()
        .route("/__blok/api/v1/connections", get(list))
        .route("/__blok/api/v1/connections/:name", get(one).put(write))
        .route("/__blok/api/v1/connections/:name/versions", get(versions))
        .route("/__blok/api/v1/connections/:name/reads", get(reads))
        .route("/__blok/api/v1/connections/:name/connect", post(connect))
        .route(
            "/__blok/api/v1/connections/:name/disconnect",
            post(disconnect),
        )
}

fn failed(err: &BlokError) -> Reply {
    let status = match err.code.as_str() {
        "not_found" => StatusCode::NOT_FOUND,
        "invalid_input" => StatusCode::BAD_REQUEST,
        "conflict" | "not_versioned" | "missing_connection" => StatusCode::CONFLICT,
        "account_refused" => StatusCode::BAD_GATEWAY,
        _ if err.retryable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(json!({ "error": err.code, "message": err.message })),
    )
}

fn answer(state: &StudioState, result: Result<Value, BlokError>) -> Reply {
    let (status, Json(mut body)) = match result {
        Ok(body) => (StatusCode::OK, Json(body)),
        Err(err) => failed(&err),
    };
    // A connection called `token` is a name here, not a secret: only texts pass the redactor.
    if status != StatusCode::OK {
        state.engine.redactor().redact(&mut body);
    }
    (status, Json(body))
}

fn panel(state: &StudioState) -> Result<&dyn ConnectionsPanel, BlokError> {
    state.connections.as_deref().ok_or_else(|| {
        BlokError::new(
            "not_versioned",
            "This server does not show its connections.",
            "studio",
            blok_domain::ErrorCategory::Configuration,
        )
    })
}

/// Who asks, for the audit: a token's subject; under `dev`, which asks for none, the Studio.
fn actor(principal: Option<Extension<Principal>>) -> String {
    principal.map_or_else(
        || "studio:dev".to_owned(),
        |Extension(who)| format!("studio:{}", who.subject),
    )
}

/// The body as `T`; an empty one counts as `{}`.
fn read<T: DeserializeOwned>(body: &Bytes) -> Result<T, BlokError> {
    let text: &[u8] = if body.is_empty() { b"{}" } else { body };
    // Not the parser's own words: they may quote a value of the body.
    serde_json::from_slice(text).map_err(|err| {
        let kind = if err.is_data() {
            "has a field this route does not take, or lacks one"
        } else {
            "is not JSON"
        };
        BlokError::invalid_input(format!("The body {kind}."), "studio")
    })
}

/// The workflows that bind each connection, by the connection's name.
fn used_by(state: &StudioState) -> BTreeMap<String, BTreeSet<String>> {
    let mut by: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (id, workflow) in state.workflows.iter() {
        let mut names = BTreeSet::new();
        if let Ok(doc) = serde_json::to_value(workflow) {
            bound(&doc, &mut names);
        }
        for name in names {
            by.entry(name).or_default().insert(id.clone());
        }
    }
    by
}

fn bound(doc: &Value, names: &mut BTreeSet<String>) {
    match doc {
        Value::Object(map) => {
            if let Some(connect) = map.get("connect").and_then(Value::as_object) {
                names.extend(
                    connect
                        .values()
                        .filter_map(Value::as_str)
                        .map(str::to_owned),
                );
            }
            if let Some(sealed) = map.get("sealed").and_then(Value::as_object) {
                let keys = sealed.values().filter_map(|s| s["key"].as_str());
                names.extend(keys.map(str::to_owned));
            }
            map.values().for_each(|value| bound(value, names));
        }
        Value::Array(items) => items.iter().for_each(|value| bound(value, names)),
        _ => {}
    }
}

async fn rows(state: &StudioState) -> Result<Vec<Value>, BlokError> {
    let mut rows = panel(state)?.list().await?;
    let used = used_by(state);
    let mut missing: BTreeSet<&String> = used.keys().collect();
    for row in &mut rows {
        let name = row["name"].as_str().unwrap_or_default().to_owned();
        missing.remove(&name);
        row["usedBy"] = json!(used.get(&name).cloned().unwrap_or_default());
    }
    for name in missing {
        rows.push(json!({
            "name": name, "kind": "fields", "source": null, "state": "missing",
            "stateSinceAtMs": null, "version": null, "fields": [], "usedBy": used[name],
        }));
    }
    rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(rows)
}

async fn list(State(state): State<StudioState>) -> Reply {
    let result = async {
        let shown = panel(&state)?;
        Ok(json!({
            "connections": rows(&state).await?,
            "store": shown.store(),
            "can": { "write": shown.can_write(), "connect": shown.can_connect() },
            "more": false,
        }))
    };
    let result = result.await;
    answer(&state, result)
}

async fn one(State(state): State<StudioState>, Path(name): Path<String>) -> Reply {
    let result = async {
        let found = rows(&state).await?.into_iter().find(|r| r["name"] == *name);
        found
            .map(|row| json!({ "connection": row }))
            .ok_or_else(|| {
                let why = format!("The app has no connection \"{name}\".");
                BlokError::new(
                    "not_found",
                    why,
                    "studio",
                    blok_domain::ErrorCategory::NotFound,
                )
            })
    };
    let result = result.await;
    answer(&state, result)
}

async fn versions(State(state): State<StudioState>, Path(name): Path<String>) -> Reply {
    let result = async {
        let rows = panel(&state)?.versions(&name).await?;
        Ok(json!({ "name": name, "versions": rows, "more": false }))
    };
    let result = result.await;
    answer(&state, result)
}

#[derive(Debug, Deserialize)]
struct ReadsQuery {
    limit: Option<u32>,
}

async fn reads(
    State(state): State<StudioState>,
    Path(name): Path<String>,
    Query(query): Query<ReadsQuery>,
) -> Reply {
    let limit = query.limit.unwrap_or(READS).clamp(1, READS_MAX);
    let result = async {
        // One more than asked tells whether there are more.
        let mut rows = panel(&state)?.reads(&name, limit + 1).await?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        Ok(json!({ "name": name, "reads": rows, "more": more }))
    };
    let result = result.await;
    answer(&state, result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteBody {
    fields: Map<String, Value>,
}

async fn write(
    State(state): State<StudioState>,
    Path(name): Path<String>,
    principal: Option<Extension<Principal>>,
    body: Bytes,
) -> Reply {
    let result = async {
        let WriteBody { fields } = read(&body)?;
        if fields.is_empty() || !fields.values().all(Value::is_string) {
            let why = "\"fields\" holds at least one field, each a text.";
            return Err(BlokError::invalid_input(why, "studio"));
        }
        let version = panel(&state)?
            .write(&name, fields, &actor(principal))
            .await?;
        Ok(json!({ "name": name, "version": version }))
    };
    let result = result.await;
    answer(&state, result)
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", default)]
struct ConnectBody {
    /// The app's address (`https://app.example.com`), when the request's own is not it.
    origin: Option<String>,
    /// A path of this app to open once connected.
    return_to: Option<String>,
}

async fn connect(
    State(state): State<StudioState>,
    Path(name): Path<String>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let result = async {
        let ConnectBody { origin, return_to } = read(&body)?;
        let origin = match origin {
            Some(origin) => checked_origin(&origin)?,
            None => request_origin(&headers)?,
        };
        let who = actor(principal);
        let begun = panel(&state)?
            .connect(&name, &origin, &who, return_to.as_deref())
            .await?;
        Ok(match begun {
            Connecting::Done => json!({ "name": name, "connected": true, "url": null }),
            Connecting::Open(url) => json!({ "name": name, "connected": false, "url": url }),
        })
    };
    let result = result.await;
    answer(&state, result)
}

async fn disconnect(
    State(state): State<StudioState>,
    Path(name): Path<String>,
    principal: Option<Extension<Principal>>,
) -> Reply {
    let result = async {
        panel(&state)?.disconnect(&name, &actor(principal)).await?;
        Ok(json!({ "name": name, "connected": false }))
    };
    let result = result.await;
    answer(&state, result)
}

fn bad_origin() -> BlokError {
    let why = "\"origin\" is the app's address, such as https://app.example.com, with no path.";
    BlokError::invalid_input(why, "studio")
}

/// `origin` as given when it is a scheme and a host: https, or http on this machine.
fn checked_origin(origin: &str) -> Result<String, BlokError> {
    let url = reqwest::Url::parse(origin).map_err(|_| bad_origin())?;
    let host = url.host_str().unwrap_or_default();
    let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    let plain = url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty();
    if !plain || !(url.scheme() == "https" || (url.scheme() == "http" && local)) {
        return Err(bad_origin());
    }
    Ok(url.origin().ascii_serialization())
}

/// The address the request came to: `BLOK_PUBLIC_URL` when the app says its own.
fn request_origin(headers: &HeaderMap) -> Result<String, BlokError> {
    if let Ok(own) = std::env::var("BLOK_PUBLIC_URL")
        && !own.trim().is_empty()
    {
        return checked_origin(own.trim().trim_end_matches('/'));
    }
    // A front (BLOK's edge, BLOK Cloud) keeps the visitor's name for the app in the first header.
    // Whoever makes one up gets a sign-in the provider refuses: it knows the app's addresses.
    let host = ["x-forwarded-host", header::HOST.as_str()]
        .iter()
        .find_map(|name| headers.get(*name))
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.split(',').next())
        .map(str::trim)
        .ok_or_else(bad_origin)?;
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    let scheme = if matches!(name, "localhost" | "127.0.0.1" | "[::1]") {
        "http"
    } else {
        "https"
    };
    checked_origin(&format!("{scheme}://{host}"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn an_origin_is_https_or_this_machine() {
        assert_eq!(
            checked_origin("https://App.example.com/").unwrap(),
            "https://app.example.com"
        );
        assert_eq!(
            checked_origin("http://localhost:3000").unwrap(),
            "http://localhost:3000"
        );
        for bad in [
            "http://app.example.com",
            "https://app.example.com/path",
            "https://user@app.example.com",
            "javascript:alert(1)",
            "app.example.com",
        ] {
            assert!(checked_origin(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn behind_a_front_the_visitors_name_for_the_app_counts() {
        let mut headers = HeaderMap::new();
        headers.insert("host", "app.internal.example".parse().unwrap());
        assert_eq!(
            request_origin(&headers).unwrap(),
            "https://app.internal.example"
        );
        headers.insert("x-forwarded-host", "shop.example.com".parse().unwrap());
        assert_eq!(
            request_origin(&headers).unwrap(),
            "https://shop.example.com"
        );
    }

    #[test]
    fn a_body_that_does_not_read_is_not_quoted_back() {
        let body = Bytes::from_static(br#"{ "fields": "sk_live_secret" }"#);
        let err = read::<WriteBody>(&body).err().unwrap();
        assert!(!err.message.contains("sk_live"));
    }
}
