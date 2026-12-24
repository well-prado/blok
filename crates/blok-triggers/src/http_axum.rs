//! Thin Axum HTTP transport adapter delegating 100% of protocol logic to `blok_http::answer`.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, State};
use axum::http::header::{CONTENT_TYPE, HeaderName, HeaderValue as AxumHeaderValue};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, delete, get, patch, post, put};
use axum::{Json, Router};
use blok_domain::HttpMethod;
use blok_engine::{Clock, Engine, Logger, NoopLogger, RunJournal, SystemClock};
use blok_http::{
    AnswerOptions, Authenticator, HeaderValue, HttpBinding, HttpRequest, IdempotencyKeys, Inertia,
    answer, client_addr, join_forwarded_for, parse_multipart_form_data, rate_limit_key,
};
use serde_json::{Map, Value};

/// Configuration injected into the Axum HTTP adapter (DIP — zero globals).
#[derive(Clone)]
pub struct AxumHttpConfig {
    pub authenticator: Option<Arc<dyn Authenticator>>,
    pub clock: Arc<dyn Clock>,
    pub log: Arc<dyn Logger>,
    /// Where `Idempotency-Key` records live (ADR 0028); routes with `idempotency` need it.
    pub idempotency: Option<Arc<dyn IdempotencyKeys>>,
    /// The run journal, to answer a key whose first request died before it answered.
    pub runs: Option<Arc<dyn RunJournal>>,
    /// The app's Inertia shell and client build, for routes with `response.page`.
    pub inertia: Option<Arc<Inertia>>,
    /// Write one `log` line for each request answered with 4xx or 5xx.
    pub log_refusals: bool,
}

impl std::fmt::Debug for AxumHttpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AxumHttpConfig")
            .field("has_authenticator", &self.authenticator.is_some())
            .field("has_idempotency", &self.idempotency.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for AxumHttpConfig {
    fn default() -> Self {
        Self {
            authenticator: None,
            clock: Arc::new(SystemClock),
            log: Arc::new(NoopLogger),
            idempotency: None,
            runs: None,
            inertia: None,
            log_refusals: false,
        }
    }
}

struct RouteState {
    binding: Arc<HttpBinding>,
    /// The path's own parameter names, in order: the router may hold the path under another
    /// route's names (see [`build_http_router`]).
    params: Arc<[String]>,
    engine: Arc<Engine>,
    config: AxumHttpConfig,
}

/// Splits a path into its shape, each parameter's name left out, and those names in order.
/// Two paths of one shape answer the same URLs: `/orders/:id` and `/orders/:order_id`.
#[must_use]
pub fn path_shape(path: &str) -> (String, Vec<String>) {
    let mut names = Vec::new();
    let segments: Vec<&str> = path
        .split('/')
        .map(|segment| match segment.find([':', '*']) {
            Some(at) => {
                names.push(segment[at + 1..].to_owned());
                &segment[..=at]
            }
            None => segment,
        })
        .collect();
    (segments.join("/"), names)
}

/// Builds an `axum::Router` from validated `HttpBinding`s.
///
/// The router refuses (panics on) a second path of the same shape with other parameter names, so
/// such routes, one per method, share the first one's path and each reads its parameters by its
/// own names.
pub fn build_http_router(
    bindings: Vec<HttpBinding>,
    engine: &Arc<Engine>,
    config: &AxumHttpConfig,
) -> Router {
    let mut router = Router::new();
    let mut registered: HashMap<String, String> = HashMap::new();
    for binding in bindings {
        let binding = Arc::new(binding);
        let own = std::iter::once((binding.method, binding.path.as_str()));
        let aliases = binding.aliases.iter().map(|(m, path)| (*m, path.as_str()));
        for (method, path) in own.chain(aliases) {
            let trimmed = path.trim_end_matches('/');
            let clean_path = if trimmed.is_empty() { "/" } else { trimmed };
            let (shape, params) = path_shape(clean_path);
            let clean_path = registered
                .entry(shape)
                .or_insert_with(|| clean_path.to_owned())
                .clone();
            let state = Arc::new(RouteState {
                binding: Arc::clone(&binding),
                params: params.into(),
                engine: Arc::clone(engine),
                config: config.clone(),
            });
            router = mount(router, &clean_path, method, state);
        }
    }
    router.layer(DefaultBodyLimit::max(10 * 1024 * 1024))
}

/// Adds one route, with and without a trailing slash.
fn mount(router: Router, path: &str, method: HttpMethod, state: Arc<RouteState>) -> Router {
    let handler: MethodRouter = match method {
        HttpMethod::Get => get(handle_request),
        HttpMethod::Post => post(handle_request),
        HttpMethod::Put => put(handle_request),
        HttpMethod::Patch => patch(handle_request),
        HttpMethod::Delete => delete(handle_request),
    }
    .with_state(state);
    if path == "/" {
        return router.route("/", handler);
    }
    router
        .route(path, handler.clone())
        .route(&format!("{path}/"), handler)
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

#[allow(clippy::too_many_arguments)] // each one is an axum extractor
async fn handle_request(
    State(state): State<Arc<RouteState>>,
    method: Method,
    uri: Uri,
    peer: Option<ConnectInfo<SocketAddr>>,
    params: Option<Path<Vec<(String, String)>>>,
    Query(query_pairs): Query<Vec<(String, String)>>,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Response {
    let req_headers = build_headers_map(&headers);
    let content_type = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let request = HttpRequest {
        method: method.as_str().to_owned(),
        body: parse_body(content_type, &raw_body),
        query: build_query_object(query_pairs),
        params: build_params_object(&state.params, params.map(|Path(p)| p).unwrap_or_default()),
        headers: req_headers,
    };
    let caller = caller_addr(peer.as_ref(), &headers);
    let options = AnswerOptions {
        raw: Some(raw_body.to_vec()),
        clock: Arc::clone(&state.config.clock),
        log: Arc::clone(&state.config.log),
        log_refusals: state.config.log_refusals,
        authenticate: state.config.authenticator.clone(),
        idempotency: state.config.idempotency.clone(),
        runs: state.config.runs.clone(),
        // The rate-limit key (an IPv6 caller by its /64), only on a limited route.
        client_ip: state
            .binding
            .rate_limit
            .as_ref()
            .and(caller)
            .map(rate_limit_key),
        remote_ip: caller.map(|ip| ip.to_string()),
        url: uri.path_and_query().map(|p| p.as_str().to_owned()),
        inertia: state.config.inertia.clone(),
    };
    let ans = answer(&state.binding, &state.engine, &request, &options).await;
    let status = StatusCode::from_u16(ans.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut out_headers = HeaderMap::new();
    for (k, v) in ans.headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            AxumHeaderValue::from_str(&v),
        ) {
            out_headers.append(name, val);
        }
    }
    if let Some(raw) = ans.raw_body {
        return (status, out_headers, raw).into_response();
    }
    if status == StatusCode::NO_CONTENT || (status.is_redirection() && ans.body.is_null()) {
        return (status, out_headers).into_response();
    }
    // Into a `Vec` in one pass: `Json` writes through a `BytesMut` writer, slower on every write.
    match serde_json::to_vec(&ans.body) {
        Ok(body) => {
            let json = AxumHeaderValue::from_static("application/json");
            (status, [(CONTENT_TYPE, json)], out_headers, body).into_response()
        }
        Err(_) => (status, out_headers, Json(ans.body)).into_response(),
    }
}

fn parse_body(content_type: &str, raw: &[u8]) -> Value {
    if raw.is_empty() {
        return Value::Object(Map::new());
    }
    let ct_lower = content_type.to_ascii_lowercase();
    if ct_lower.contains("multipart/form-data")
        && let Some(mp) = parse_multipart_form_data(content_type, raw)
    {
        return mp;
    }
    if ct_lower.contains("application/x-www-form-urlencoded") {
        return parse_form_urlencoded(&String::from_utf8_lossy(raw));
    }
    if let Ok(json_val) = serde_json::from_slice::<Value>(raw) {
        return json_val;
    }
    Value::String(String::from_utf8_lossy(raw).into_owned())
}

fn parse_form_urlencoded(raw: &str) -> Value {
    let mut map = Map::new();
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(pct_decode(k), Value::String(pct_decode(v)));
    }
    Value::Object(map)
}

fn pct_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
                    && let Ok(val) = u8::from_str_radix(hex, 16)
                {
                    out.push(val);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The captured values, in the path's order, under the route's own `names`.
fn build_params_object(names: &[String], params: Vec<(String, String)>) -> Value {
    let map: Map<String, Value> = names
        .iter()
        .zip(params)
        .map(|(name, (_, value))| (name.clone(), Value::String(value)))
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

/// The caller's address as the rate limiter picks it: the peer, or behind a proxy on a private
/// network the entry it added to `X-Forwarded-For` (every line of the header read, a port dropped).
pub(crate) fn caller_addr(
    peer: Option<&ConnectInfo<SocketAddr>>,
    headers: &HeaderMap,
) -> Option<IpAddr> {
    let forwarded = join_forwarded_for(
        headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok()),
    );
    client_addr(
        peer.map(|ConnectInfo(addr)| addr.ip()),
        forwarded.as_deref(),
    )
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
