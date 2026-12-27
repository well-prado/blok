//! `http/request@1`: one HTTP request. A 2xx returns `{status, headers, body}`; anything else
//! fails with what the receiver did: `http_refused` (a 4xx: it answered and did nothing),
//! `http_busy` (429, or 408 to a request that is safe to repeat: try later, after the answer's
//! `Retry-After` when it has one), `http_unreachable` (the request never
//! left) or `http_lost` (a timeout, a reset or a 5xx: it may have acted).
//!
//! A request that is not safe to repeat (POST or PATCH without `idempotencyHeader`) is sent only
//! on its step's first start (`ctx.stepStarts`), and a lost one is not retried; a start that ended
//! `http_busy` or `http_unreachable` did nothing, so the retry sends (BLOK-259). With
//! `idempotencyHeader` the step's key goes in that header, so the receiver drops a repeat.
//! Secrets go in the optional connection `auth`, whose fields are sent as headers; never in
//! `headers`, which the run's journal keeps. A service that takes its key in the address gets it
//! with `"queryAuth": ["key"]`: those fields go in the query instead, and what the service answers
//! has them hidden (BLOK-484).
//!
//! `file` sends a file as the body, `form` a form with files, and `"answerAs": "file"` keeps the
//! answer as one, whatever its bytes are (BLOK-483; `request_parts`).
//!
//! A step that calls an address somebody else gave may say `"redirect": "error"` (a redirect then
//! fails with `http_refused`) and `maxBytes` (a longer answer fails with `http_too_large`).
//!
//! Another service of the project is named, not addressed: `"service": "payments", "path":
//! "/charges"` goes to that service's base URL (`BLOK_SERVICE_PAYMENTS_URL`, set by `blokctl dev`
//! and BLOK Cloud, else its `url` in `blok.json` `services`). Every request carries the run's
//! `traceparent` (unless the flow set one), so the service called joins the caller's trace.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, ConnectionRequirement, ErrorCategory, JsonSchema, NodeContract};
use serde_json::{Map, Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::{HttpCall, HttpClient, HttpFault, HttpReply, NodeHandler};
use crate::request_parts::{self, BadBody, Body, Hidden, MAX_FILE_BYTES};

pub const ID: &str = "http/request@1";
pub const CODE_REFUSED: &str = "http_refused";
pub const CODE_BUSY: &str = "http_busy";
pub const CODE_UNREACHABLE: &str = "http_unreachable";
pub const CODE_LOST: &str = "http_lost";
pub const CODE_TOO_LARGE: &str = "http_too_large";
/// The connection whose fields are sent as headers, or in the query (`queryAuth`).
const AUTH: &str = "auth";
/// The field a connected account gives its token in.
const ACCESS_TOKEN: &str = "accessToken";
const DEFAULT_TIMEOUT_MS: u64 = 30_000;

fn input_shape() -> JsonSchema {
    let s = JsonSchema::kind;
    let one_of = |values: [&str; 2]| {
        let mut shape = s("string").with_default(json!(values[0]));
        shape.enum_values = Some(values.map(Value::from).to_vec());
        shape
    };
    let mut max_bytes = s("integer");
    max_bytes.minimum = Some(1.0);
    let input = BTreeMap::from([
        ("method".to_owned(), s("string").with_default(json!("GET"))),
        ("url".to_owned(), s("string")),
        ("service".to_owned(), s("string")),
        ("path".to_owned(), s("string")),
        ("headers".to_owned(), s("object")),
        ("query".to_owned(), s("object")),
        (
            "queryAuth".to_owned(),
            JsonSchema::array(s("string")).with_description("Fields of the auth connection sent in the query instead of as headers, for a service that takes its key in the address."),
        ),
        ("body".to_owned(), JsonSchema::any()),
        (
            "file".to_owned(),
            s("object").with_description("A file sent as the whole body: { contentBase64, contentType?, filename? }, or one a route received in a form. Up to 10 MB."),
        ),
        (
            "form".to_owned(),
            s("object").with_description("The fields of a multipart form: a file as in file, anything else as text; a list repeats its field. Up to 10 MB in all."),
        ),
        (
            "answerAs".to_owned(),
            one_of(["text", "file"]).with_description("file: the body of a 2xx is { contentBase64, contentType, size, filename? }, up to maxBytes (10 MB without it)."),
        ),
        ("timeoutMs".to_owned(), s("integer")),
        ("redirect".to_owned(), one_of(["follow", "error"])),
        ("maxBytes".to_owned(), max_bytes),
        ("idempotencyHeader".to_owned(), s("string")),
    ]);
    JsonSchema::object(input, Vec::new()).closed()
}

pub fn contract() -> NodeContract {
    let s = JsonSchema::kind;
    let output = BTreeMap::from([
        ("status".to_owned(), s("integer")),
        ("headers".to_owned(), s("object")),
        ("body".to_owned(), JsonSchema::any()),
    ]);
    let required = output.keys().cloned().collect();
    let mut contract = NodeContract::new(
        ID,
        input_shape(),
        JsonSchema::object(output, required).closed(),
    );
    contract.effects = vec!["network".to_owned()];
    contract.errors = [
        CODE_REFUSED,
        CODE_BUSY,
        CODE_UNREACHABLE,
        CODE_LOST,
        CODE_TOO_LARGE,
    ]
    .map(str::to_owned)
    .to_vec();
    let sized = ["maxBytes", "answerAs", "file", "form"].map(str::to_owned);
    contract.error_inputs = BTreeMap::from([(CODE_TOO_LARGE.to_owned(), sized.to_vec())]);
    contract.nothing_done = vec![CODE_BUSY.to_owned(), CODE_UNREACHABLE.to_owned()];
    let auth = ConnectionRequirement {
        provider: "http".to_owned(),
        optional: true,
    };
    contract.connections = BTreeMap::from([(AUTH.to_owned(), auth)]);
    contract
}

/// Registered when the engine has an HTTP client (`blokctl dev` and `serve` give one).
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(Arc::new(RequestNode {
        contract: contract(),
        client: Arc::clone(deps.http.as_ref()?),
        services: Arc::clone(&deps.services),
    }))
}

struct RequestNode {
    contract: NodeContract,
    client: Arc<dyn HttpClient>,
    /// Base URL of each service by its key (`service_key`).
    services: Arc<BTreeMap<String, String>>,
}

/// The key a service is known by: `payments-api` and `payments_api` are `PAYMENTS_API`, as in
/// `BLOK_SERVICE_PAYMENTS_API_URL`.
pub fn service_key(name: &str) -> String {
    name.trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect()
}

/// The URL a step calls: `url`, or its `service`'s base URL joined with `path`. A step with
/// neither, or naming a service nobody configured, fails with `http_unreachable`, not retryable:
/// nothing left, and trying again changes nothing until the configuration does.
fn target_url(input: &Value, services: &BTreeMap<String, String>) -> Result<String, BlokError> {
    let text = |key: &str| input.get(key).and_then(Value::as_str);
    let Some(service) = text("service") else {
        return text("url").map(str::to_owned).ok_or_else(|| {
            let why = "Give the request a url, or the service it calls.";
            fail(CODE_UNREACHABLE, why, false)
        });
    };
    let Some(base) = services.get(&service_key(service)) else {
        let key = service_key(service);
        let why = format!(
            "No service \"{service}\" is known: set BLOK_SERVICE_{key}_URL, or its url in blok.json services."
        );
        return Err(fail(CODE_UNREACHABLE, &why, false));
    };
    let path = text("path").or_else(|| text("url")).unwrap_or_default();
    Ok(match (base.ends_with('/'), path.starts_with('/')) {
        (true, true) => format!("{base}{}", &path[1..]),
        (false, false) if !path.is_empty() => format!("{base}/{path}"),
        _ => format!("{base}{path}"),
    })
}

#[async_trait]
impl NodeHandler for RequestNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let url = target_url(&input, &self.services)?;
        let call = build_call(&input, url.clone(), ctx)?;
        let hidden = Hidden::new(&call.secret_query);
        let keyed = input.get("idempotencyHeader").is_some_and(Value::is_string);
        let repeatable =
            keyed || ["GET", "HEAD", "OPTIONS", "PUT", "DELETE"].contains(&&*call.method);
        if !repeatable && ctx.step_starts > 1 {
            let why = "An earlier start of this step may have sent this request, so it is not sent again; give it an idempotencyHeader to repeat it.";
            return Err(fail(CODE_LOST, why, false));
        }
        match self.client.send(call).await {
            Ok(reply) => {
                let file = as_file(&input).then_some(url.as_str());
                answer(&reply, repeatable, &hidden, file)
            }
            Err(HttpFault::NotSent(why)) => Err(fail(CODE_UNREACHABLE, &why, true)),
            Err(HttpFault::Lost(why)) => Err(fail(CODE_LOST, &why, repeatable)),
            Err(HttpFault::Refused(why)) => Err(fail(CODE_UNREACHABLE, &why, false)),
            Err(HttpFault::TooLarge(max)) => {
                let why = format!("The answer is over the {max} bytes the step takes (maxBytes).");
                Err(fail(CODE_TOO_LARGE, &why, false))
            }
        }
    }
}

/// Whether the step keeps a 2xx answer as a file.
fn as_file(input: &Value) -> bool {
    input.get("answerAs").and_then(Value::as_str) == Some("file")
}

/// The body to send; one that cannot be made fails before anything leaves.
fn body_of(input: &Value) -> Result<Option<Body>, BlokError> {
    request_parts::body(input).map_err(|bad| match bad {
        BadBody::TooLarge => {
            let why = format!("The files to send are over {MAX_FILE_BYTES} bytes.");
            fail(CODE_TOO_LARGE, &why, false)
        }
        BadBody::Wrong(why) => fail(CODE_UNREACHABLE, &why, false),
    })
}

type Pairs = Vec<(String, String)>;

/// The fields of the `auth` connection: those `queryAuth` names, for the query, and the rest, for
/// the headers. A name the connection does not have fails: the service would answer as if the
/// key were wrong. An account the host keeps signed in gives `accessToken`: it goes as a Bearer
/// token, and the account's other fields (an address, a user) stay out of the request.
fn credentials(input: &Value, ctx: &NodeContext) -> Result<(Pairs, Pairs), BlokError> {
    let mut headers = ctx.connections.get(AUTH).cloned().unwrap_or_default();
    let mut query = Vec::new();
    let named = input.get("queryAuth").and_then(Value::as_array);
    for name in named.into_iter().flatten().filter_map(Value::as_str) {
        let Some(value) = headers.remove(name) else {
            let why =
                format!("queryAuth names \"{name}\", which the auth connection does not have.");
            return Err(fail(CODE_UNREACHABLE, &why, false));
        };
        query.push((name.to_owned(), value));
    }
    if let Some(token) = headers.remove(ACCESS_TOKEN) {
        let bearer = ("authorization".to_owned(), format!("Bearer {token}"));
        return Ok((query, vec![bearer]));
    }
    Ok((query, headers.into_iter().collect()))
}

/// An object input as pairs of text, its nulls left out.
fn pairs(input: &Value, key: &str) -> Pairs {
    let map = input.get(key).and_then(Value::as_object);
    map.into_iter()
        .flatten()
        .filter(|(_, v)| !v.is_null())
        .map(|(k, v)| {
            let text = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
            (k.clone(), text)
        })
        .collect()
}

fn build_call(input: &Value, url: String, ctx: &NodeContext) -> Result<HttpCall, BlokError> {
    let (secret_query, secret_headers) = credentials(input, ctx)?;
    let mut headers = pairs(input, "headers");
    let secret_names = secret_headers.iter().map(|(k, _)| k.clone()).collect();
    headers.extend(secret_headers);
    // `ctx.stepKey` as handlers see it (`<runId>:<step path>`): the step path alone is the same
    // in every run, so a receiver would take each run's charge for a repeat of the first one.
    if let (Some(name), Some(key)) = (
        input.get("idempotencyHeader").and_then(Value::as_str),
        crate::stdlib_db::owner(ctx),
    ) {
        headers.push((name.to_owned(), key));
    }
    let has =
        |headers: &Pairs, name: &str| headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
    if let Some(parent) = &ctx.traceparent
        && !has(&headers, "traceparent")
    {
        headers.push(("traceparent".to_owned(), parent.clone()));
    }
    let body = body_of(input)?;
    if let Some(body) = &body {
        if body.own_kind {
            headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
        }
        if !has(&headers, "content-type") {
            headers.push(("content-type".to_owned(), body.kind.clone()));
        }
    }
    let text = |key: &str| input.get(key).and_then(Value::as_str);
    let number = |key: &str| input.get(key).and_then(Value::as_u64);
    Ok(HttpCall {
        method: text("method").unwrap_or("GET").to_ascii_uppercase(),
        url,
        query: pairs(input, "query"),
        secret_query,
        headers,
        secret_headers: secret_names,
        body: body.map(|body| body.bytes),
        timeout_ms: number("timeoutMs").unwrap_or(DEFAULT_TIMEOUT_MS),
        keep_redirect: text("redirect") == Some("error"),
        max_bytes: number("maxBytes").or_else(|| as_file(input).then_some(MAX_FILE_BYTES as u64)),
    })
}

/// A 2xx is the step's output, its body a file when the step asked `file_from` that address for
/// one; any other status is the failure it names.
fn answer(
    reply: &HttpReply,
    repeatable: bool,
    hidden: &Hidden,
    file_from: Option<&str>,
) -> Result<Value, BlokError> {
    let mut headers = Map::new();
    for (name, value) in &reply.headers {
        let joined = match headers.get(name).and_then(Value::as_str) {
            Some(before) => format!("{before}, {value}"),
            None => value.clone(),
        };
        headers.insert(name.clone(), Value::String(joined));
    }
    for value in headers.values_mut() {
        hidden.value(value);
    }
    let status = reply.status;
    if let (Some(url), 200..=299) = (file_from, status) {
        let file = request_parts::answer_file(&reply.body, &headers, url);
        return Ok(json!({ "status": status, "headers": headers, "body": file }));
    }
    let json = headers
        .get("content-type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.contains("json"));
    let mut body = match serde_json::from_slice(&reply.body) {
        _ if reply.body.is_empty() => Value::Null,
        Ok(parsed) if json => parsed,
        // Bytes that are not text are lost here: a step that wants them says answerAs file.
        _ => Value::String(String::from_utf8_lossy(&reply.body).into_owned()),
    };
    hidden.value(&mut body);
    let details = json!({ "status": status, "body": body });
    match status {
        200..=299 => Ok(json!({ "status": status, "headers": headers, "body": body })),
        // A 408 may follow work the receiver began (some answer it when their own processing
        // ran out of time), so only a request that is safe to repeat takes it for "try later".
        429 | 408 if status == 429 || repeatable => {
            let busy = fail(CODE_BUSY, &format!("HTTP {status}"), true).with_details(details);
            Err(match retry_after_ms(&headers) {
                Some(wait) => busy.with_retry_after_ms(wait),
                None => busy,
            })
        }
        408 => Err(fail(CODE_LOST, "HTTP 408", false).with_details(details)),
        300..=499 => {
            Err(fail(CODE_REFUSED, &format!("HTTP {status}"), false).with_details(details))
        }
        _ => Err(fail(CODE_LOST, &format!("HTTP {status}"), repeatable).with_details(details)),
    }
}

/// The answer's `Retry-After` in ms: a number of seconds (the form APIs send with a 429), or an
/// HTTP date, counted from the answer's own `Date` so the two clocks never meet (without a
/// `Date`, or with one already past it, the run's own backoff stands).
fn retry_after_ms(headers: &Map<String, Value>) -> Option<u64> {
    let said = headers.get("retry-after")?.as_str()?.trim();
    let Ok(seconds) = said.parse::<f64>() else {
        let until = http_date_ms(said)?;
        let sent = http_date_ms(headers.get("date")?.as_str()?.trim())?;
        return u64::try_from(until - sent).ok().filter(|wait| *wait > 0);
    };
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    // Whole ms, rounded up: a retry a moment early would be refused again.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some((seconds * 1_000.0).ceil().min(9.0e15) as u64)
}

/// An HTTP date (`Wed, 21 Oct 2026 07:28:00 GMT`) in unix ms.
fn http_date_ms(raw: &str) -> Option<i64> {
    let date = chrono::DateTime::parse_from_rfc2822(raw).ok()?;
    Some(date.timestamp_millis())
}

fn fail(code: &str, why: &str, retryable: bool) -> BlokError {
    BlokError::new(code, why, ID, ErrorCategory::Dependency).with_retryable(retryable)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::ports::NoopLogger;

    const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

    struct Fake {
        calls: Mutex<Vec<HttpCall>>,
        reply: Result<HttpReply, HttpFault>,
    }

    #[async_trait]
    impl HttpClient for Fake {
        async fn send(&self, call: HttpCall) -> Result<HttpReply, HttpFault> {
            self.calls
                .lock()
                .map(|mut c| c.push(call))
                .unwrap_or_default();
            self.reply.clone()
        }
    }

    #[allow(clippy::unnecessary_wraps)] // a fake reply, set beside fake faults
    fn reply(status: u16, kind: &str, body: &str) -> Result<HttpReply, HttpFault> {
        let headers = vec![("content-type".to_owned(), kind.to_owned())];
        Ok(HttpReply {
            status,
            headers,
            body: body.as_bytes().to_vec(),
        })
    }

    async fn run(
        fake: Result<HttpReply, HttpFault>,
        input: Value,
        starts: u32,
    ) -> (Result<Value, BlokError>, Vec<HttpCall>) {
        let client = Arc::new(Fake {
            calls: Mutex::new(Vec::new()),
            reply: fake,
        });
        let node = RequestNode {
            contract: contract(),
            client: Arc::clone(&client) as Arc<dyn HttpClient>,
            services: Arc::new(BTreeMap::from([(
                "PAYMENTS_API".to_owned(),
                "http://ca-shop-payments".to_owned(),
            )])),
        };
        let mut ctx = NodeContext::new(contract(), Arc::new(NoopLogger));
        // As the engine sets them: the run, and the step's path in it.
        ctx.run_id = Some("run1".to_owned());
        ctx.step_key = Some("charge".to_owned());
        ctx.traceparent = Some(PARENT.to_owned());
        ctx.step_starts = starts;
        ctx.connections.insert(
            AUTH.to_owned(),
            BTreeMap::from([("authorization".to_owned(), "Bearer s3cret".to_owned())]),
        );
        let out = node.run(input, &ctx).await;
        let calls = client.calls.lock().map(|c| c.clone()).unwrap_or_default();
        (out, calls)
    }

    #[tokio::test]
    async fn a_2xx_is_the_output_and_the_request_carries_query_headers_auth_and_key() {
        let input = json!({ "method": "post", "url": "https://psp.test/charges", "query": { "a": 1, "skip": null },
            "headers": { "x-tag": "t" }, "body": { "cents": 150 }, "idempotencyHeader": "Idempotency-Key" });
        let (out, calls) = run(reply(201, "application/json", r#"{"id":"ch_1"}"#), input, 1).await;
        let out = out.unwrap_or_else(|e| unreachable!("{e:?}"));
        assert_eq!(
            out,
            json!({ "status": 201, "headers": { "content-type": "application/json" }, "body": { "id": "ch_1" } })
        );
        let call = &calls[0];
        assert_eq!(
            (call.method.as_str(), call.query.clone()),
            ("POST", vec![("a".to_owned(), "1".to_owned())])
        );
        for header in [
            ("x-tag", "t"),
            ("authorization", "Bearer s3cret"),
            ("Idempotency-Key", "run1:charge"),
            ("content-type", "application/json"),
            ("traceparent", PARENT),
        ] {
            assert!(
                call.headers
                    .contains(&(header.0.to_owned(), header.1.to_owned())),
                "{header:?} not in {:?}",
                call.headers
            );
        }
        assert_eq!(call.body.as_deref(), Some(br#"{"cents":150}"#.as_slice()));
    }

    /// A connected account gives a token: it goes as a Bearer one, and the account's other fields
    /// stay here (BLOK-611).
    #[test]
    fn a_connected_account_sends_its_token_and_nothing_else() {
        let mut ctx = NodeContext::new(contract(), Arc::new(NoopLogger));
        let account = [("accessToken", "t0k3n"), ("realmId", "77"), ("key", "k")];
        let account = account.map(|(name, value)| (name.to_owned(), value.to_owned()));
        ctx.connections
            .insert(AUTH.to_owned(), BTreeMap::from(account));
        let pair = |name: &str, value: &str| vec![(name.to_owned(), value.to_owned())];
        let sent = credentials(&json!({ "queryAuth": ["key"] }), &ctx);
        let bearer = pair("authorization", "Bearer t0k3n");
        assert_eq!(sent.ok(), Some((pair("key", "k"), bearer)));
    }

    #[tokio::test]
    async fn each_failure_says_what_the_receiver_did_and_whether_to_retry() {
        let get = json!({ "url": "https://x.test" });
        let post = json!({ "method": "POST", "url": "https://x.test" });
        let cases = [
            (reply(404, "text/plain", "no"), &get, CODE_REFUSED, false),
            (reply(429, "text/plain", ""), &post, CODE_BUSY, true),
            // A 408 may follow work the receiver began: only a repeatable request tries again.
            (reply(408, "text/plain", ""), &get, CODE_BUSY, true),
            (reply(408, "text/plain", ""), &post, CODE_LOST, false),
            (reply(503, "text/plain", ""), &get, CODE_LOST, true),
            (reply(503, "text/plain", ""), &post, CODE_LOST, false),
            (
                Err(HttpFault::NotSent("refused".to_owned())),
                &post,
                CODE_UNREACHABLE,
                true,
            ),
            (
                Err(HttpFault::Lost("timeout".to_owned())),
                &post,
                CODE_LOST,
                false,
            ),
        ];
        for (fake, input, code, retryable) in cases {
            let (out, _) = run(fake, input.clone(), 1).await;
            let err = out
                .err()
                .unwrap_or_else(|| unreachable!("{input} succeeded"));
            assert_eq!(
                (err.code.as_str(), err.retryable),
                (code, retryable),
                "{input} {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_post_without_a_key_is_never_sent_twice() {
        let post = json!({ "method": "POST", "url": "https://x.test" });
        let (out, calls) = run(reply(200, "text/plain", "ok"), post.clone(), 2).await;
        assert_eq!(
            (out.map_err(|e| e.code), calls.len()),
            (Err(CODE_LOST.to_owned()), 0)
        );
        let mut keyed = post;
        keyed["idempotencyHeader"] = json!("Idempotency-Key");
        let (out, calls) = run(reply(200, "text/plain", "ok"), keyed, 2).await;
        assert_eq!(
            (out.map(|o| o["body"].clone()), calls.len()),
            (Ok(json!("ok")), 1)
        );
    }

    #[tokio::test]
    async fn a_429_carries_the_wait_the_receiver_asked_for() {
        let post = json!({ "method": "POST", "url": "https://x.test" });
        for (said, wait) in [
            (Some("120"), Some(120_000)),
            (Some("0.5"), Some(500)),
            // A date counts from the answer's own `Date`.
            (Some("Wed, 21 Oct 2026 07:28:00 GMT"), Some(90_000)),
            (Some("Wed, 21 Oct 2026 07:26:00 GMT"), None),
            (Some("someday"), None),
            (Some("-3"), None),
            (None, None),
        ] {
            let mut answer = reply(429, "text/plain", "").unwrap();
            let sent = "Wed, 21 Oct 2026 07:26:30 GMT".to_owned();
            answer.headers.push(("date".to_owned(), sent));
            if let Some(said) = said {
                let header = ("retry-after".to_owned(), said.to_owned());
                answer.headers.push(header);
            }
            let (out, _) = run(Ok(answer), post.clone(), 1).await;
            let err = out.unwrap_err();
            assert_eq!((err.code.as_str(), err.retry_after_ms()), (CODE_BUSY, wait));
            let details = err.extra.unwrap().details.unwrap();
            assert_eq!(details["status"], json!(429), "the answer stays beside it");
        }
        // A date with no `Date` beside it has nothing to count from.
        let mut answer = reply(429, "text/plain", "").unwrap();
        let until = "Wed, 21 Oct 2026 07:28:00 GMT".to_owned();
        answer.headers.push(("retry-after".to_owned(), until));
        let (out, _) = run(Ok(answer), post, 1).await;
        assert_eq!(out.unwrap_err().retry_after_ms(), None);
    }

    #[tokio::test]
    async fn a_service_is_called_by_name_and_joins_the_callers_trace() {
        let input = json!({ "method": "POST", "service": "payments-api", "path": "/charges",
            "idempotencyHeader": "Idempotency-Key" });
        let (out, calls) = run(reply(200, "application/json", "{}"), input, 1).await;
        assert!(out.is_ok(), "{out:?}");
        assert_eq!(calls[0].url, "http://ca-shop-payments/charges");
        assert!(
            calls[0]
                .headers
                .contains(&("traceparent".to_owned(), PARENT.to_owned()))
        );
        let own = json!({ "url": "https://x.test", "headers": { "Traceparent": "00-1-2-01" } });
        let (_, calls) = run(reply(200, "text/plain", ""), own, 1).await;
        let sent: Vec<_> = calls[0]
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("traceparent"))
            .collect();
        assert_eq!(sent.len(), 1, "the flow's own traceparent wins");
    }

    #[tokio::test]
    async fn a_file_answer_has_a_limit_of_its_own_and_a_refusal_stays_readable() {
        let get = json!({ "url": "https://x.test/a.pdf", "answerAs": "file" });
        let (out, calls) = run(reply(200, "application/pdf", "%PDF"), get.clone(), 1).await;
        assert_eq!(calls[0].max_bytes, Some(MAX_FILE_BYTES as u64));
        assert_eq!(
            out.map(|o| o["body"].clone()),
            Ok(
                json!({ "contentBase64": "JVBERg==", "contentType": "application/pdf", "size": 4,
                "filename": "a.pdf" })
            )
        );
        let mut small = get.clone();
        small["maxBytes"] = json!(9);
        let (out, calls) = run(Err(HttpFault::TooLarge(9)), small, 1).await;
        let code = out.map_err(|e| (e.code, e.retryable));
        assert_eq!(code, Err((CODE_TOO_LARGE.to_owned(), false)));
        assert_eq!(calls[0].max_bytes, Some(9));
        let (out, _) = run(reply(404, "application/json", r#"{"why":"gone"}"#), get, 1).await;
        let details = out.unwrap_err().extra.unwrap().details.unwrap();
        assert_eq!(details["body"], json!({ "why": "gone" }));
        let wrong =
            json!({ "method": "POST", "url": "https://x.test", "file": { "contentBase64": "%" } });
        let (out, calls) = run(reply(200, "text/plain", ""), wrong, 1).await;
        assert_eq!((out.is_err(), calls.len()), (true, 0), "nothing leaves");
    }

    #[tokio::test]
    async fn an_unknown_service_fails_before_anything_is_sent() {
        for input in [json!({ "service": "billing" }), json!({ "method": "GET" })] {
            let (out, calls) = run(reply(200, "text/plain", ""), input, 1).await;
            assert_eq!(
                (out.map_err(|e| (e.code, e.retryable)), calls.len()),
                (Err((CODE_UNREACHABLE.to_owned(), false)), 0)
            );
        }
        assert_eq!(service_key("payments-api"), "PAYMENTS_API");
    }
}
