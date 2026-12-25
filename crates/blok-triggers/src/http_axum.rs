//! Thin Axum HTTP transport adapter delegating 100% of protocol logic to `blok_http::answer`.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use async_compression::tokio::bufread::GzipDecoder;
use async_trait::async_trait;
use axum::body::{Body, BodyDataStream, Bytes};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::header::{
    CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderName, HeaderValue as AxumHeaderValue,
};
use axum::http::{HeaderMap, Method, StatusCode, Uri, Version};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, delete, get, options, patch, post, put};
use axum::{Json, Router};
use blok_domain::{HttpCors, HttpMethod, MAX_BODY_BYTES};
use blok_engine::{Clock, Engine, Logger, NoopLogger, RunJournal, SystemClock};
use blok_http::live::{LiveHost, LiveSlot, LiveStream};
use blok_http::streamed::{StepsStream, StreamSlot};
use blok_http::{
    AnswerOptions, Authenticator, BodySource, FrameSlot, FrameStream, HeaderValue, HttpAnswer,
    HttpBinding, HttpRequest, IdempotencyKeys, Inertia, NamedLimits, answer, client_addr, finish,
    framed, insert_or_append, join_forwarded_for, parse_multipart_form_data, preflight,
    rate_limit_key, too_large,
};
use bytes::BytesMut;
use futures::{StreamExt, TryStreamExt};
use serde_json::{Map, Value, json};
use tokio_util::io::{ReaderStream, StreamReader};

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
    /// The limits of blok.json `rateLimits`.
    pub limits: Option<Arc<NamedLimits>>,
    /// The app's Inertia shell and client build, for routes with `response.page`.
    pub inertia: Option<Arc<Inertia>>,
    /// Write one `log` line for each request answered with 4xx or 5xx.
    pub log_refusals: bool,
    /// The realtime hub, for routes with `live`; without it they answer what their first look finds.
    pub live: Option<Arc<dyn LiveHost>>,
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
            limits: None,
            inertia: None,
            log_refusals: false,
            live: None,
        }
    }
}

struct RouteState {
    binding: Arc<HttpBinding>,
    /// The path's own parameter names, in order: the router holds them by their place
    /// (see [`mounted_path`]).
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

/// The path as the router holds it: a parameter goes by its place (`/orders/:p2`), so two routes may
/// name the one at the same place as they like, and each reads it by its own name.
fn mounted_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/".to_owned();
    }
    let segments =
        trimmed
            .split('/')
            .enumerate()
            .map(|(place, segment)| match segment.find([':', '*']) {
                Some(at) => format!("{}p{place}", &segment[..=at]),
                None => segment.to_owned(),
            });
    segments.collect::<Vec<_>>().join("/")
}

/// The paths one route answers: with and without a trailing slash, but under a wildcard, whose
/// value holds it.
fn with_slash(path: &str) -> Vec<String> {
    if path == "/" || path.contains('*') {
        return vec![path.to_owned()];
    }
    vec![path.to_owned(), format!("{path}/")]
}

/// A route the server cannot take, and whose it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteProblem {
    pub workflow_id: String,
    /// `duplicate_http_route` or `invalid_http_route`.
    pub code: &'static str,
    pub message: String,
}

/// The first route [`build_http_router`] could not take: one another workflow has, or a path the
/// router refuses (a wildcard before the end, a parameter where another route has a wildcard).
/// Ask before building: axum panics on them.
pub fn check_routes(bindings: &[HttpBinding]) -> Result<(), RouteProblem> {
    let mut paths = matchit::Router::new();
    let mut seen = BTreeSet::new();
    let mut held: BTreeMap<String, String> = BTreeMap::new();
    for binding in bindings {
        let own = std::iter::once((binding.method, binding.path.as_str()));
        let aliases = binding.aliases.iter().map(|(m, path)| (*m, path.as_str()));
        for (method, path) in own.chain(aliases) {
            let route = format!("{} {path}", method.as_str());
            let problem = |code, message| RouteProblem {
                workflow_id: binding.workflow_id.clone(),
                code,
                message,
            };
            let mounted = mounted_path(path);
            if !seen.insert((method.as_str(), mounted.clone())) {
                return Err(problem(
                    "duplicate_http_route",
                    format!(
                        "Duplicate HTTP route {route} declared by workflow \"{}\".",
                        binding.workflow_id
                    ),
                ));
            }
            if held.contains_key(&mounted) {
                continue;
            }
            for path in with_slash(&mounted) {
                paths.insert(path, ()).map_err(|why| {
                    let why = refusal(&why, &held);
                    let id = &binding.workflow_id;
                    problem(
                        "invalid_http_route",
                        format!("Workflow \"{id}\" cannot answer {route}: {why}."),
                    )
                })?;
            }
            held.insert(mounted, route);
        }
    }
    Ok(())
}

/// Why the router refuses a path, naming the route it holds as its workflow wrote it.
fn refusal(why: &matchit::InsertError, held: &BTreeMap<String, String>) -> String {
    match why {
        matchit::InsertError::Conflict { with } => {
            let other = held.get(with.trim_end_matches('/')).unwrap_or(with);
            format!("{other} takes the same addresses")
        }
        matchit::InsertError::InvalidCatchAll => {
            "a wildcard is the whole last part of a path, like \"/files/*name\"".to_owned()
        }
        other => other.to_string(),
    }
}

/// Builds an `axum::Router` from `HttpBinding`s [`check_routes`] accepted.
pub fn build_http_router(
    bindings: Vec<HttpBinding>,
    engine: &Arc<Engine>,
    config: &AxumHttpConfig,
) -> Router {
    let mut router = Router::new();
    let mut asked: BTreeMap<String, Vec<(HttpMethod, Option<HttpCors>)>> = BTreeMap::new();
    for binding in bindings {
        let binding = Arc::new(binding);
        let own = std::iter::once((binding.method, binding.path.as_str()));
        let aliases = binding.aliases.iter().map(|(m, path)| (*m, path.as_str()));
        for (method, path) in own.chain(aliases) {
            let (_, params) = path_shape(path.trim_end_matches('/'));
            let clean_path = mounted_path(path);
            let state = Arc::new(RouteState {
                binding: Arc::clone(&binding),
                params: params.into(),
                engine: Arc::clone(engine),
                config: config.clone(),
            });
            let cors = binding.cors.clone();
            asked
                .entry(clean_path.clone())
                .or_default()
                .push((method, cors));
            router = mount(router, &clean_path, &handler(method).with_state(state));
        }
    }
    for (path, routes) in asked {
        if routes.iter().any(|(_, cors)| cors.is_some()) {
            router = mount(
                router,
                &path,
                &options(answer_preflight).with_state(routes.into()),
            );
        }
    }
    router
}

type PathRoutes = Arc<[(HttpMethod, Option<HttpCors>)]>;

/// `OPTIONS` on a path some route of which has `cors`: no run, no sign-in.
async fn answer_preflight(State(routes): State<PathRoutes>, headers: HeaderMap) -> Response {
    into_response(preflight(&routes, &build_headers_map(&headers)))
}

fn handler(method: HttpMethod) -> MethodRouter<Arc<RouteState>> {
    match method {
        HttpMethod::Get => get(handle_request),
        HttpMethod::Post => post(handle_request),
        HttpMethod::Put => put(handle_request),
        HttpMethod::Patch => patch(handle_request),
        HttpMethod::Delete => delete(handle_request),
    }
}

fn mount(router: Router, path: &str, handler: &MethodRouter) -> Router {
    let paths = with_slash(path).into_iter();
    paths.fold(router, |router, path| router.route(&path, handler.clone()))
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

/// Where a `live` route's answer goes on, when the host can follow channels.
fn live_slot(state: &RouteState) -> Option<LiveSlot> {
    state.binding.live.as_ref()?;
    let host = state.config.live.as_ref()?;
    Some(LiveSlot::new(Arc::clone(host)))
}

#[allow(clippy::too_many_arguments)] // each one is an axum extractor
async fn handle_request(
    State(state): State<Arc<RouteState>>,
    method: Method,
    version: Version,
    uri: Uri,
    peer: Option<ConnectInfo<SocketAddr>>,
    params: Option<Path<Vec<(String, String)>>>,
    Query(query_pairs): Query<Vec<(String, String)>>,
    mut headers: HeaderMap,
    body: Body,
) -> Response {
    let body = expanded(&mut headers, body);
    let req_headers = build_headers_map(&headers);
    let url = uri.path_and_query().map(|p| p.as_str().to_owned());
    let asked = (url.as_deref(), state.config.clock.now_ms());
    let (raw_body, lines) = match take_body(&state.binding, &headers, body).await {
        Ok(taken) => taken,
        Err(refused) => return into_response(finish(&state.binding, &req_headers, refused, asked)),
    };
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
    let mut options = AnswerOptions {
        raw: lines.is_none().then(|| raw_body.to_vec()),
        lines,
        frames: framed(&state.binding, Some(content_type))
            .map(|_| FrameSlot::new(state.config.live.clone())),
        live: live_slot(&state),
        stream: state
            .binding
            .stream
            .is_some()
            .then(|| StreamSlot::new(Arc::clone(&state.engine))),
        clock: Arc::clone(&state.config.clock),
        log: Arc::clone(&state.config.log),
        log_refusals: state.config.log_refusals,
        authenticate: state.config.authenticator.clone(),
        idempotency: state.config.idempotency.clone(),
        runs: state.config.runs.clone(),
        // The rate-limit key (an IPv6 caller by its /64), only where a limit may count.
        client_ip: caller
            .filter(|_| state.binding.rate_limit.is_some() || state.config.limits.is_some())
            .map(rate_limit_key),
        limits: state.config.limits.clone(),
        remote_ip: caller.map(|ip| ip.to_string()),
        url,
        inertia: state.config.inertia.clone(),
    };
    let ans = answer(&state.binding, &state.engine, &request, &options).await;
    if let Some(stream) = options.frames.as_ref().and_then(FrameSlot::take) {
        return stream_response(ans, Rest::Frames(Box::new(stream)), state, options);
    }
    if let Some(rest) = options.stream.as_ref().and_then(StreamSlot::take) {
        return stream_response(ans, Rest::Steps(Box::new(rest)), state, options);
    }
    if let Some(lines) = options.lines.take()
        && ans.status >= 400
        // Over HTTP/2 the answer has its own way back, whatever becomes of the body.
        && version < Version::HTTP_2
    {
        drain(lines.into_inner()).await;
    }
    match options.live.as_ref().and_then(LiveSlot::take) {
        Some(stream) => stream_response(ans, Rest::Live(Box::new(stream)), state, options),
        None => into_response(ans),
    }
}

/// What is still to be sent of an answer that goes on.
enum Rest {
    Live(Box<LiveStream>),
    Frames(Box<FrameStream>),
    Steps(Box<StepsStream>),
}

impl Rest {
    async fn next(&mut self, state: &RouteState, options: &AnswerOptions) -> Option<Vec<u8>> {
        let (binding, engine) = (&state.binding, &state.engine);
        match self {
            Self::Live(stream) => stream.next(binding, engine, options).await,
            Self::Frames(stream) => stream.next(binding, engine, options).await,
            Self::Steps(stream) => stream.next(binding, options).await,
        }
    }

    fn cut(&self) -> bool {
        match self {
            Self::Live(stream) => stream.cut(),
            Self::Frames(stream) => stream.cut(),
            Self::Steps(stream) => stream.cut(),
        }
    }
}

/// `ans`, whose body is the beginning of `stream`, with the rest sent as it comes. A client that
/// leaves drops the body, and with it the wait and any look under way.
fn stream_response(
    mut ans: HttpAnswer,
    stream: Rest,
    state: Arc<RouteState>,
    options: AnswerOptions,
) -> Response {
    let begun = ans.raw_body.replace(Vec::new()).unwrap_or_default();
    let begun = (!begun.is_empty()).then(|| Bytes::from(begun));
    let begun = futures::stream::iter(begun.map(Ok::<Bytes, std::io::Error>));
    let rest = futures::stream::unfold(Some((stream, state, options)), |going| async move {
        let (mut stream, state, options) = going?;
        let next = stream.next(&state, &options).await;
        match next {
            Some(bytes) => Some((Ok(Bytes::from(bytes)), Some((stream, state, options)))),
            None if stream.cut() => Some((Err(std::io::ErrorKind::Interrupted.into()), None)),
            None => None,
        }
    });
    let (mut parts, _) = into_response(ans).into_parts();
    parts.headers.remove(CONTENT_LENGTH);
    Response::from_parts(parts, Body::from_stream(begun.chain(rest)))
}

fn into_response(ans: HttpAnswer) -> Response {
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

/// The answer to a path no route has, as blok.json `defaults.errorBody` writes it there (a page of
/// the app's own stays) and counted by the limit of `rateLimits`: the 404 says what is left, and
/// becomes a 429 when nothing is.
pub async fn count_unrouted(
    (limits, engine, clock): (&NamedLimits, &Engine, &dyn Clock),
    (method, uri, headers): (&Method, &Uri, &HeaderMap),
    peer: Option<&ConnectInfo<SocketAddr>>,
    not_found: Response,
) -> Response {
    let request = HttpRequest {
        headers: build_headers_map(headers),
        ..HttpRequest::default()
    };
    let ip = caller_addr(peer, headers).map(rate_limit_key);
    let url = uri
        .path_and_query()
        .map_or_else(|| uri.path(), |p| p.as_str());
    let from = (url, ip.as_deref());
    // A 404 that came with a page keeps it.
    let kind = not_found.headers().get(CONTENT_TYPE);
    let bare = if kind.is_some_and(|v| v.as_bytes().starts_with(b"text/html")) {
        Value::Null
    } else {
        let message = format!("No route for {method} {}.", uri.path());
        json!({ "error": "not_found", "message": message })
    };
    let bare = HttpAnswer::json(404, bare);
    let counted = limits
        .unrouted(engine, &request, from, clock.now_ms(), bare)
        .await;
    match counted {
        Some(ans) if ans.body.is_null() => {
            let mut res = not_found;
            res.headers_mut().extend(
                into_response(ans)
                    .headers()
                    .iter()
                    .filter(|(k, _)| *k != CONTENT_TYPE)
                    .map(|(k, v)| (k.clone(), v.clone())),
            );
            res
        }
        Some(refused) => into_response(refused),
        None => not_found,
    }
}

/// The body as it arrives, for a route with `lines` or a request made of `frames`.
type Arriving = tokio::sync::Mutex<Box<dyn BodySource>>;

/// The body, expanded as it is read when it came with `Content-Encoding: gzip`: everything after
/// (the limits, the signature, the run) sees the body itself, and no header that says otherwise.
fn expanded(headers: &mut HeaderMap, body: Body) -> Body {
    let gzip = headers
        .get(CONTENT_ENCODING)
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"gzip"));
    if !gzip {
        return body;
    }
    headers.remove(CONTENT_ENCODING);
    headers.remove(CONTENT_LENGTH);
    let arriving = body.into_data_stream().map_err(std::io::Error::other);
    let mut plain = GzipDecoder::new(StreamReader::new(arriving));
    plain.multiple_members(true);
    Body::from_stream(ReaderStream::new(plain))
}

/// The whole body, at most the route's limit; or, for a route with `lines` and a request made of
/// `frames`, the body still to be read.
async fn take_body(
    binding: &HttpBinding,
    headers: &HeaderMap,
    body: Body,
) -> Result<(Bytes, Option<Arriving>), HttpAnswer> {
    let kind = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok());
    if binding.lines.is_some() || framed(binding, kind).is_some() {
        let source: Box<dyn BodySource> = Box::new(Chunks(body.into_data_stream()));
        return Ok((Bytes::new(), Some(Arriving::new(source))));
    }
    let max = binding.max_body_bytes.unwrap_or(MAX_BODY_BYTES);
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    let mut source = Chunks(body.into_data_stream());
    let mut whole = BytesMut::new();
    let mut fits = declared.is_none_or(|bytes| bytes <= max);
    while fits && let Some(next) = StreamExt::next(&mut source.0).await {
        let bytes = next.map_err(|err| broken_off(&err))?;
        fits = (whole.len() + bytes.len()) as u64 <= max;
        whole.extend_from_slice(&bytes);
    }
    if fits {
        return Ok((whole.freeze(), None));
    }
    drop(whole);
    drain(Box::new(source)).await;
    Err(too_large(max))
}

fn broken_off(err: &axum::Error) -> HttpAnswer {
    let message = format!("The body broke off before its end: {err}.");
    HttpAnswer::json(
        400,
        json!({ "error": "invalid_request", "message": message }),
    )
}

struct Chunks(BodyDataStream);

#[async_trait]
impl BodySource for Chunks {
    async fn next(&mut self) -> Option<Result<Vec<u8>, String>> {
        let chunk = StreamExt::next(&mut self.0).await?;
        Some(chunk.map(|b| b.to_vec()).map_err(|e| e.to_string()))
    }
}

/// Reads on a little after an early refusal: a connection closed on bytes nobody read is reset, and
/// the sender would see that instead of the answer.
async fn drain(mut source: Box<dyn BodySource>) {
    const MOST: usize = 16 * 1024 * 1024;
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        let mut read = 0;
        while let Some(Ok(bytes)) = source.next().await {
            read += bytes.len();
            if read > MOST {
                break;
            }
        }
    })
    .await;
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
    let pairs = raw.split('&').filter(|pair| !pair.is_empty());
    let fields = pairs.map(|pair| pair.split_once('=').unwrap_or((pair, "")));
    build_query_object(
        fields
            .map(|(k, v)| (pct_decode(k), pct_decode(v)))
            .collect(),
    )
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

/// A name that comes more than once is a list, in a query and in a form.
fn build_query_object(pairs: Vec<(String, String)>) -> Value {
    let mut map: Map<String, Value> = Map::new();
    for (k, v) in pairs {
        insert_or_append(&mut map, k, Value::String(v));
    }
    Value::Object(map)
}

/// The caller's address as the rate limiter picks it: the peer, or behind a proxy on a private
/// network the entry it added to `X-Forwarded-For` (every line of the header read, a port dropped).
pub fn caller_addr(peer: Option<&ConnectInfo<SocketAddr>>, headers: &HeaderMap) -> Option<IpAddr> {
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
