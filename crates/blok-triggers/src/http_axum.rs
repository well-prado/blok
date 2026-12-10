//! Thin Axum HTTP transport adapter delegating 100% of protocol logic to `blok_http::answer`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::routing::{MethodRouter, delete, get, patch, post, put};
use axum::{Json, Router};
use blok_domain::HttpMethod;
use blok_engine::{Clock, Engine, Logger, NoopLogger, SystemClock};
use blok_http::{AnswerOptions, Authenticator, HeaderValue, HttpBinding, HttpRequest, answer};
use serde_json::{Map, Value};

/// Configuration injected into the Axum HTTP adapter (DIP — zero globals).
#[derive(Clone)]
pub struct AxumHttpConfig {
    pub authenticator: Option<Arc<dyn Authenticator>>,
    pub clock: Arc<dyn Clock>,
    pub log: Arc<dyn Logger>,
}

impl std::fmt::Debug for AxumHttpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AxumHttpConfig")
            .field("has_authenticator", &self.authenticator.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for AxumHttpConfig {
    fn default() -> Self {
        Self {
            authenticator: None,
            clock: Arc::new(SystemClock),
            log: Arc::new(NoopLogger),
        }
    }
}

#[derive(Clone)]
struct RouteState {
    binding: Arc<HttpBinding>,
    engine: Arc<Engine>,
    config: AxumHttpConfig,
}

/// Builds an `axum::Router` from validated `HttpBinding`s.
pub fn build_http_router(
    bindings: Vec<HttpBinding>,
    engine: &Arc<Engine>,
    config: &AxumHttpConfig,
) -> Router {
    let mut router = Router::new();
    for binding in bindings {
        let path = binding.path.clone();
        let method = binding.method;
        let state = RouteState {
            binding: Arc::new(binding),
            engine: Arc::clone(engine),
            config: config.clone(),
        };
        let handler_router: MethodRouter = match method {
            HttpMethod::Get => get(handle_request),
            HttpMethod::Post => post(handle_request),
            HttpMethod::Put => put(handle_request),
            HttpMethod::Patch => patch(handle_request),
            HttpMethod::Delete => delete(handle_request),
        }
        .with_state(state);
        router = router.route(&path, handler_router);
    }
    router
}

/// Serves a generated `OpenAPI` 3.1 document at `GET /openapi.json`.
pub fn openapi_router(doc: Value) -> Router {
    let shared = Arc::new(doc);
    Router::new().route(
        "/openapi.json",
        get(move || {
            let doc = Arc::clone(&shared);
            async move { Json((*doc).clone()) }
        }),
    )
}

async fn handle_request(
    State(state): State<RouteState>,
    method: Method,
    params: Option<Path<HashMap<String, String>>>,
    Query(query_pairs): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    raw_body: Bytes,
) -> (StatusCode, Json<Value>) {
    let request = HttpRequest {
        method: method.as_str().to_owned(),
        body: parse_body(&raw_body),
        query: build_query_object(query_pairs),
        params: build_params_object(params.map(|Path(m)| m).unwrap_or_default()),
        headers: build_headers_map(&headers),
    };
    let options = AnswerOptions {
        raw: Some(raw_body.to_vec()),
        clock: Arc::clone(&state.config.clock),
        log: Arc::clone(&state.config.log),
        authenticate: state.config.authenticator.clone(),
    };
    let ans = answer(&state.binding, &state.engine, &request, &options).await;
    let status = StatusCode::from_u16(ans.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(ans.body))
}

fn parse_body(raw: &[u8]) -> Value {
    if raw.is_empty() {
        return Value::Object(Map::new());
    }
    if let Ok(json_val) = serde_json::from_slice::<Value>(raw) {
        return json_val;
    }
    Value::String(String::from_utf8_lossy(raw).into_owned())
}

fn build_params_object(params: HashMap<String, String>) -> Value {
    let map: Map<String, Value> = params
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    Value::Object(map)
}

fn build_query_object(pairs: Vec<(String, String)>) -> Value {
    let mut map: Map<String, Value> = Map::new();
    for (k, v) in pairs {
        match map.get_mut(&k) {
            None => {
                map.insert(k, Value::String(v));
            }
            Some(Value::Array(arr)) => {
                arr.push(Value::String(v));
            }
            Some(prev) => {
                let first = prev.take();
                *prev = Value::Array(vec![first, Value::String(v)]);
            }
        }
    }
    Value::Object(map)
}

pub(crate) fn build_headers_map(headers: &HeaderMap) -> BTreeMap<String, HeaderValue> {
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (name, val) in headers {
        if let Ok(s) = val.to_str() {
            grouped
                .entry(name.as_str().to_ascii_lowercase())
                .or_default()
                .push(s.to_owned());
        }
    }
    grouped
        .into_iter()
        .map(|(k, mut vals)| {
            let hv = if vals.len() == 1 {
                HeaderValue::Single(vals.remove(0))
            } else {
                HeaderValue::Multiple(vals)
            };
            (k, hv)
        })
        .collect()
}
