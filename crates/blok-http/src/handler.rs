//! HTTP request/response handling: signature check, declarative auth policy, status mapping.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use blok_domain::error::{
    CODE_INVALID_INPUT, CODE_INVALID_SIGNATURE, CODE_NOT_IMPLEMENTED, CODE_TIMEOUT,
    CODE_WORKER_LOST,
};
use blok_domain::{
    AuthMode, AuthPolicy, BlokError, ErrorBody, ErrorCause, ErrorFacts, HttpCors, HttpFrames,
    HttpLines, HttpLive, HttpMethod, HttpRefused, HttpStream, HttpTrigger, JsonSchema, PageProps,
    Principal, SignatureConfig, Workflow,
};
use blok_engine::{CallOptions, Clock, Engine, Logger, NoopLogger, RunJournal, SystemClock};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::cors;
use crate::credential::{CredentialError, credential_of, header_credential, verify_payer};
use crate::form::{self, FormBinding};
use crate::frames::{FrameSlot, answer_frames, framed};
use crate::idempotency::{IdempotencyKeys, IdempotencyPolicy, answer_once};
use crate::inertia::{self, Inertia};
use crate::limits::{Counted, NamedLimits, Payer};
use crate::lines::{BodySource, Taker, refusal};
use crate::live::{LiveSlot, answer_live};
use crate::rate_limit::{RateLimiter, limit};
use crate::signature::{header_first, verify_signature};
use crate::streamed::{StreamSlot, answer_streamed};

/// HTTP header value supporting either single string or repeated header array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum HeaderValue {
    Single(String),
    Multiple(Vec<String>),
}

impl HeaderValue {
    pub fn first(&self) -> Option<&str> {
        match self {
            Self::Single(s) => Some(s.as_str()),
            Self::Multiple(list) => list.first().map(String::as_str),
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            Self::Single(s) => Value::String(s.clone()),
            Self::Multiple(list) => Value::Array(list.iter().cloned().map(Value::String).collect()),
        }
    }
}

/// Framework-agnostic incoming HTTP request passed to `answer()`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HttpRequest {
    pub method: String,
    pub body: Value,
    pub query: Value,
    pub params: Value,
    pub headers: BTreeMap<String, HeaderValue>,
}

/// Framework-agnostic HTTP response returned by `answer()`.
#[derive(Debug, Clone, PartialEq)]
pub struct HttpAnswer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Value,
    pub raw_body: Option<Vec<u8>>,
    /// The workflow's own answer, which `errorBody` leaves as it is whatever its status.
    pub from_app: bool,
    /// The more precise error behind a host refusal, which only `errorBody` shows.
    pub cause: Option<Box<ErrorCause>>,
    /// The error's own data, which only `errorBody` shows (`${details}`).
    pub details: Option<Box<Value>>,
}

impl HttpAnswer {
    /// Builds a JSON response with no custom headers.
    pub const fn json(status: u16, body: Value) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body,
            raw_body: None,
            from_app: false,
            cause: None,
            details: None,
        }
    }
}

/// Resolved HTTP trigger binding for one workflow.
#[allow(clippy::struct_excessive_bools)] // each is one part of the request the workflow reads
#[derive(Debug, Clone)]
pub struct HttpBinding {
    pub workflow_id: String,
    pub method: HttpMethod,
    pub path: String,
    /// The trigger's other routes, answered by this same binding.
    pub aliases: Vec<(HttpMethod, String)>,
    pub success: u16,
    pub status: BTreeMap<String, u16>,
    pub signature: Option<SignatureConfig>,
    /// `signature` with the secret a rotation replaced (`<NAME>_PREVIOUS`), accepted too.
    pub previous_signature: Option<SignatureConfig>,
    pub auth: Option<AuthPolicy>,
    /// Replays answers by `Idempotency-Key` (ADR 0028).
    pub idempotency: Option<IdempotencyPolicy>,
    /// The route's limit per caller and its counters (ADR 0028).
    pub rate_limit: Option<Arc<RateLimiter>>,
    /// The query string's schema (`"query"` on the trigger).
    pub query: Option<JsonSchema>,
    /// The one content type a body may have (`"accept"` on the trigger), in lower case.
    pub accept: Option<String>,
    /// The request body's schema (`"body"` on the trigger).
    pub body: Option<JsonSchema>,
    /// The Inertia page this route renders and how its props load, for `request.wants`.
    pub page: Option<(String, PageProps)>,
    /// Whether the workflow reads `${request.ip}`: only then does the caller's address go into
    /// the run's input, which the journal stores (a route that never reads it keeps no IP).
    pub reads_ip: bool,
    /// Whether the workflow reads `${request.path}`, the path this request asked for.
    pub reads_path: bool,
    /// Whether the workflow reads `${request.rawQuery}`, the query string as it was written.
    pub reads_raw_query: bool,
    /// Whether the workflow reads `${request.rawBody}`: only then do the body's exact bytes go
    /// into the run's input, as text (a body that is not UTF-8 is refused with 400).
    pub reads_raw_body: bool,
    /// Whether the workflow reads `${request.rawBase64}`: the body's bytes in base64, of any kind.
    pub reads_raw_base64: bool,
    /// Reads the body line by line (`"lines"` on the trigger, ADR 0062).
    pub lines: Option<HttpLines>,
    /// Answers each message of a body while it is open (`"frames"` on the trigger, ADR 0067).
    pub frames: Option<HttpFrames>,
    /// The longest body the route takes (`"maxBodyBytes"`), when the trigger says.
    pub max_body_bytes: Option<u64>,
    /// Whether a request without a body is refused (`"requireBody"`).
    pub require_body: bool,
    /// Whether a page of any site may write to it (`"fromAnySite"`, BLOK-477): the run then sees
    /// nothing a browser sends by itself.
    pub from_any_site: bool,
    /// The shape of the route's errors on the wire (`"errorBody"`, BLOK-276).
    pub error_body: Option<ErrorBody>,
    /// Answers as its channels speak (`"live"` on the trigger, ADR 0064).
    pub live: Option<HttpLive>,
    /// Sends what its steps' nodes write while they work (`"stream"`, ADR 0071).
    pub stream: Option<HttpStream>,
    /// Hears of the requests refused before the workflow ran (`"refused"`, BLOK-386).
    pub refused: Option<HttpRefused>,
    /// Which other sites' pages may call (`"cors"` on the trigger, ADR 0065).
    pub cors: Option<HttpCors>,
    /// The page that asks for the body, served on GET (`"form"`, ADR 0080).
    pub form: Option<Box<FormBinding>>,
}

/// Host-provided authentication port (JWT, session cookie, `BetterAuth`, Clerk, etc.).
#[async_trait]
pub trait Authenticator: Send + Sync {
    async fn authenticate(&self, req: &HttpRequest) -> Option<Principal>;

    /// [`Self::authenticate`], failing when the credential cannot be checked right now (a store it
    /// needs is down): a route answers that with 503, not with 401, so no client signs out.
    async fn try_authenticate(&self, req: &HttpRequest) -> Result<Option<Principal>, BlokError> {
        Ok(self.authenticate(req).await)
    }

    /// Why the credential `req` carries signs no one in, for the log and the sign-in page (never
    /// the credential itself); `None` when it carries none, or when this host cannot tell.
    async fn refusal(&self, req: &HttpRequest) -> Option<&'static str> {
        let _ = req;
        None
    }

    /// Whether the token that signed `principal` in was revoked since (`jwt/revoke@1`), for a
    /// request that goes on for long. `false` when that cannot be told right now: a store that is
    /// down for a moment ends no connection.
    async fn revoked(&self, principal: &Principal) -> bool {
        let _ = principal;
        false
    }
}

/// Options supplied per request or per adapter mount.
pub struct AnswerOptions {
    pub raw: Option<Vec<u8>>,
    /// The body as it arrives, instead of `raw`, for a route with `lines` or a request made of
    /// `frames`.
    pub lines: Option<tokio::sync::Mutex<Box<dyn BodySource>>>,
    /// Where a request made of `frames` goes on.
    pub frames: Option<FrameSlot>,
    /// What a route with `live` listens to, and where its stream goes on.
    pub live: Option<LiveSlot>,
    /// Where the rest of the answer of a route with `stream` goes on.
    pub stream: Option<StreamSlot>,
    pub log: Arc<dyn Logger>,
    pub clock: Arc<dyn Clock>,
    pub authenticate: Option<Arc<dyn Authenticator>>,
    /// Where `Idempotency-Key` records live; routes with `idempotency` need it (ADR 0028).
    pub idempotency: Option<Arc<dyn IdempotencyKeys>>,
    /// The run journal: how a key whose request died learns how its run ended.
    pub runs: Option<Arc<dyn RunJournal>>,
    /// The limits of blok.json `rateLimits`, for a route without a `rateLimit` of its own.
    pub limits: Option<Arc<NamedLimits>>,
    /// The client's address, for `rateLimit` (see `rate_limit::client_ip`).
    pub client_ip: Option<String>,
    /// The client's whole address (see `rate_limit::client_addr`), the run's `request.ip`.
    pub remote_ip: Option<String>,
    /// The request's path and query (`/orders?page=2`), the `url` of an Inertia page.
    pub url: Option<String>,
    /// The app's Inertia shell and client build, for routes with `response.page`.
    pub inertia: Option<Arc<Inertia>>,
    /// Write one `log` line for each request answered with 4xx or 5xx (the `logging` module).
    pub log_refusals: bool,
}

impl std::fmt::Debug for AnswerOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnswerOptions")
            .field("has_raw", &self.raw.is_some())
            .field("has_authenticator", &self.authenticate.is_some())
            .field("has_idempotency", &self.idempotency.is_some())
            .field("client_ip", &self.client_ip)
            .finish_non_exhaustive()
    }
}

impl AnswerOptions {
    /// [`Authenticator::revoked`], of the host's own.
    pub(crate) async fn revoked(&self, principal: &Principal) -> bool {
        match &self.authenticate {
            Some(auth) => auth.revoked(principal).await,
            None => false,
        }
    }
}

impl Default for AnswerOptions {
    fn default() -> Self {
        Self {
            raw: None,
            lines: None,
            frames: None,
            live: None,
            stream: None,
            log: Arc::new(NoopLogger),
            clock: Arc::new(SystemClock),
            authenticate: None,
            idempotency: None,
            runs: None,
            limits: None,
            client_ip: None,
            remote_ip: None,
            url: None,
            inertia: None,
            log_refusals: false,
        }
    }
}

fn alias_routes(http: &HttpTrigger) -> Vec<(HttpMethod, String)> {
    http.routes()
        .skip(1)
        .map(|(method, path)| (method, path.to_owned()))
        .collect()
}

/// A trigger's signature check with its secret read from `env`, and the one with the secret a
/// rotation replaced, while `<NAME>_PREVIOUS` is set.
fn signatures(
    workflow_id: &str,
    http: &HttpTrigger,
    env: &BTreeMap<String, String>,
) -> Result<(Option<SignatureConfig>, Option<SignatureConfig>), String> {
    let signature = if let Some(sig) = &http.signature {
        let Some(secret) = env.get(&sig.secret).filter(|s| !s.is_empty()) else {
            return Err(format!(
                "{workflow_id} checks a signature with the secret in {}, and no such value was given. Pass it in `env`, for example `env: process.env`.",
                sig.secret
            ));
        };
        let mut resolved = sig.clone();
        resolved.secret.clone_from(secret);
        Some(resolved)
    } else {
        None
    };

    let previous_signature = http.signature.as_ref().and_then(|sig| {
        let secret = env.get(&format!("{}_PREVIOUS", sig.secret))?;
        (!secret.is_empty()).then(|| SignatureConfig {
            secret: secret.clone(),
            ..sig.clone()
        })
    });
    Ok((signature, previous_signature))
}

/// Extracts an `HttpBinding` from a workflow, resolving any webhook secret from `env` (fail-closed).
pub fn http_binding(
    workflow_id: &str,
    workflow: &Workflow,
    env: &BTreeMap<String, String>,
) -> Result<Option<HttpBinding>, String> {
    let Some(http) = workflow.trigger.as_ref().and_then(|t| t.http.as_ref()) else {
        return Ok(None);
    };
    let (signature, previous_signature) = signatures(workflow_id, http, env)?;
    let idempotency = http
        .idempotency
        .as_ref()
        .map(|i| {
            i.ttl_ms().map(|ttl_ms| IdempotencyPolicy {
                required: i.required,
                ttl_ms,
                cookie: i.cookie.clone(),
                retry_on: i.retry_on.clone(),
            })
        })
        .transpose()
        .map_err(|why| format!("{workflow_id}: {why}"))?
        .or_else(|| http.form.as_ref().map(|_| form::remembered()));
    let rate_limit = http
        .rate_limit
        .as_ref()
        .map(RateLimiter::new)
        .transpose()
        .map_err(|why| format!("{workflow_id}: {why}"))?
        .map(Arc::new);

    Ok(Some(HttpBinding {
        workflow_id: workflow_id.to_owned(),
        method: http.method,
        path: http.path.clone(),
        aliases: alias_routes(http),
        success: http.status.unwrap_or(200),
        status: http.errors.clone(),
        signature,
        previous_signature,
        auth: http.auth.clone(),
        idempotency,
        rate_limit,
        query: http.query.clone(),
        accept: http
            .accept
            .as_ref()
            .filter(|kind| *kind != "*/*")
            .map(|kind| kind.to_ascii_lowercase()),
        body: http.body.clone(),
        page: workflow
            .response
            .as_ref()
            .and_then(|r| Some((r.page.clone()?, r.props.clone()))),
        reads_ip: reads_request(workflow, "request.ip"),
        reads_path: reads_request(workflow, "request.path"),
        reads_raw_query: reads_request(workflow, "request.rawQuery"),
        reads_raw_body: reads_request(workflow, "request.rawBody"),
        reads_raw_base64: reads_request(workflow, "request.rawBase64"),
        lines: http.lines.clone(),
        frames: http.frames.clone(),
        max_body_bytes: http.max_body_bytes,
        require_body: http.require_body,
        from_any_site: http.from_any_site,
        error_body: http.error_body.clone(),
        live: http.live.clone(),
        stream: http.stream.clone(),
        refused: http.refused.clone(),
        cors: http.cors.clone(),
        form: FormBinding::of(http)
            .map_err(|why| format!("{workflow_id}: {why}"))?
            .map(Box::new),
    }))
}

impl HttpBinding {
    /// Every route this binding answers: the trigger's own, its aliases, and its form's pages.
    pub fn routes(&self) -> impl Iterator<Item = (HttpMethod, &str)> {
        let aliases = self.aliases.iter().map(|(m, path)| (*m, path.as_str()));
        let own = std::iter::once((self.method, self.path.as_str())).chain(aliases);
        let pages = own.clone().filter(|_| self.form.is_some());
        own.chain(pages.map(|(_, path)| (HttpMethod::Get, path)))
    }

    /// Whether a browser shows the answer to `request` as a page of its own.
    fn shows_page(&self, request: &HttpRequest) -> bool {
        let form = self.form.is_some();
        self.page.is_some()
            || (form && (form::asks_page(request) || form::by_browser(&request.headers)))
    }

    /// This binding, which hands the caller's address to its run when a workflow it calls reads
    /// it, however deep, and not only its own steps (BLOK-278).
    #[must_use]
    pub fn reading_for(mut self, workflows: &BTreeMap<&str, &Workflow>) -> Self {
        let mut todo = vec![self.workflow_id.clone()];
        todo.extend(self.lines.as_ref().map(|lines| lines.run.clone()));
        todo.extend(self.frames.as_ref().map(|frames| frames.run.clone()));
        todo.extend(self.refused.as_ref().map(|refused| refused.run.clone()));
        let mut seen = BTreeSet::new();
        while let Some(id) = todo.pop() {
            let Some((id, workflow)) = workflows.get_key_value(id.as_str()) else {
                continue;
            };
            if !seen.insert(*id) {
                continue;
            }
            if reads_request(workflow, "request.ip") {
                self.reads_ip = true;
                break;
            }
            todo.extend(blok_domain::referenced_units(&workflow.steps));
        }
        self
    }
}

/// True when any template or condition of the workflow names `field` (`request.ip`).
fn reads_request(workflow: &Workflow, field: &str) -> bool {
    serde_json::to_string(workflow).is_ok_and(|text| text.contains(field))
}

/// Fail-closed boot check: refuses startup if any HTTP route requires auth without an `Authenticator`.
pub fn validate_auth_bindings(
    bindings: &[HttpBinding],
    authenticator: Option<&Arc<dyn Authenticator>>,
) -> Result<(), String> {
    if authenticator.is_some() {
        return Ok(());
    }
    for binding in bindings {
        if binding
            .auth
            .as_ref()
            .is_some_and(|policy| policy.mode == AuthMode::Required && policy.verify.is_none())
        {
            return Err(format!(
                "{} ({} {}) requires authentication, but no Authenticator was configured on the HTTP adapter.",
                binding.workflow_id,
                binding.method.as_str(),
                binding.path
            ));
        }
    }
    Ok(())
}

/// A browser request that would sign in with a cookie, not a token: another site's page could
/// send it (CSRF), so a write is refused when it comes from another origin, as in a page app.
/// A request with a `Bearer` token signs in by that token alone (the authenticator never falls
/// back to the cookie), and no page on another site can make a browser send one. Any other
/// `Authorization` (`Basic` a browser keeps for the site) is as ambient as the cookie.
fn signs_in_by_cookie(request: &HttpRequest) -> bool {
    request.headers.contains_key("cookie") && bearer_token(request).is_none()
}

/// The token of an `Authorization: Bearer <token>` header.
pub(crate) fn bearer_token(request: &HttpRequest) -> Option<&str> {
    let header = crate::signature::header_first(&request.headers, "authorization")?;
    let (scheme, token) = header.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// True when `request` is a write that another site's page sent and that would sign in with the
/// browser's cookie (operator endpoints, the Studio API): refuse it with 403.
pub fn cross_site_cookie_write(request: &HttpRequest) -> bool {
    signs_in_by_cookie(request) && inertia::cross_origin(request).is_some()
}

/// As [`cross_site_cookie_write`], whatever the method: a WebSocket or stream that another site's
/// page opens with the browser's cookie would read what the signed-in user reads.
pub fn cross_site_cookie_use(request: &HttpRequest) -> bool {
    signs_in_by_cookie(request) && cross_site(request)
}

/// Whether another site's page sent the request, whatever its method.
pub fn cross_site(request: &HttpRequest) -> bool {
    let as_write = HttpRequest {
        method: "POST".to_owned(),
        headers: request.headers.clone(),
        ..HttpRequest::default()
    };
    inertia::cross_origin(&as_write).is_some()
}

/// `request` without what a browser sends by itself, whoever's page asked it to: the cookies, and
/// an `Authorization` that is no token a page wrote.
fn without_ambient(request: &HttpRequest) -> HttpRequest {
    let mut request = request.clone();
    if bearer_token(&request).is_none() {
        request.headers.remove("authorization");
    }
    request.headers.remove("cookie");
    request
}

/// Runs the workflow behind one HTTP route and translates the outcome into status + JSON body.
pub async fn answer(
    binding: &HttpBinding,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
) -> HttpAnswer {
    let hidden = binding.from_any_site.then(|| without_ambient(request));
    let request = hidden.as_ref().unwrap_or(request);
    let now;
    let binding = match asked_now(binding, engine, request).await {
        None => binding,
        Some(Ok(own)) => {
            now = own;
            &now
        }
        // Nothing to take now, such as a page answered before: its page says why.
        Some(Err(form)) if form::by_browser(&request.headers) => {
            return Box::pin(form_to_fill(binding, form, engine, request, options)).await;
        }
        Some(Err(_)) => {
            let body = json!({ "error": "no_form", "message": "Nothing is asked here now." });
            let ans = HttpAnswer::json(409, body);
            return finish_counted(binding, &request.headers, ans, Asked::of(options, None));
        }
    };
    match &binding.form {
        // Boxed: a plain request does not carry the room of what it does not use.
        Some(form) if form::asks_page(request) => {
            Box::pin(form_to_fill(binding, form, engine, request, options)).await
        }
        Some(form) if form::by_browser(&request.headers) => {
            let request = form::as_request(form, request);
            Box::pin(answer_shown(binding, engine, &request, options, Some(form))).await
        }
        _ => answer_shown(binding, engine, request, options, None).await,
    }
}

/// This binding with the form its node gives for a request that is sent (`form.from`), and the
/// schema of what it takes. The page that opens asks for itself, once it knows who opens it.
async fn asked_now<'a>(
    binding: &'a HttpBinding,
    engine: &Engine,
    request: &HttpRequest,
) -> Option<Result<HttpBinding, &'a FormBinding>> {
    let form = binding.form.as_ref()?;
    if form::asks_page(request) {
        return None;
    }
    let Ok((now, body)) = Box::pin(form.ask_now(engine, request)).await? else {
        return Some(Err(form));
    };
    Some(Ok(HttpBinding {
        form: Some(Box::new(now)),
        body: Some(body),
        ..binding.clone()
    }))
}

/// [`answer`], as the page a browser that filled `form` shows.
async fn answer_shown(
    binding: &HttpBinding,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
    form: Option<&FormBinding>,
) -> HttpAnswer {
    let seen = Seen::default();
    let ans = answer_checked(binding, engine, request, options, &seen).await;
    if options.log_refusals && ans.status >= 400 {
        log_refusal(binding, &ans, seen.caller.get(), options.log.as_ref());
    }
    let ans = match form {
        Some(form) => form::shown(form, request, ans),
        None => ans,
    };
    let asked = Asked::of(options, seen.counted.get());
    let ans = finish_counted(binding, &request.headers, ans, asked);
    if let (Some(hook), Some(code)) = (&binding.refused, seen.refused.get())
        && (400..500).contains(&ans.status)
    {
        let told =
            json!({ "status": ans.status, "code": code, "answer": ans.body, "body": request.body });
        // Boxed: a plain request does not carry the room of what it does not use.
        Box::pin(tell_refused(
            hook, told, binding, engine, request, options, &seen,
        ))
        .await;
    }
    ans
}

/// The page of a route's form, for a caller its `auth` lets in. Opening it spends the limit of its
/// path in blok.json `rateLimits`, and none of the route's own, which counts what is sent.
async fn form_to_fill(
    binding: &HttpBinding,
    form: &FormBinding,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
) -> HttpAnswer {
    if let Some(paused) = paused(binding, engine, request, options).await {
        let asked = Asked::of(options, None);
        return finish_counted(
            binding,
            &request.headers,
            form::no_form(form, paused),
            asked,
        );
    }
    let payer = OnceLock::new();
    let signed_in = check_auth(binding, engine, request, options, &payer).await;
    let payer = payer.into_inner().or_else(|| {
        let anonymous = signed_in.is_ok();
        anonymous.then(|| Payer::address(options.client_ip.as_deref()))
    });
    let counted = count_named(binding, engine, options, payer).await;
    let ans = match (counted.as_ref().and_then(Counted::refusal), signed_in) {
        (Some(limited), _) => {
            crate::guard_metrics::count(binding, "rate_limited");
            form::no_form(form, limited)
        }
        (None, Ok(_)) => match Box::pin(form.ask_now(engine, request)).await {
            None => form::blank(form),
            Some(Ok((now, _))) => form::blank(&now),
            Some(Err(instead)) => form.instead(instead, request),
        },
        (None, Err(why)) => {
            let ans = refused(why, binding, request, options).await;
            if ans.raw_body.is_some() || (300..400).contains(&ans.status) {
                ans
            } else {
                form::no_form(form, ans)
            }
        }
    };
    let asked = Asked::of(options, counted.as_ref());
    finish_counted(binding, &request.headers, ans, asked)
}

/// Runs the workflow that hears of a refused request. Whatever becomes of it, the caller's answer
/// stays: a failure is only logged.
async fn tell_refused(
    hook: &HttpRefused,
    told: Value,
    binding: &HttpBinding,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
    seen: &Seen,
) {
    let mut input = payload(binding, request, options);
    input["body"] = told;
    let call = CallOptions {
        auth: seen.principal.get().cloned(),
        caller_waits: true,
        started_by: Some("http"),
        ..CallOptions::default()
    };
    match engine.call_with_options(&hook.run, input, call).await {
        // One that waits for its next try is on its way.
        Err(err) if err.code != CODE_RUN_RETRYING => options.log.error(&format!(
            "refused request not taken by {} error={} workflow={}",
            hook.run, err.code, binding.workflow_id
        )),
        _ => {}
    }
}

/// What the guards learned of a request, for its answer and its log line.
#[derive(Default)]
struct Seen {
    /// The subject, once the request signed in.
    caller: OnceLock<String>,
    /// The caller, once the request signed in, for `refused`.
    principal: OnceLock<Principal>,
    /// The code the request was refused with before its workflow, for `refused`.
    refused: OnceLock<String>,
    /// What the limit of blok.json `rateLimits` at its path said.
    counted: OnceLock<Counted>,
}

impl Seen {
    fn signed_in(&self, binding: &HttpBinding, caller: Option<&Principal>) {
        let Some(caller) = caller else { return };
        let _ = self.caller.set(caller.subject.clone());
        if binding.refused.is_some() {
            let _ = self.principal.set(caller.clone());
        }
    }

    /// Notes that the host refuses the request with `ans`, before its workflow ran.
    fn refusing(&self, ans: HttpAnswer) -> HttpAnswer {
        let code = ans.body["error"].as_str().unwrap_or("refused");
        let _ = self.refused.set(code.to_owned());
        ans
    }
}

/// What the shape of an error says of the request that got it.
#[derive(Clone, Copy)]
pub(crate) struct Asked<'a> {
    pub(crate) url: Option<&'a str>,
    pub(crate) now_ms: u64,
    pub(crate) counted: Option<&'a Counted>,
}

impl<'a> Asked<'a> {
    pub(crate) fn of(options: &'a AnswerOptions, counted: Option<&'a Counted>) -> Self {
        Self {
            url: options.url.as_deref(),
            now_ms: options.clock.now_ms(),
            counted,
        }
    }
}

/// `ans` as it leaves the route: an error in the route's own shape, readable by the pages `cors`
/// lets in. An adapter that refuses a request for `url` before [`answer`] sends its refusal through here.
#[must_use]
pub fn finish(
    binding: &HttpBinding,
    headers: &BTreeMap<String, HeaderValue>,
    ans: HttpAnswer,
    (url, now_ms): (Option<&str>, u64),
) -> HttpAnswer {
    let asked = Asked {
        url,
        now_ms,
        counted: None,
    };
    let ans = match &binding.form {
        Some(form) if form::by_browser(headers) => form::shown(form, &HttpRequest::default(), ans),
        _ => ans,
    };
    finish_counted(binding, headers, ans, asked)
}

fn finish_counted(
    binding: &HttpBinding,
    headers: &BTreeMap<String, HeaderValue>,
    ans: HttpAnswer,
    asked: Asked<'_>,
) -> HttpAnswer {
    let mut ans = shape_error(binding, ans, asked);
    if let Some(counted) = asked.counted {
        counted.stamp(&mut ans);
    }
    if let Some(cors) = &binding.cors {
        cors::stamp(cors, headers, &mut ans);
    }
    keep_private(binding, &mut ans);
    ans
}

/// Keeps the answer of a route with `auth`, or one that sets a cookie, out of every cache on the
/// way, which could hand one person's answer to the next (BLOK-762). What the route says stays.
fn keep_private(binding: &HttpBinding, ans: &mut HttpAnswer) {
    let has = |name: &str| {
        ans.headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(name))
    };
    let signs_in = matches!(&binding.auth, Some(auth) if auth.mode != AuthMode::Public);
    if (signs_in || has("set-cookie")) && !has("cache-control") {
        let value = "private, no-store";
        ans.headers
            .push(("cache-control".to_owned(), value.to_owned()));
    }
}

/// `ans` as the route's `errorBody` writes it, when it is an error of the host's; the workflow's own
/// answer, a page and a redirect stay as they are.
#[must_use]
pub(crate) fn shape_error(binding: &HttpBinding, ans: HttpAnswer, asked: Asked<'_>) -> HttpAnswer {
    match &binding.error_body {
        Some(shape) => reshape(shape, ans, asked),
        None => ans,
    }
}

/// `ans` as `shape` writes it, when it is an error of the host's.
pub(crate) fn reshape(shape: &ErrorBody, mut ans: HttpAnswer, asked: Asked<'_>) -> HttpAnswer {
    if ans.status < 400 || ans.from_app || ans.raw_body.is_some() || !ans.body["error"].is_string()
    {
        return ans;
    }
    let retry_after = ans
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
        .map(|(_, value)| value.as_str());
    let facts = ErrorFacts {
        cause: ans.cause.as_deref(),
        details: ans.details.as_deref(),
        retry_after,
        allowance: asked.counted.map(|c| &c.allowance),
        url: asked.url,
        now_ms: asked.now_ms,
    };
    let out = shape.render(ans.status, &ans.body, facts);
    ans.raw_body = out.text().map(|text| text.as_bytes().to_vec());
    (ans.status, ans.body) = (out.status, out.body);
    let kind = out
        .content_type
        .map(|kind| ("content-type".to_owned(), kind));
    for (name, value) in out.headers.into_iter().chain(kind) {
        ans.headers.retain(|(n, _)| !n.eq_ignore_ascii_case(&name));
        ans.headers.push((name, value));
    }
    ans
}

/// One line for a request that got an error: the route as the workflow declares it (a real path
/// can carry a secret, like an invitation's token), the status, the error's code and who was
/// signed in. Never the message, the query, the headers or the body.
fn log_refusal(binding: &HttpBinding, ans: &HttpAnswer, caller: Option<&String>, log: &dyn Logger) {
    let code = ans.body["error"].as_str().unwrap_or("-");
    let line = format!(
        "refused {} {} status={} error={code} caller={} workflow={}",
        binding.method.as_str(),
        binding.path,
        ans.status,
        caller.map_or("-", String::as_str),
        binding.workflow_id,
    );
    if ans.status >= 500 {
        log.error(&line);
    } else {
        log.info(&line);
    }
}

/// The answer of a route whose workflow is paused: nothing is counted, kept or started.
async fn paused(
    binding: &HttpBinding,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
) -> Option<HttpAnswer> {
    let err = engine.refuse_paused(&binding.workflow_id).await.err()?;
    Some(failed(binding, &err, request, options, &Value::Null))
}

/// [`answer`] without its log line; `seen` gets what the guards learn.
async fn answer_checked(
    binding: &HttpBinding,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
    seen: &Seen,
) -> HttpAnswer {
    if let Some(paused) = paused(binding, engine, request, options).await {
        return paused;
    }
    // A page app takes writes from its own pages, and from the sites the route names.
    let lets_in = |cors| cors::lets_in(cors, &request.headers);
    let own_pages = options.inertia.is_some()
        && !binding.from_any_site
        && !binding.cors.as_ref().is_some_and(lets_in);
    if (own_pages || signs_in_by_cookie(request))
        && let Some(refused) = inertia::cross_origin(request)
    {
        return seen.refusing(refused);
    }
    if let Some(sig_err) = check_signature(binding, request, options) {
        return seen.refusing(sig_err);
    }
    match crate::webhook_once::delivery(binding, request, options) {
        // Boxed, as below: a plain request does not carry the room of what it does not use.
        Some(delivery) => {
            Box::pin(delivery.once(|| answer_verified(binding, engine, request, options, seen)))
                .await
        }
        None => answer_verified(binding, engine, request, options, seen).await,
    }
}

/// [`answer`] once the request came from a page allowed to send it and its signature checks out.
async fn answer_verified(
    binding: &HttpBinding,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
    seen: &Seen,
) -> HttpAnswer {
    let payer = OnceLock::new();
    let signed_in = check_auth(binding, engine, request, options, &payer).await;
    seen.signed_in(binding, signed_in.as_ref().ok().and_then(Option::as_ref));
    let payer = payer.into_inner().or_else(|| {
        let anonymous = signed_in.is_ok();
        anonymous.then(|| Payer::address(options.client_ip.as_deref()))
    });
    if let Some(counted) = count_named(binding, engine, options, payer).await {
        let refusal = counted.refusal();
        let _ = seen.counted.set(counted);
        if let Some(limited) = refusal {
            crate::guard_metrics::count(binding, "rate_limited");
            return limited;
        }
    }
    let principal = match signed_in {
        Ok(p) => p,
        Err(auth_err) => {
            return refused(seen.refusing(auth_err), binding, request, options).await;
        }
    };
    if let Some(limited) = limit(binding, engine, principal.as_ref(), options).await {
        crate::guard_metrics::count(binding, "rate_limited");
        return limited;
    }
    if let Err(refused) = check_content_type(binding, request, options) {
        return seen.refusing(refused);
    }
    if header_first(&request.headers, "precognition") == Some("true") {
        return precognition(binding, request);
    }
    if let Some(frames) = framed(binding, header_first(&request.headers, "content-type")) {
        return Box::pin(answer_frames(
            binding, frames, engine, request, options, principal,
        ))
        .await;
    }
    let checked = match check_raw_body(binding, options).and_then(|()| {
        let q = check_query(binding, request)?;
        check_body_sent(binding, request, options)?;
        let body = check_body(binding, q.as_ref().unwrap_or(request))
            .map_err(|refused| not_json(refused, request, options))?;
        Ok(body.or(q))
    }) {
        Ok(checked) => checked,
        Err(refused) => return invalid_form(seen.refusing(refused), request, options),
    };
    let request = checked.as_ref().unwrap_or(request);
    if binding.lines.is_some() {
        let took = take_lines(binding, engine, request, options, principal.as_ref());
        return match Box::pin(took).await {
            Ok(counted) => run_route(binding, engine, &counted, options, principal).await,
            Err(ended) => ended,
        };
    }
    if let Some(live) = &binding.live {
        // Boxed: a plain request does not carry the room of a wait.
        return Box::pin(answer_live(
            binding, live, engine, request, options, principal,
        ))
        .await;
    }
    run_route(binding, engine, request, options, principal).await
}

/// Counts the request by the limit of blok.json `rateLimits` at its path, unless the route has a
/// `rateLimit` of its own. Without a `payer` (no credential where one is required, or one that
/// could not be checked) nothing is counted.
async fn count_named(
    binding: &HttpBinding,
    engine: &Engine,
    options: &AnswerOptions,
    payer: Option<Payer>,
) -> Option<Counted> {
    let limits = options.limits.as_ref()?;
    if binding.rate_limit.is_some() {
        return None;
    }
    let url = options.url.as_deref().unwrap_or(&binding.path);
    let name = limits.at(url.split('?').next().unwrap_or(url))?;
    let now = options.clock.now_ms();
    limits.count(engine, name, &payer?, now).await
}

/// Runs the route's workflow for a request that passed every check, once per idempotency key.
async fn run_route(
    binding: &HttpBinding,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
    principal: Option<Principal>,
) -> HttpAnswer {
    if let Some(stream) = &binding.stream {
        return Box::pin(answer_streamed(
            binding, stream, engine, request, options, principal,
        ))
        .await;
    }
    if let Some(policy) = &binding.idempotency
        && let Some(ans) = Box::pin(answer_waited(
            binding,
            policy,
            engine,
            request,
            options,
            principal.as_ref(),
        ))
        .await
    {
        crate::guard_metrics::count_keyed(binding, &ans);
        return ans;
    }

    let auth = principal.as_ref().map_or(Value::Null, Principal::to_json);
    let call_opts = CallOptions {
        auth: principal,
        caller_waits: true,
        started_by: Some("http"),
        ..CallOptions::default()
    };
    let ans = match engine
        .call_with_options(
            &binding.workflow_id,
            payload(binding, request, options),
            call_opts,
        )
        .await
    {
        Ok(out) => respond(binding.success, out, request, options),
        Err(err) => failed(binding, &err, request, options, &auth),
    };
    match &options.inertia {
        Some(setup) => inertia::server_render(ans, setup, options.log.as_ref()).await,
        None => ans,
    }
}

/// [`answer_once`]; a browser whose form was sent twice waits a while for the first one's answer,
/// since what it shows is the answer to the second.
async fn answer_waited(
    binding: &HttpBinding,
    policy: &IdempotencyPolicy,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
    principal: Option<&Principal>,
) -> Option<HttpAnswer> {
    let once = || answer_once(binding, policy, engine, request, options, principal);
    let mut ans = once().await;
    if binding.form.is_none() || !form::by_browser(&request.headers) {
        return ans;
    }
    for _ in 0..form::LOOKS {
        let working = |ans: &HttpAnswer| ans.body["error"] == "idempotency_key_in_use";
        if !ans.as_ref().is_some_and(working) {
            break;
        }
        tokio::time::sleep(form::LOOK_EVERY).await;
        ans = once().await;
    }
    ans
}

/// Runs the lines of the body of a route with `lines`; the request its own workflow then gets.
async fn take_lines(
    binding: &HttpBinding,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
    principal: Option<&Principal>,
) -> Result<HttpRequest, HttpAnswer> {
    let Some(lines) = &binding.lines else {
        return Ok(request.clone());
    };
    let taker = Taker {
        binding,
        engine,
        request,
        options,
        principal,
    };
    taker.take(lines).await
}

/// A failed run's answer; on a page app, a form goes back with its errors and a page renders
/// the error page.
pub(crate) fn failed(
    binding: &HttpBinding,
    err: &BlokError,
    request: &HttpRequest,
    options: &AnswerOptions,
    auth: &Value,
) -> HttpAnswer {
    let ans = error_to_answer(binding, err, options);
    let Some(setup) = &options.inertia else {
        return ans;
    };
    let url = options.url.as_deref().unwrap_or("/");
    let log = options.log.as_ref();
    inertia::failed(
        ans,
        err,
        binding.page.as_ref(),
        request,
        (setup, url, auth),
        log,
    )
}

/// A request refused before its run: on a page app, a page route or Inertia visit goes to the
/// login page or renders the error page rather than getting the JSON refusal.
async fn refused(
    ans: HttpAnswer,
    binding: &HttpBinding,
    request: &HttpRequest,
    options: &AnswerOptions,
) -> HttpAnswer {
    let log = options.log.as_ref();
    // A route with `auth.verify` takes credentials of the app's own, which no session check knows.
    let sessions_only = binding.auth.as_ref().is_some_and(|a| a.verify.is_none());
    let refusal = match &options.authenticate {
        Some(authenticator) if ans.status == 401 && sessions_only => {
            authenticator.refusal(request).await
        }
        _ => None,
    };
    if let Some(why) = refusal {
        crate::sign_in::log_refusal(why, options.clock.now_ms(), log);
    }
    let Some(setup) = &options.inertia else {
        return ans;
    };
    let at = (
        setup.as_ref(),
        options.url.as_deref().unwrap_or("/"),
        refusal,
    );
    let ans = inertia::refused(ans, binding.shows_page(request), request, at, log);
    inertia::server_render(ans, setup, log).await
}

/// The run's `request`, with the caller's address as `ip`, the path asked for as `path`, the query
/// as it was written as `rawQuery` and the body's bytes as `rawBody` when they are known and the workflow reads them; a page route's also says which lazy props the
/// visit asks for.
pub(crate) fn payload(
    binding: &HttpBinding,
    request: &HttpRequest,
    options: &AnswerOptions,
) -> Value {
    let mut payload = build_request_payload(request);
    let Value::Object(map) = &mut payload else {
        return payload;
    };
    if binding.form.as_ref().is_some_and(|form| form.captcha()) {
        let answer = map["headers"]
            .as_object_mut()
            .and_then(|h| h.remove(form::CAPTCHA_SLOT));
        // Empty where none came, which no provider takes.
        map.insert("captcha".to_owned(), answer.unwrap_or_else(|| json!("")));
    }
    if let (Some(ip), true) = (&options.remote_ip, binding.reads_ip) {
        map.insert("ip".to_owned(), Value::String(ip.clone()));
    }
    if let Some(url) = &options.url {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        for (name, text, read) in [
            ("path", path, binding.reads_path),
            ("rawQuery", query, binding.reads_raw_query),
        ] {
            if read {
                map.insert(name.to_owned(), Value::String(text.to_owned()));
            }
        }
    }
    // `check_raw_body` refused a body that is not UTF-8 before the run.
    if let (Some(raw), true) = (&options.raw, binding.reads_raw_body) {
        let text = String::from_utf8_lossy(raw).into_owned();
        map.insert("rawBody".to_owned(), Value::String(text));
    }
    if let (Some(raw), true) = (&options.raw, binding.reads_raw_base64) {
        map.insert("rawBase64".to_owned(), Value::String(B64.encode(raw)));
    }
    if let (Some((component, props)), Value::Object(map)) = (&binding.page, &mut payload) {
        map.insert(
            "wants".to_owned(),
            inertia::wants(component, props, request),
        );
    }
    payload
}

/// The run's answer: a `redirect`, an Inertia `page` with the result as its props, or the result.
pub(crate) fn respond(
    success: u16,
    mut out: Value,
    request: &HttpRequest,
    options: &AnswerOptions,
) -> HttpAnswer {
    let redirect = take_http_field(&mut out, "redirect");
    let location = take_http_field(&mut out, "location");
    let page = take_http_field(&mut out, "page");
    let rules = take_http_object(&mut out, "props")
        .and_then(|v| serde_json::from_value::<PageProps>(Value::Object(v)).ok())
        .unwrap_or_default();
    let share = take_http_object(&mut out, "share");
    let flash = take_http_object(&mut out, "flash");
    let encrypt = take_http_bool(&mut out, "encryptHistory");
    let clear = take_http_bool(&mut out, "clearHistory") == Some(true);
    let mut ans = match unwrap_http_response(success, out) {
        Ok(ans) => ans,
        Err(broken) => return broken,
    };
    ans.from_app = true;
    let leaves = redirect.is_some() || location.is_some();
    let mut saved = Map::new();
    if let Some(flash) = flash {
        saved.insert("flash".to_owned(), Value::Object(flash));
    }
    if clear && leaves {
        saved.insert("clearHistory".to_owned(), Value::Bool(true));
    }
    if let (false, Some(setup)) = (saved.is_empty(), &options.inertia)
        && let Some(line) = setup.flash_cookie(&Value::Object(saved))
    {
        ans.headers.push(("Set-Cookie".to_owned(), line));
    }
    if let Some(to) = redirect {
        return inertia::redirect(ans.headers, &to, request);
    }
    if let Some(to) = location {
        return inertia::location(ans.headers, &to, request);
    }
    let Some(component) = page else {
        return ans;
    };
    let mut shared_keys = Vec::new();
    if let Some(shared) = share {
        if ans.body.is_null() {
            ans.body = json!({});
        }
        if let Value::Object(props) = &mut ans.body {
            for (name, value) in shared {
                shared_keys.push(name.clone());
                props.entry(name).or_insert(value);
            }
        }
    }
    let setup = options.inertia.clone().unwrap_or_default();
    let url = options.url.as_deref().unwrap_or("/");
    let at = inertia::Visit::of(request, &component)
        .with_shared(shared_keys)
        .with_history(encrypt, clear);
    inertia::page(ans, &at, &rules, url, &setup, options.log.as_ref())
}

fn take_http_object(out: &mut Value, key: &str) -> Option<Map<String, Value>> {
    match out.get_mut("$http")?.as_object_mut()?.remove(key)? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// The request's cookies by name.
pub(crate) fn request_cookies(request: &HttpRequest) -> Map<String, Value> {
    parse_cookies_map(&request.headers)
}

pub(crate) fn take_http_bool(out: &mut Value, key: &str) -> Option<bool> {
    out.get_mut("$http")?
        .as_object_mut()?
        .remove(key)?
        .as_bool()
}

fn take_http_field(out: &mut Value, key: &str) -> Option<String> {
    let http = out.get_mut("$http")?.as_object_mut()?;
    match http.remove(key)? {
        Value::String(text) => Some(text),
        _ => None,
    }
}

/// Unwraps optional `{ "$http": { "status"?, "headers"?, "body"? } }` response envelope so
/// workflows can emit `Set-Cookie`, `Location` (`302`), `204 No Content`, or raw arrays cleanly.
/// The body is `body` (JSON), `rawText` or `rawBase64` (bytes); an error for one that is not base64.
pub(crate) fn unwrap_http_response(
    default_status: u16,
    out: Value,
) -> Result<HttpAnswer, HttpAnswer> {
    if let Value::Object(mut map) = out {
        if let Some(Value::Object(mut env)) = map.remove("$http") {
            let status = env
                .get("status")
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
                .unwrap_or(default_status);
            let headers = extract_response_headers(env.remove("headers"));
            let raw_body = if let Some(Value::String(text)) = env.remove("rawText") {
                Some(text.into_bytes())
            } else if let Some(Value::String(b64)) = env.remove("rawBase64") {
                let bytes = B64.decode(b64).map_err(|why| {
                    let message = format!("The answer's \"rawBase64\" is not base64: {why}.");
                    HttpAnswer::json(
                        500,
                        json!({ "error": "invalid_output", "message": message }),
                    )
                })?;
                Some(bytes)
            } else {
                None
            };
            let body = env.remove("body").unwrap_or(Value::Null);
            return Ok(HttpAnswer {
                status,
                headers,
                body,
                from_app: false,
                cause: None,
                details: None,
                raw_body,
            });
        }
        return Ok(HttpAnswer::json(default_status, Value::Object(map)));
    }
    Ok(HttpAnswer::json(default_status, out))
}

fn extract_response_headers(raw: Option<Value>) -> Vec<(String, String)> {
    let Some(Value::Object(map)) = raw else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (k, v) in map {
        match v {
            Value::String(s) => out.push((k, s)),
            Value::Array(arr) => {
                for item in arr {
                    if let Value::String(s) = item {
                        out.push((k.clone(), s));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// A workflow's `request`: method, body, query, params, lowercased headers and cookies.
pub fn build_request_payload(request: &HttpRequest) -> Value {
    let mut req_obj = Map::new();
    req_obj.insert("method".to_owned(), Value::String(request.method.clone()));
    req_obj.insert("body".to_owned(), object_or_value(&request.body));
    req_obj.insert("query".to_owned(), object_or_value(&request.query));
    req_obj.insert("params".to_owned(), object_or_value(&request.params));
    let headers_obj: Map<String, Value> = request
        .headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.to_json()))
        .collect();
    let cookies_obj = parse_cookies_map(&request.headers);
    req_obj.insert("headers".to_owned(), Value::Object(headers_obj));
    req_obj.insert("cookies".to_owned(), Value::Object(cookies_obj));
    Value::Object(req_obj)
}

/// Parses RFC 6265 `Cookie` request headers into a `{ name: value }` map.
pub fn parse_cookie_header(raw: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for part in raw.split(';') {
        if let Some((k, v)) = part.split_once('=') {
            let name = k.trim();
            if !name.is_empty() {
                out.insert(name.to_owned(), v.trim().to_owned());
            }
        }
    }
    out
}

fn parse_cookies_map(headers: &BTreeMap<String, HeaderValue>) -> Map<String, Value> {
    let mut map = Map::new();
    if let Some(hv) = headers.get("cookie") {
        match hv {
            HeaderValue::Single(s) => {
                for (k, v) in parse_cookie_header(s) {
                    map.insert(k, Value::String(v));
                }
            }
            HeaderValue::Multiple(list) => {
                for s in list {
                    for (k, v) in parse_cookie_header(s) {
                        map.insert(k, Value::String(v));
                    }
                }
            }
        }
    }
    map
}

fn object_or_value(val: &Value) -> Value {
    if val.is_null() {
        Value::Object(Map::new())
    } else {
        val.clone()
    }
}

/// The engine's code for a durable run that failed a retryable step and was released to run again
/// later: the work is not lost, so the caller hears 202 with the run id, never a 500 it would retry.
pub(crate) use blok_engine::CODE_RUN_RETRYING;

pub(crate) fn error_to_answer(
    binding: &HttpBinding,
    err: &BlokError,
    options: &AnswerOptions,
) -> HttpAnswer {
    let details = || {
        err.extra
            .as_ref()
            .and_then(|ex| ex.details.clone())
            .unwrap_or_else(|| json!({}))
    };
    if err.code == blok_domain::CODE_WORKFLOW_SUSPENDED {
        let details = details();
        return HttpAnswer::json(
            202,
            json!({
                "status": "suspended",
                "runId": details.get("runId").cloned().unwrap_or(Value::Null),
                "wakeupAtMs": details.get("wakeupAtMs").cloned().unwrap_or(Value::Null),
            }),
        );
    }
    if err.code == CODE_RUN_RETRYING {
        let run_id = details().get("runId").cloned().unwrap_or(Value::Null);
        return HttpAnswer::json(202, json!({ "status": "retrying", "runId": run_id }));
    }
    let mapped = binding
        .status
        .get(&err.code)
        .copied()
        .or_else(|| default_http_status(&err.code));
    if err.is_account_trouble() {
        return account_answer(binding, err, mapped.unwrap_or(503), options);
    }
    if let Some(status) = mapped {
        let mut answer = HttpAnswer::json(
            status,
            json!({
                "error": err.code,
                "message": err.message,
                "node": err.node,
            }),
        );
        answer.details = err
            .extra
            .as_ref()
            .and_then(|ex| ex.details.clone())
            .map(Box::new);
        // As a refused body names its fields: an Inertia form gets it as `errors.<field>`.
        if let Some(field) = details().get("field").and_then(Value::as_str) {
            answer.body["fields"] = json!({ field: err.message });
        }
        // A fresh worker is up within milliseconds (ADR 0019): the caller may try again at once.
        if err.code == CODE_WORKER_LOST {
            answer
                .headers
                .push(("retry-after".to_owned(), "1".to_owned()));
        }
        answer
    } else {
        let (id, code, node) = (&binding.workflow_id, &err.code, &err.node);
        let line = format!("{id} failed with \"{code}\" at {node}: {}", err.told());
        options.log.error(&line);
        HttpAnswer::json(
            500,
            json!({
                "error": err.code,
                "message": "The server could not complete the request.",
            }),
        )
    }
}

/// A connected account that gives no token: whoever runs the app reads which one and the command
/// that connects it in the log, and the caller only that it is not their mistake (BLOK-499).
fn account_answer(
    binding: &HttpBinding,
    err: &BlokError,
    status: u16,
    options: &AnswerOptions,
) -> HttpAnswer {
    options.log.error(&format!(
        "{} failed with \"{}\": {}",
        binding.workflow_id,
        err.code,
        err.told()
    ));
    let message = if err.code == "account_unavailable" {
        "An outside service this needs is not answering. Try again in a moment."
    } else {
        "An account this needs is not connected. Whoever runs this app has to connect it."
    };
    let mut answer = HttpAnswer::json(status, json!({ "error": err.code, "message": message }));
    if let Some(ms) = err.retry_after_ms() {
        let seconds = ms.div_ceil(1_000).max(1);
        answer
            .headers
            .push(("retry-after".to_owned(), seconds.to_string()));
    }
    answer
}

/// The request with the query string its route's schema accepted (values typed as it declares,
/// defaults filled), `None` when the route has no schema; a query it refuses answers 400
/// `invalid_request`.
pub(crate) fn check_query(
    binding: &HttpBinding,
    request: &HttpRequest,
) -> Result<Option<HttpRequest>, HttpAnswer> {
    let Some(schema) = &binding.query else {
        return Ok(None);
    };
    let mut query = request.query.clone();
    blok_domain::coerce_text_fields(&mut query, schema);
    match blok_domain::validate_fields(schema, query) {
        Ok(query) => Ok(Some(HttpRequest {
            query,
            ..request.clone()
        })),
        Err(problems) => Err(HttpAnswer::json(400, refused_query(&problems))),
    }
}

/// The `invalid_request` of a query string, with each parameter's problem in `fields`.
fn refused_query(problems: &[(String, String)]) -> Value {
    let mut whys = Vec::new();
    let mut fields = Map::new();
    for (path, msg) in problems {
        if path.is_empty() {
            whys.push(msg.clone());
            fields.insert(path.clone(), json!(format!("The query string {msg}.")));
        } else {
            whys.push(format!("{path}: {msg}"));
            let said = format!("The {path} parameter {}.", form_wording(msg));
            fields.insert(path.clone(), json!(said));
        }
    }
    let message = format!("The query string {}", whys.join("; "));
    json!({ "error": CODE_INVALID_REQUEST, "message": message, "fields": fields })
}

/// The request with its query string and body as the route's schemas accepted them, `None` when
/// the route declares neither; the first refusal answers 400 `invalid_request`.
/// A route that reads `${request.rawBody}` gets the body's bytes as text, exactly: a body that is
/// not UTF-8 (which a signature could not be checked over as text) answers 400 before the run.
fn check_raw_body(binding: &HttpBinding, options: &AnswerOptions) -> Result<(), HttpAnswer> {
    let Some(raw) = options.raw.as_deref().filter(|_| binding.reads_raw_body) else {
        return Ok(());
    };
    if std::str::from_utf8(raw).is_ok() {
        return Ok(());
    }
    let message = "The body is not UTF-8 text, and this route reads it as ${request.rawBody}.";
    Err(HttpAnswer::json(
        400,
        json!({ "error": CODE_INVALID_REQUEST, "message": message }),
    ))
}

/// A body of another content type than the route's `accept` answers 415. One that names no type is
/// read as JSON, and `lines` and `frames` name their own types.
fn check_content_type(
    binding: &HttpBinding,
    request: &HttpRequest,
    options: &AnswerOptions,
) -> Result<(), HttpAnswer> {
    let sent = header_first(&request.headers, "content-type");
    let (Some(accept), Some(sent)) = (&binding.accept, sent) else {
        return Ok(());
    };
    let empty = options.raw.as_ref().map_or_else(
        || request.body.is_null() || request.body == json!({}),
        Vec::is_empty,
    );
    if empty || binding.lines.is_some() || framed(binding, Some(sent)).is_some() {
        return Ok(());
    }
    let kind = sent.split(';').next().unwrap_or_default().trim();
    let kind = kind.to_ascii_lowercase();
    let json_too =
        accept == "application/json" && kind.starts_with("application/") && kind.ends_with("+json");
    if kind == *accept || json_too {
        return Ok(());
    }
    Err(refusal(
        415,
        "unsupported_media_type",
        &format!("Send the body as {accept}."),
    ))
}

/// A request with no body, or whose body is `null`, on a route with `requireBody`.
fn check_body_sent(
    binding: &HttpBinding,
    request: &HttpRequest,
    options: &AnswerOptions,
) -> Result<(), HttpAnswer> {
    let none = request.body.is_null() || options.raw.as_ref().is_some_and(Vec::is_empty);
    if !(binding.require_body && none) {
        return Ok(());
    }
    let message = "The request has no body.";
    Err(HttpAnswer {
        details: None,
        cause: Some(Box::new(ErrorCause {
            code: "body_required".to_owned(),
            message: message.to_owned(),
        })),
        ..refusal(422, CODE_INVALID_REQUEST, message)
    })
}

/// The request with its body checked against the route's `body` schema (a form's text typed, its
/// defaults filled in). JSON is checked as it came: in a form an empty input is no value, in an API
/// `""` for a number is a mistake, and dropping it could turn "this amount" into "all of it"; a body it refuses answers 422 with each field's problem in `fields`.
fn check_body(
    binding: &HttpBinding,
    request: &HttpRequest,
) -> Result<Option<HttpRequest>, HttpAnswer> {
    let Some(schema) = &binding.body else {
        return Ok(None);
    };
    // A request with no body is checked as `{}`, so the schema's `required` fields are reported.
    let mut body = match &request.body {
        Value::Null => Value::Object(Map::new()),
        other => other.clone(),
    };
    if binding.accept.is_none() && inertia::from_form(request) {
        blok_domain::coerce_form_fields(&mut body, schema);
    }
    match check_fields(schema, body) {
        Ok(body) => Ok(Some(HttpRequest {
            body,
            ..request.clone()
        })),
        Err(refusal) => Err(HttpAnswer::json(422, refusal)),
    }
}

/// `body` as `schema` takes it, its defaults filled in; else the `invalid_request` that says what
/// is wrong with each field.
pub fn check_fields(schema: &JsonSchema, body: Value) -> Result<Value, Value> {
    blok_domain::validate_fields(schema, body).map_err(|problems| {
        let fields: Map<String, Value> = problems
            .iter()
            .map(|(path, msg)| (path.clone(), json!(field_message(path, msg))))
            .collect();
        let all: Vec<String> = problems
            .iter()
            .map(|(path, msg)| field_message(path, msg))
            .collect();
        json!({ "error": CODE_INVALID_REQUEST, "message": all.join(" "), "fields": fields })
    })
}

/// `refused`, a body its route's schema did not take, with its cause when the body was sent as JSON
/// and is not JSON (it then reached the schema as text).
fn not_json(refused: HttpAnswer, request: &HttpRequest, options: &AnswerOptions) -> HttpAnswer {
    let sent_as_json = header_first(&request.headers, "content-type")
        .is_some_and(|kind| kind.to_ascii_lowercase().contains("json"));
    let parses = |raw: &[u8]| serde_json::from_slice::<serde::de::IgnoredAny>(raw).is_ok();
    let cause = match options.raw.as_deref() {
        Some(raw) if sent_as_json && request.body.is_string() && !parses(raw) => {
            Some(Box::new(ErrorCause {
                code: "invalid_json".to_owned(),
                message: "The body is not valid JSON.".to_owned(),
            }))
        }
        _ => None,
    };
    HttpAnswer { cause, ..refused }
}

/// A Precognition request (`Precognition: true`, Inertia's live form validation): the body is
/// checked against the route's `body` schema and the workflow never runs. 204 with
/// `Precognition-Success` when it passes, else 422 with `errors`, each field's problem, narrowed
/// to `Precognition-Validate-Only` when the client names the fields it has touched.
fn precognition(binding: &HttpBinding, request: &HttpRequest) -> HttpAnswer {
    let only: Vec<&str> = header_first(&request.headers, "precognition-validate-only")
        .map(|list| {
            list.split(',')
                .map(str::trim)
                .filter(|f| !f.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut errors = match check_body(binding, request) {
        Err(refused) => match refused.body.get("fields") {
            Some(Value::Object(fields)) => fields.clone(),
            _ => Map::new(),
        },
        Ok(_) => Map::new(),
    };
    if !only.is_empty() {
        errors.retain(|field, _| only.iter().any(|o| *o == field));
    }
    let mut headers = vec![
        ("Precognition".to_owned(), "true".to_owned()),
        ("Vary".to_owned(), "Precognition".to_owned()),
    ];
    if errors.is_empty() {
        headers.push(("Precognition-Success".to_owned(), "true".to_owned()));
        return HttpAnswer {
            status: 204,
            headers,
            body: Value::Null,
            raw_body: Some(Vec::new()),
            from_app: false,
            cause: None,
            details: None,
        };
    }
    let message = errors
        .values()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(" ");
    HttpAnswer {
        status: 422,
        headers,
        body: json!({ "message": message, "errors": errors }),
        raw_body: None,
        from_app: false,
        cause: None,
        details: None,
    }
}

/// `The email field is required.`, from a schema problem at `email`.
fn field_message(path: &str, msg: &str) -> String {
    let msg = form_wording(msg);
    if path.is_empty() {
        format!("The body {msg}.")
    } else {
        format!("The {path} field {msg}.")
    }
}

/// A length rule as a form says it: an empty required field "is required".
fn form_wording(msg: &str) -> String {
    let count = |rest: &str| rest.parse::<usize>().ok();
    if let Some(min) = msg.strip_prefix("must have length >= ").and_then(count) {
        return if min <= 1 {
            "is required".to_owned()
        } else {
            format!("must be at least {min} characters")
        };
    }
    if let Some(max) = msg.strip_prefix("must have length <= ").and_then(count) {
        return format!("must be at most {max} characters");
    }
    msg.to_owned()
}

/// A request refused before its run: an Inertia form goes back with each field's problem as
/// `errors.<field>`, anything else gets the refusal.
fn invalid_form(ans: HttpAnswer, request: &HttpRequest, options: &AnswerOptions) -> HttpAnswer {
    match &options.inertia {
        Some(setup) => inertia::refused_form(ans, request, setup),
        None => ans,
    }
}

/// The code a request its route refuses before the workflow runs answers with.
pub const CODE_INVALID_REQUEST: &str = "invalid_request";

fn check_signature(
    binding: &HttpBinding,
    request: &HttpRequest,
    options: &AnswerOptions,
) -> Option<HttpAnswer> {
    let sig = binding.signature.as_ref()?;
    let Some(raw) = &options.raw else {
        options.log.error(&format!(
            "{} checks a signature, and the body as it arrived was gone before Blok saw the request. Mount Blok before anything that parses the body.",
            binding.workflow_id
        ));
        return Some(HttpAnswer::json(
            500,
            json!({
                "error": "unexpected",
                "message": "The server could not complete the request.",
            }),
        ));
    };
    let now = options.clock.now_ms();
    let signed = |sig: &SignatureConfig| verify_signature(sig, raw, &request.headers, now);
    if !signed(sig) && !binding.previous_signature.as_ref().is_some_and(signed) {
        crate::guard_metrics::count(binding, "invalid_signature");
        return Some(HttpAnswer::json(
            401,
            json!({
                "error": CODE_INVALID_SIGNATURE,
                "message": "The signature does not match.",
            }),
        ));
    }
    None
}

/// The answer to a credential the route's `auth.verify` did not accept; no run starts.
fn unverified(binding: &HttpBinding, why: CredentialError) -> HttpAnswer {
    let mut cause = None;
    let (status, code, message) = match why {
        CredentialError::Refused(of_node) => {
            crate::guard_metrics::count(binding, "credential_refused");
            cause = of_node.map(Box::new);
            (401, "unauthenticated", "The credential was refused.")
        }
        CredentialError::Unavailable => (
            503,
            "auth_unavailable",
            "The credential could not be checked. Try again.",
        ),
    };
    let body = json!({ "error": code, "message": message, "node": binding.workflow_id });
    HttpAnswer {
        cause,
        ..HttpAnswer::json(status, body)
    }
}

/// The caller, or the refusal of a request that may not go on; `payer` gets whose allowance it
/// spends, as far as its credential says.
async fn check_auth(
    binding: &HttpBinding,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
    payer: &OnceLock<Payer>,
) -> Result<Option<Principal>, HttpAnswer> {
    let Some(policy) = &binding.auth else {
        return Ok(None);
    };
    if policy.mode == AuthMode::Public {
        return Ok(None);
    }
    let by_header = header_credential(policy, request).is_some();
    let mut principal = match &options.authenticate {
        Some(authenticator) if !by_header => authenticator
            .try_authenticate(request)
            .await
            .map_err(|_| unverified(binding, CredentialError::Unavailable))?,
        _ => None,
    };
    let unknown = || credential_of(policy, request).map(Payer::credential);
    if let Some(p) = &principal {
        let _ = payer.set(Payer::principal(p));
    } else {
        match verify_payer(policy, engine, request, options.remote_ip.as_deref()).await {
            Ok(None) => {}
            Ok(Some((verified, pays))) => {
                let _ = payer.set(pays);
                principal = Some(verified);
            }
            Err(why) => {
                if matches!(why, CredentialError::Refused(_)) {
                    let _ = unknown().map(|pays| payer.set(pays));
                }
                return Err(unverified(binding, why));
            }
        }
    }

    let Some(principal) = principal else {
        if policy.mode == AuthMode::Required {
            let _ = unknown().map(|pays| payer.set(pays));
            return Err(HttpAnswer::json(
                401,
                json!({
                    "error": "unauthenticated",
                    "message": "Authentication is required.",
                    "node": binding.workflow_id,
                }),
            ));
        }
        return Ok(None);
    };

    if !principal.has_any_role(&policy.roles) || !principal.has_all_scopes(&policy.scopes) {
        return Err(HttpAnswer::json(
            403,
            json!({
                "error": "forbidden",
                "message": "Insufficient permissions.",
                "node": binding.workflow_id,
            }),
        ));
    }
    Ok(Some(principal))
}

fn default_http_status(code: &str) -> Option<u16> {
    match code {
        CODE_INVALID_INPUT => Some(400),
        CODE_NOT_IMPLEMENTED => Some(501),
        CODE_WORKER_LOST | blok_engine::CODE_WORKFLOW_PAUSED => Some(503),
        blok_domain::CODE_RUN_CANCELLED => Some(409),
        // A step past its contract's `timeoutMs`: the declared gateway timeout, never a bare 500.
        CODE_TIMEOUT | blok_domain::CODE_RUN_TIMEOUT => Some(504),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use blok_domain::{BlokError, ErrorCategory};

    use super::*;

    fn binding() -> HttpBinding {
        HttpBinding {
            workflow_id: "workflows/pay@1".to_owned(),
            method: HttpMethod::Post,
            path: "/pay".to_owned(),
            aliases: Vec::new(),
            success: 200,
            status: BTreeMap::new(),
            signature: None,
            previous_signature: None,
            auth: None,
            idempotency: None,
            rate_limit: None,
            query: None,
            accept: None,
            body: None,
            page: None,
            reads_ip: false,
            reads_path: false,
            reads_raw_query: false,
            reads_raw_body: false,
            reads_raw_base64: false,
            lines: None,
            frames: None,
            max_body_bytes: None,
            require_body: false,
            from_any_site: false,
            error_body: None,
            refused: None,
            cors: None,
            live: None,
            stream: None,
            form: None,
        }
    }

    /// A browser keeps `Basic` credentials for a site (a staging site behind a password) and
    /// sends them with another site's form post, next to the cookie: still a cookie write.
    #[test]
    fn only_a_bearer_token_lifts_the_cross_site_cookie_guard() {
        let write = |auth: Option<&str>| {
            let mut headers = BTreeMap::from([
                (
                    "cookie".to_owned(),
                    HeaderValue::Single("blok_session=t".to_owned()),
                ),
                (
                    "sec-fetch-site".to_owned(),
                    HeaderValue::Single("cross-site".to_owned()),
                ),
            ]);
            if let Some(auth) = auth {
                headers.insert(
                    "authorization".to_owned(),
                    HeaderValue::Single(auth.to_owned()),
                );
            }
            HttpRequest {
                method: "POST".to_owned(),
                headers,
                ..HttpRequest::default()
            }
        };
        assert!(cross_site_cookie_write(&write(None)));
        assert!(cross_site_cookie_write(&write(Some("Basic dXNlcjpwYXNz"))));
        assert!(cross_site_cookie_write(&write(Some("Bearer"))));
        assert!(!cross_site_cookie_write(&write(Some("Bearer eyJ.x.y"))));
        assert!(!cross_site_cookie_write(&write(Some("bearer eyJ.x.y"))));
    }

    #[test]
    fn the_callers_address_and_raw_body_enter_the_run_only_where_the_workflow_reads_them() {
        let request = HttpRequest {
            method: "POST".to_owned(),
            body: json!({ "offer": "off_1" }),
            query: json!({}),
            params: json!({}),
            headers: BTreeMap::new(),
        };
        let seen = AnswerOptions {
            remote_ip: Some("198.51.100.7".to_owned()),
            raw: Some(br#"{"offer":"off_1"}"#.to_vec()),
            ..AnswerOptions::default()
        };
        let quiet = payload(&binding(), &request, &seen);
        assert!(quiet.get("ip").is_none(), "{quiet}");
        assert!(quiet.get("rawBody").is_none(), "{quiet}");
        let wf = |inputs: Value| -> Workflow {
            serde_json::from_value(json!({
                "name": "who",
                "trigger": { "http": { "method": "POST", "path": "/who" } },
                "steps": [{ "name": "seen", "node": "test/echo@1", "inputs": inputs }]
            }))
            .unwrap()
        };
        let none = BTreeMap::new();
        let reads = http_binding("w@1", &wf(json!({ "ip": "${request.ip}" })), &none)
            .unwrap()
            .unwrap();
        assert!(reads.reads_ip);
        assert_eq!(payload(&reads, &request, &seen)["ip"], "198.51.100.7");
        let raw = http_binding("w@1", &wf(json!({ "r": "${request.rawBody}" })), &none)
            .unwrap()
            .unwrap();
        assert!(raw.reads_raw_body && !raw.reads_ip);
        let with_raw = payload(&raw, &request, &seen);
        assert_eq!(with_raw["rawBody"], r#"{"offer":"off_1"}"#);
        assert!(with_raw.get("ip").is_none(), "{with_raw}");
        let skips = http_binding("w@1", &wf(json!({ "o": "${request.body.offer}" })), &none)
            .unwrap()
            .unwrap();
        assert!(!skips.reads_ip && !skips.reads_raw_body);
    }

    #[test]
    fn a_query_its_route_refuses_is_400_before_the_run_and_defaults_fill_the_rest() {
        let request = |query: Value| HttpRequest {
            method: "GET".to_owned(),
            body: Value::Null,
            query,
            params: json!({}),
            headers: BTreeMap::new(),
        };
        assert!(matches!(
            check_query(&binding(), &request(json!({ "s": "x" }))),
            Ok(None)
        ));
        let mut route = binding();
        route.query = Some(
            serde_json::from_value(json!({ "type": "object", "properties": {
                "status": { "enum": ["", "paid"] },
                "page": { "type": "string", "default": "1" },
            }}))
            .unwrap(),
        );
        let Err(refused) = check_query(&route, &request(json!({ "status": "pago" }))) else {
            panic!("a status the schema lacks passed");
        };
        assert_eq!(
            (refused.status, &refused.body["error"]),
            (400, &json!("invalid_request"))
        );
        let said = &refused.body["fields"]["status"];
        assert!(said.as_str().unwrap().starts_with("The status parameter "));
        let message = refused.body["message"].as_str().unwrap();
        assert!(
            message.starts_with("The query string status: "),
            "{message}"
        );
        let Ok(Some(checked)) = check_query(&route, &request(json!({ "status": "paid" }))) else {
            panic!("a valid query was refused");
        };
        assert_eq!(checked.query, json!({ "status": "paid", "page": "1" }));
    }

    /// A refund with an empty amount once gave the whole sale back: the route read `""` as "no
    /// amount" (BLOK-332).
    #[test]
    fn json_is_checked_as_it_came_and_only_a_form_is_typed_from_text() {
        let mut route = binding();
        route.body = Some(
            serde_json::from_value(json!({ "type": "object", "properties": {
                "amount": { "type": "integer", "minimum": 1 },
                "tags": { "type": "array", "items": { "type": "string" } },
            }}))
            .unwrap(),
        );
        let request = |header: (&str, &str), body: &Value| HttpRequest {
            method: "POST".to_owned(),
            body: body.clone(),
            query: json!({}),
            params: json!({}),
            headers: BTreeMap::from([(
                header.0.to_owned(),
                HeaderValue::Single(header.1.to_owned()),
            )]),
        };
        let json_kind = ("content-type", "application/json");
        for bad in [
            json!(""),
            json!("100"),
            json!("0x64"),
            json!([100]),
            json!([]),
        ] {
            let body = json!({ "amount": bad });
            let Err(refused) = check_body(&route, &request(json_kind, &body)) else {
                panic!("{body} passed");
            };
            assert_eq!(refused.status, 422, "{body}");
            assert!(refused.body["fields"]["amount"].is_string(), "{body}");
        }
        assert!(check_body(&route, &request(json_kind, &json!({ "tags": "a" }))).is_err());

        for form in [
            ("content-type", "application/x-www-form-urlencoded"),
            ("content-type", "multipart/form-data; boundary=x"),
            ("x-inertia", "true"),
            ("precognition", "true"),
        ] {
            let typed = |body: Value| match check_body(&route, &request(form, &body)) {
                Ok(Some(checked)) => checked.body,
                _ => panic!("{form:?} refused {body}"),
            };
            assert_eq!(typed(json!({ "amount": "100" })), json!({ "amount": 100 }));
            assert_eq!(typed(json!({ "amount": "" })), json!({}));
        }
        route.accept = Some("application/json".to_owned());
        for page in [("x-inertia", "true"), ("precognition", "true")] {
            let empty = request(page, &json!({ "amount": "" }));
            assert!(check_body(&route, &empty).is_err(), "{page:?}");
        }
    }

    #[test]
    fn a_body_its_schema_refuses_answers_422_with_each_field() {
        let request = |body: Value| HttpRequest {
            method: "POST".to_owned(),
            body,
            query: json!({}),
            params: json!({}),
            headers: BTreeMap::new(),
        };
        assert!(matches!(
            check_body(&binding(), &request(json!({}))),
            Ok(None)
        ));
        let mut route = binding();
        route.body = Some(
            serde_json::from_value(json!({ "type": "object",
                "properties": {
                    "name": { "type": "string", "minLength": 1 },
                    "archived": { "type": "boolean", "default": false },
                },
                "required": ["name"],
                "additionalProperties": false,
            }))
            .unwrap(),
        );
        for bad in [
            Value::Null,
            json!({}),
            json!({ "name": 7 }),
            json!({ "name": "a", "owner": "x" }),
        ] {
            let Err(refused) = check_body(&route, &request(bad.clone())) else {
                panic!("{bad} passed");
            };
            assert_eq!(
                (refused.status, &refused.body["error"]),
                (422, &json!("invalid_request")),
                "{bad}"
            );
        }
        let Err(missing) = check_body(&route, &request(json!({}))) else {
            panic!("an empty body passed");
        };
        assert_eq!(
            missing.body["fields"]["name"],
            json!("The name field is required."),
            "{}",
            missing.body
        );
        let Ok(Some(checked)) = check_body(&route, &request(json!({ "name": "a" }))) else {
            panic!("a valid body was refused");
        };
        assert_eq!(checked.body, json!({ "name": "a", "archived": false }));
    }

    #[test]
    fn query_values_take_the_type_their_schema_declares_or_answer_400() {
        let request = |query: Value| HttpRequest {
            method: "GET".to_owned(),
            body: Value::Null,
            query,
            params: json!({}),
            headers: BTreeMap::new(),
        };
        let mut route = binding();
        route.query = Some(
            serde_json::from_value(json!({ "type": "object", "properties": {
                "page": { "type": "integer", "minimum": 1 },
                "min": { "type": "number" },
                "paid": { "type": "boolean" },
                "q": { "type": "string" },
            }}))
            .unwrap(),
        );
        let given = json!({ "page": "2", "min": "9.5", "paid": "true", "q": "7" });
        let Ok(Some(checked)) = check_query(&route, &request(given)) else {
            panic!("a query of numbers and a boolean was refused");
        };
        assert_eq!(
            checked.query,
            json!({ "page": 2, "min": 9.5, "paid": true, "q": "7" })
        );
        for bad in [
            json!({ "page": "two" }),
            json!({ "page": "1.5" }),
            json!({ "paid": "yes" }),
        ] {
            let Err(refused) = check_query(&route, &request(bad.clone())) else {
                panic!("{bad} passed");
            };
            assert_eq!(refused.status, 400, "{bad}");
            assert_eq!(refused.body["error"], "invalid_request");
        }
    }

    #[test]
    fn a_lost_worker_is_503_with_retry_after() {
        let err = BlokError::new(
            CODE_WORKER_LOST,
            "worker pid 7 was killed by signal 9",
            "pay/charge@1",
            ErrorCategory::Dependency,
        );
        let ans = error_to_answer(&binding(), &err, &AnswerOptions::default());
        assert_eq!(ans.status, 503);
        assert_eq!(
            ans.headers,
            vec![("retry-after".to_owned(), "1".to_owned())]
        );
        assert_eq!(ans.body["error"], CODE_WORKER_LOST);
    }

    #[test]
    fn an_account_that_gives_no_token_is_503_and_tells_the_caller_no_command() {
        let failed = |code: &str| {
            let message = "Account \"mail\" is not connected. Run: blokctl connection connect mail";
            BlokError::new(
                code,
                message,
                "cli.connections",
                ErrorCategory::Configuration,
            )
        };
        for code in blok_domain::ACCOUNT_CODES {
            let ans = error_to_answer(&binding(), &failed(code), &AnswerOptions::default());
            assert_eq!((ans.status, &ans.body["error"]), (503, &json!(code)));
            let text = ans.body.to_string();
            assert!(
                !text.contains("blokctl") && !text.contains("mail"),
                "{text}"
            );
        }
        let mut mapped = binding();
        mapped
            .status
            .insert("account_not_connected".to_owned(), 409);
        let ans = error_to_answer(
            &mapped,
            &failed("account_not_connected"),
            &AnswerOptions::default(),
        );
        assert_eq!(ans.status, 409);
        let own = BlokError::business("account_refused", "Your bank refused it.", "bank/open@1");
        mapped.status.insert("account_refused".to_owned(), 422);
        let ans = error_to_answer(&mapped, &own, &AnswerOptions::default());
        assert_eq!(
            (ans.status, &ans.body["message"]),
            (422, &json!("Your bank refused it."))
        );
        let away = failed("account_unavailable").with_retry_after_ms(4_200);
        let ans = error_to_answer(&binding(), &away, &AnswerOptions::default());
        assert_eq!(ans.headers, [("retry-after".to_owned(), "5".to_owned())]);
    }

    #[test]
    fn a_run_released_for_a_retry_is_202_with_its_run_id() {
        let err = BlokError::new(
            CODE_RUN_RETRYING,
            "The run will be retried.",
            "workflows/pay@1",
            ErrorCategory::Dependency,
        )
        .with_details(json!({ "runId": "run_1" }));
        let ans = error_to_answer(&binding(), &err, &AnswerOptions::default());
        assert_eq!(
            (ans.status, ans.body),
            (202, json!({ "status": "retrying", "runId": "run_1" }))
        );
    }

    #[test]
    fn a_step_timeout_is_504_and_other_failures_keep_their_status() {
        let timeout = BlokError::timeout("pay/charge@1");
        let ans = error_to_answer(&binding(), &timeout, &AnswerOptions::default());
        assert_eq!(ans.status, 504);
        assert_eq!(ans.body["error"], "timeout");
        let unexpected = BlokError::unexpected("boom", "pay/charge@1");
        assert_eq!(
            error_to_answer(&binding(), &unexpected, &AnswerOptions::default()).status,
            500
        );
        let mut mapped = binding();
        mapped.status.insert("card_declined".to_owned(), 402);
        let declined = BlokError::business("card_declined", "Declined.", "pay/charge@1");
        assert_eq!(
            error_to_answer(&mapped, &declined, &AnswerOptions::default()).status,
            402
        );
    }
}
