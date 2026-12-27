//! The Connections screen (BLOK-414, BLOK-415): which connections the app has, their versions
//! and state, who used them, and connecting an account. A value never leaves: fields are listed
//! by name, and writing one is one way.

use std::collections::BTreeMap;

use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use blok_domain::{BlokError, Principal};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use super::connection_state::{rows, uses};
use super::connection_test;
use super::files::{Refused, may_act};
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

/// A value somebody wrote for a connection.
#[derive(Clone, Default)]
pub struct NewValue {
    pub fields: Map<String, Value>,
    /// Fields that stay as they are: the screen never had their values.
    pub keep: Vec<String>,
    /// What its nodes call the service, when a workflow uses it.
    pub provider: Option<String>,
}

impl std::fmt::Debug for NewValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&String> = self.fields.keys().collect();
        f.debug_struct("NewValue")
            .field("fields", &names)
            .field("keep", &self.keep)
            .finish_non_exhaustive()
    }
}

impl NewValue {
    /// The connection's whole value, over the one it `held`.
    pub fn over(
        &self,
        held: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, BlokError> {
        let mut whole = BTreeMap::new();
        for name in &self.keep {
            let value = held.get(name).ok_or_else(|| {
                let why = format!("The connection has no field \"{name}\" to keep.");
                BlokError::invalid_input(why, "studio")
            })?;
            whole.insert(name.clone(), value.clone());
        }
        let texts = self.fields.iter().filter_map(|(name, value)| {
            let value = value.as_str()?;
            Some((name.clone(), value.to_owned()))
        });
        whole.extend(texts);
        Ok(whole)
    }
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
    /// What the catalog says of a provider's connections: `{ connector, fields, test }`.
    fn known(&self, provider: &str) -> Option<Value>;
    /// `text` without any value connection `name` holds.
    fn hide(&self, name: &str, text: &str) -> String;
    /// Writes a new value and answers its version, where the store keeps versions.
    async fn write(
        &self,
        name: &str,
        value: NewValue,
        actor: &str,
    ) -> Result<Option<i64>, BlokError>;
    /// Takes the connection and its values away.
    async fn remove(&self, name: &str, actor: &str) -> Result<(), BlokError>;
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
        .route(
            "/__blok/api/v1/connections/:name",
            get(one).put(write).delete(remove),
        )
        .route("/__blok/api/v1/connections/:name/versions", get(versions))
        .route("/__blok/api/v1/connections/:name/reads", get(reads))
        .route("/__blok/api/v1/connections/:name/connect", post(connect))
        .route(
            "/__blok/api/v1/connections/:name/disconnect",
            post(disconnect),
        )
        .route("/__blok/api/v1/connections/:name/test", post(test))
}

fn failed(err: &BlokError) -> Reply {
    let status = match err.code.as_str() {
        "not_found" => StatusCode::NOT_FOUND,
        "wrong_key" => StatusCode::FORBIDDEN,
        "needs_inputs" => StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_input" => StatusCode::BAD_REQUEST,
        "conflict" | "not_versioned" | "missing_connection" | "in_use" | "no_test"
        | "needs_confirmation" => StatusCode::CONFLICT,
        "account_refused" => StatusCode::BAD_GATEWAY,
        _ if err.retryable => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    let mut body = json!({ "error": err.code, "message": err.message });
    let details = err.extra.as_ref().and_then(|extra| extra.details.as_ref());
    for (key, value) in details.and_then(Value::as_object).into_iter().flatten() {
        body[key] = value.clone();
    }
    (status, Json(body))
}

/// Under `blokctl dev`, which asks nobody to sign in, only its own Studio may change something.
fn may_change(state: &StudioState, headers: &HeaderMap) -> Result<(), BlokError> {
    if state.files.is_none() {
        return Ok(());
    }
    may_act(state, headers).map_err(|Refused(err)| err)
}

/// What services answered to the value before says nothing about the new one.
async fn new_value(state: &StudioState, name: &str) -> Result<(), BlokError> {
    match state.engine.connection_health() {
        Some(health) => health.forget(name).await,
        None => Ok(()),
    }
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

async fn list(State(state): State<StudioState>) -> Reply {
    let result = async {
        let shown = panel(&state)?;
        Ok(json!({
            "connections": rows(&state, shown).await?,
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
        let found = rows(&state, panel(&state)?)
            .await?
            .into_iter()
            .find(|r| r["name"] == *name);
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
    #[serde(default)]
    fields: Map<String, Value>,
    #[serde(default)]
    keep: Vec<String>,
}

async fn write(
    State(state): State<StudioState>,
    Path(name): Path<String>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let result = async {
        may_change(&state, &headers)?;
        let WriteBody { fields, keep } = read(&body)?;
        if fields.is_empty() || !fields.values().all(Value::is_string) {
            let why = "\"fields\" holds at least one field, each a text.";
            return Err(BlokError::invalid_input(why, "studio"));
        }
        let provider = uses(&state).remove(&name);
        let value = NewValue {
            fields,
            keep,
            provider: provider.and_then(|used| used.providers.into_iter().next()),
        };
        let version = panel(&state)?
            .write(&name, value, &actor(principal))
            .await?;
        new_value(&state, &name).await?;
        Ok(json!({ "name": name, "version": version }))
    };
    let result = result.await;
    answer(&state, result)
}

#[derive(Debug, Deserialize)]
struct RemoveQuery {
    #[serde(default)]
    force: bool,
}

/// Takes a connection away. One that workflows use is refused with their names, until the person
/// says to do it anyway: their steps then fail with `missing_connection`.
async fn remove(
    State(state): State<StudioState>,
    Path(name): Path<String>,
    Query(query): Query<RemoveQuery>,
    principal: Option<Extension<Principal>>,
    headers: HeaderMap,
) -> Reply {
    let result = async {
        may_change(&state, &headers)?;
        let shown = panel(&state)?;
        let row = rows(&state, shown).await?.into_iter();
        let row = row.into_iter().find(|row| row["name"] == *name);
        let used = row.map(|row| row["usedBy"].clone()).unwrap_or_default();
        let users: Vec<&str> = used
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !users.is_empty() && !query.force {
            let why = format!(
                "These workflows use \"{name}\" and stop without it: {}. Remove it anyway with ?force=true.",
                users.join(", ")
            );
            let err = BlokError::new(
                "in_use",
                why,
                "studio",
                blok_domain::ErrorCategory::Conflict,
            );
            return Err(err.with_details(json!({ "usedBy": users })));
        }
        shown.remove(&name, &actor(principal)).await?;
        new_value(&state, &name).await?;
        Ok(json!({ "name": name, "removed": true, "usedBy": users }))
    };
    let result = result.await;
    answer(&state, result)
}

async fn test(
    State(state): State<StudioState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let result = async {
        may_change(&state, &headers)?;
        let ask = read(&body)?;
        connection_test::run(&state, panel(&state)?, &name, ask).await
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
        may_change(&state, &headers)?;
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
    headers: HeaderMap,
) -> Reply {
    let result = async {
        may_change(&state, &headers)?;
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
