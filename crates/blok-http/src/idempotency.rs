//! `Idempotency-Key` on http routes (ADR 0028). The first request with a key claims it and runs as
//! the run keyed by it; a retry with the same request gets the stored answer back, one with
//! another request 422, and one while the first still runs 409. Keys are scoped per route and per
//! caller, and live in a shared store, so a restart or another replica answers the same way.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use blok_domain::never_store::is_never_stored;
use blok_domain::{BlokError, CODE_LEASE_LOST, CODE_WORKFLOW_SUSPENDED, ErrorCategory, Principal};
use blok_engine::{CODE_RUN_KEY_BUSY, CallOptions, Engine, RunRecord, RunStatus};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::handler::{
    AnswerOptions, CODE_RUN_RETRYING, HttpAnswer, HttpBinding, HttpRequest, error_to_answer,
    respond,
};

/// The request header that names a request.
pub const IDEMPOTENCY_HEADER: &str = "idempotency-key";
/// Set on an answer that comes from the store instead of a new run.
pub const REPLAYED_HEADER: &str = "idempotent-replayed";
/// The first request's answer, of a workflow with `neverStore`, is known only to its caller.
pub const CODE_ANSWER_NOT_STORED: &str = "answer_not_stored";
/// How long a claim whose run has not started is left to its request before a retry takes it over.
pub const CLAIM_GRACE_MS: u64 = 60_000;
/// How long the 202 of an open run holds its key. `ttl` counts from the run's end: with it, a retry
/// a day into a longer run took the key again and started a second one (CORE-3). A year bounds the
/// row of a run nobody asks about any more.
const OPEN_RUN_MS: u64 = 365 * 24 * 60 * 60 * 1_000;

/// What a route's trigger asks: whether the header is required, and how long answers are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdempotencyPolicy {
    pub required: bool,
    pub ttl_ms: u64,
    /// The cookie whose value scopes an anonymous caller's keys.
    pub cookie: Option<String>,
    /// Error codes whose answer frees the key, so a retry with it runs again.
    pub retry_on: Vec<String>,
}

/// Where one key's record lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeySlot {
    pub workflow: String,
    /// The route, as `POST /checkout/:id/pay`.
    pub route: String,
    /// The client's key, then the caller's tenant and subject (or, for an anonymous caller of a route
    /// with `idempotency.cookie`, a hash of that cookie), each after a newline.
    pub key: String,
}

/// The records of idempotency keys: one text per slot, changed only when it still holds what the
/// caller read, so two requests or two replicas never both own a key.
#[async_trait]
pub trait IdempotencyKeys: Send + Sync {
    /// Stores `record` when the slot is empty or its record expired, and answers `None`; otherwise
    /// answers the record there.
    async fn claim(
        &self,
        slot: &KeySlot,
        record: &str,
        now_ms: u64,
    ) -> Result<Option<String>, BlokError>;

    /// Replaces `held` with `record`, kept until `expires_at_ms`; false if the slot changed.
    async fn settle(
        &self,
        slot: &KeySlot,
        held: &str,
        record: &str,
        expires_at_ms: u64,
    ) -> Result<bool, BlokError>;

    /// Empties the slot if it still holds `held`.
    async fn release(&self, slot: &KeySlot, held: &str) -> Result<bool, BlokError>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    /// SHA-256 of the request's params, query and body.
    hash: String,
    run_id: String,
    at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    answer: Option<StoredAnswer>,
    /// The 202 of a run that goes on (suspended, or released for a retry): replayed until it ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    interim: Option<StoredAnswer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredAnswer {
    status: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    headers: Vec<(String, String)>,
    body: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    raw: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    from_app: bool,
}

/// Fail-closed boot check: a route that keeps answers needs somewhere to keep them.
pub fn validate_idempotency_bindings(
    bindings: &[HttpBinding],
    has_store: bool,
) -> Result<(), String> {
    match bindings.iter().find(|b| b.idempotency.is_some()) {
        Some(b) if !has_store => Err(format!(
            "{} ({} {}) keeps Idempotency-Key answers, and the HTTP adapter was given no store for them.",
            b.workflow_id,
            b.method.as_str(),
            b.path
        )),
        _ => Ok(()),
    }
}

/// Answers a request on a route with `idempotency`; `None` when it carries no key and needs none.
pub(crate) async fn answer_once(
    binding: &HttpBinding,
    policy: &IdempotencyPolicy,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
    principal: Option<&Principal>,
) -> Option<HttpAnswer> {
    let Some(key) = request
        .headers
        .get(IDEMPOTENCY_HEADER)
        .and_then(|h| h.first())
    else {
        return policy.required.then(|| {
            refuse(
                400,
                "idempotency_key_required",
                "This route needs an Idempotency-Key header.",
            )
        });
    };
    if key.is_empty() || key.len() > 255 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Some(refuse(
            400,
            "idempotency_key_invalid",
            "An Idempotency-Key is 1 to 255 visible ASCII characters, without spaces.",
        ));
    }
    let Some(keys) = options.idempotency.as_deref() else {
        options.log.error(&format!(
            "{} keeps Idempotency-Key answers, and the HTTP adapter has no store for them.",
            binding.workflow_id
        ));
        return Some(unavailable());
    };
    let once = Once::new(
        binding, policy, engine, request, options, principal, keys, key,
    );
    Some(once.answer().await)
}

/// One keyed request on its way through.
struct Once<'a> {
    binding: &'a HttpBinding,
    policy: &'a IdempotencyPolicy,
    engine: &'a Engine,
    request: &'a HttpRequest,
    options: &'a AnswerOptions,
    principal: Option<&'a Principal>,
    keys: &'a dyn IdempotencyKeys,
    slot: KeySlot,
    run_key: String,
}

impl<'a> Once<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        binding: &'a HttpBinding,
        policy: &'a IdempotencyPolicy,
        engine: &'a Engine,
        request: &'a HttpRequest,
        options: &'a AnswerOptions,
        principal: Option<&'a Principal>,
        keys: &'a dyn IdempotencyKeys,
        key: &str,
    ) -> Self {
        let route = format!("{} {}", binding.method.as_str(), binding.path);
        let tenant = principal.and_then(|p| p.tenant_id.as_deref()).unwrap_or("");
        let session = policy
            .cookie
            .as_deref()
            .filter(|_| principal.is_none())
            .and_then(|name| {
                let cookies = crate::handler::request_cookies(request);
                let value = cookies.get(name)?.as_str()?;
                Some(format!("cookie:{}", sha256_hex(value.as_bytes())))
            });
        let subject =
            principal.map_or_else(|| session.as_deref().unwrap_or(""), |p| p.subject.as_str());
        Self {
            run_key: format!("{route} {key} {tenant}/{subject}"),
            slot: KeySlot {
                workflow: binding.workflow_id.clone(),
                route,
                key: format!("{key}\n{tenant}\n{subject}"),
            },
            binding,
            policy,
            engine,
            request,
            options,
            principal,
            keys,
        }
    }

    async fn answer(&self) -> HttpAnswer {
        let now = self.options.clock.now_ms();
        let fresh = Record {
            hash: fingerprint(self.request),
            run_id: new_run_id(now),
            at_ms: now,
            answer: None,
            interim: None,
        };
        let Ok(text) = serde_json::to_string(&fresh) else {
            return unavailable();
        };
        match self.keys.claim(&self.slot, &text, now).await {
            Ok(None) => self.run(&fresh, &text).await,
            Ok(Some(held)) => self.resume(&fresh.hash, &held).await,
            Err(err) => self.store_failed(&err),
        }
    }

    /// The key is taken: its answer, a conflict, or the run its claimant left behind.
    async fn resume(&self, hash: &str, held_text: &str) -> HttpAnswer {
        let Ok(held) = serde_json::from_str::<Record>(held_text) else {
            let err = BlokError::unexpected("Unreadable idempotency record.", "http.idempotency");
            return self.store_failed(&err);
        };
        if held.hash != hash {
            return refuse(
                422,
                "idempotency_key_reused",
                "This Idempotency-Key was sent with a different request.",
            );
        }
        if let Some(stored) = held.answer {
            return replayed(stored.into_answer());
        }
        match self.run_of(&held.run_id).await {
            Ok(Some(run)) if is_open(run.status) => match held.interim {
                Some(interim) => replayed(interim.into_answer()),
                None => in_flight(&held.run_id),
            },
            Ok(Some(run)) => {
                let ans = answer_of_run(self.binding, &run, self.request, self.options);
                let lost = run.output.as_ref().is_some_and(is_never_stored);
                let ans = self.to_keep(&ans, lost, &held.run_id);
                let failed = (run.status != RunStatus::Completed)
                    .then(|| error_of_text(run.error.as_deref()).code);
                let settled = self
                    .settle_or_free(&held, held_text, failed.as_deref(), &ans)
                    .await;
                if settled {
                    self.engine.forget_answer(&held.run_id).await;
                }
                replayed(ans)
            }
            Ok(None) if self.options.clock.now_ms() < held.at_ms + CLAIM_GRACE_MS => {
                in_flight(&held.run_id)
            }
            // Its claimant died before the run started; the same run id keeps two takers apart.
            Ok(None) => self.run(&held, held_text).await,
            Err(err) => self.store_failed(&err),
        }
    }

    /// Runs the workflow as the run `record` names, and keeps its answer once the run is over.
    async fn run(&self, record: &Record, text: &str) -> HttpAnswer {
        let kept = Arc::new(AtomicBool::new(false));
        let call = CallOptions {
            kept_secret: Some(Arc::clone(&kept)),
            auth: self.principal.cloned(),
            run_id: Some(record.run_id.clone()),
            run_key: Some(self.run_key.clone()),
            started_by: Some("http"),
            ..CallOptions::default()
        };
        let input = crate::handler::payload(self.binding, self.request, self.options);
        let outcome = self
            .engine
            .call_with_options(&self.binding.workflow_id, input, call)
            .await;
        match outcome {
            Ok(out) => {
                let ans = respond(self.binding.success, out, self.request, self.options);
                let kept_answer = self.to_keep(&ans, false, &record.run_id);
                let settled = self.settle(record, text, &kept_answer).await;
                if settled && kept.load(Ordering::Acquire) {
                    self.engine.forget_answer(&record.run_id).await;
                }
                ans
            }
            Err(err) if err.code == CODE_LEASE_LOST || err.code == CODE_RUN_KEY_BUSY => {
                in_flight(&record.run_id)
            }
            Err(err) => {
                let ans = error_to_answer(self.binding, &err, self.options);
                if err.code == CODE_WORKFLOW_SUSPENDED || err.code == CODE_RUN_RETRYING {
                    // The run goes on: its 202 is replayed until the run's own answer replaces it.
                    let interim = Some(StoredAnswer::of(&ans));
                    self.store(
                        Record {
                            interim,
                            ..record.clone()
                        },
                        text,
                        OPEN_RUN_MS,
                    )
                    .await;
                } else {
                    let kept_answer = self.to_keep(&ans, err.is_private(), &record.run_id);
                    self.after_error(record, text, &err.code, &kept_answer)
                        .await;
                    if kept.load(Ordering::Acquire) {
                        // Only the error answers again, never the steps.
                        self.engine.forget_answer(&record.run_id).await;
                    }
                }
                ans
            }
        }
    }

    /// The answer the key keeps: that there was one and its status, when what it says is stored
    /// nowhere (`neverStore`, ADR 0083).
    fn to_keep(&self, ans: &HttpAnswer, private: bool, run_id: &str) -> HttpAnswer {
        let plan = self.engine.plan(&self.binding.workflow_id);
        if !private && !plan.is_some_and(|plan| plan.answer_not_stored()) {
            return ans.clone();
        }
        HttpAnswer::json(
            409,
            json!({
                "error": CODE_ANSWER_NOT_STORED,
                "message": "The request with this Idempotency-Key ended, and its answer was not stored. It does not run again.",
                "status": ans.status,
                "runId": run_id,
            }),
        )
    }

    /// A failed run's answer is final; a run retried later keeps the key; nothing run frees it.
    async fn after_error(&self, record: &Record, text: &str, code: &str, ans: &HttpAnswer) {
        if self.options.runs.is_none() {
            self.settle_or_free(record, text, Some(code), ans).await;
            return;
        }
        match self.run_of(&record.run_id).await {
            Ok(Some(run)) if is_open(run.status) => {}
            Ok(Some(_)) => {
                self.settle_or_free(record, text, Some(code), ans).await;
            }
            Ok(None) => self.free(text).await,
            Err(err) => self.log_store(&err),
        }
    }

    /// Keeps the answer of a run that is over, unless it failed with a code of `retryOn`.
    async fn settle_or_free(
        &self,
        record: &Record,
        text: &str,
        code: Option<&str>,
        ans: &HttpAnswer,
    ) -> bool {
        if code.is_some_and(|code| self.policy.retry_on.iter().any(|c| c == code)) {
            self.free(text).await;
            return false;
        }
        self.settle(record, text, ans).await
    }

    async fn free(&self, text: &str) {
        if let Err(err) = self.keys.release(&self.slot, text).await {
            self.log_store(&err);
        }
    }

    /// Whether the key holds the answer now, so its run may forget it.
    async fn settle(&self, record: &Record, text: &str, ans: &HttpAnswer) -> bool {
        let answer = Some(StoredAnswer::of(ans));
        self.store(
            Record {
                answer,
                ..record.clone()
            },
            text,
            self.policy.ttl_ms,
        )
        .await
    }

    /// Replaces the record `text` with `next`, kept `keep_ms` from now.
    async fn store(&self, next: Record, text: &str, keep_ms: u64) -> bool {
        let Ok(next_text) = serde_json::to_string(&next) else {
            return false;
        };
        let expires = self.options.clock.now_ms().saturating_add(keep_ms);
        // A failed write loses nothing: a retry finds the run over and settles the key then.
        match self
            .keys
            .settle(&self.slot, text, &next_text, expires)
            .await
        {
            Ok(settled) => settled,
            Err(err) => {
                self.log_store(&err);
                false
            }
        }
    }

    async fn run_of(&self, run_id: &str) -> Result<Option<RunRecord>, BlokError> {
        match &self.options.runs {
            Some(runs) => runs.get_run(run_id).await,
            None => Ok(None),
        }
    }

    fn store_failed(&self, err: &BlokError) -> HttpAnswer {
        self.log_store(err);
        unavailable()
    }

    fn log_store(&self, err: &BlokError) {
        self.options.log.error(&format!(
            "{} could not keep its Idempotency-Key record: {err}",
            self.binding.workflow_id
        ));
    }
}

const fn is_open(status: RunStatus) -> bool {
    matches!(status, RunStatus::Running | RunStatus::Waiting)
}

/// The answer a run that is over would have given its request.
fn answer_of_run(
    binding: &HttpBinding,
    run: &RunRecord,
    request: &HttpRequest,
    options: &AnswerOptions,
) -> HttpAnswer {
    if run.status == RunStatus::Completed {
        let out = run.output.clone().unwrap_or(Value::Null);
        return respond(binding.success, out, request, options);
    }
    error_to_answer(binding, &error_of_text(run.error.as_deref()), options)
}

/// The journal keeps a run's error as `BlokError` displays it: `[code] (node): message`.
fn error_of_text(text: Option<&str>) -> BlokError {
    let parsed = text.and_then(|t| {
        let (code, rest) = t.strip_prefix('[')?.split_once("] (")?;
        let (node, message) = rest.split_once("): ")?;
        Some((code, node, message))
    });
    match parsed {
        Some((code, node, message)) => BlokError::new(code, message, node, ErrorCategory::Internal),
        None => BlokError::unexpected(text.unwrap_or("The run failed."), "http.idempotency"),
    }
}

impl StoredAnswer {
    fn of(ans: &HttpAnswer) -> Self {
        Self {
            status: ans.status,
            headers: ans.headers.clone(),
            body: ans.body.clone(),
            raw: ans.raw_body.as_ref().map(|raw| B64.encode(raw)),
            from_app: ans.from_app,
        }
    }

    fn into_answer(self) -> HttpAnswer {
        HttpAnswer {
            status: self.status,
            headers: self.headers,
            body: self.body,
            raw_body: self.raw.and_then(|b64| B64.decode(b64).ok()),
            from_app: self.from_app,
            cause: None,
            details: None,
        }
    }
}

/// SHA-256 of the request's params, query and body; JSON objects serialize with sorted keys, so
/// a client that reorders fields sends the same request.
fn fingerprint(request: &HttpRequest) -> String {
    let parts = [&request.params, &request.query, &request.body];
    let bytes = serde_json::to_vec(&parts).unwrap_or_default();
    sha256_hex(&bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, b| {
            hex.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
            hex.push(char::from(b"0123456789abcdef"[usize::from(b & 15)]));
            hex
        })
}

/// A run id unique across processes: time, 64 random bits per process (and per restore of its
/// memory), and a counter, its digits filled up so that ids of one millisecond sort as they came.
fn new_run_id(now_ms: u64) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!(
        "run_{now_ms}_{:016x}_{seq:010}",
        blok_engine::freeze().salt()
    )
}

fn replayed(mut ans: HttpAnswer) -> HttpAnswer {
    ans.headers
        .push((REPLAYED_HEADER.to_owned(), "true".to_owned()));
    ans
}

fn in_flight(run_id: &str) -> HttpAnswer {
    HttpAnswer {
        status: 409,
        headers: vec![("retry-after".to_owned(), "1".to_owned())],
        body: json!({
            "error": "idempotency_key_in_use",
            "message": "A request with this Idempotency-Key has not finished. Retry for its answer.",
            "runId": run_id,
        }),
        raw_body: None,
        from_app: false,
        cause: None,
        details: None,
    }
}

fn unavailable() -> HttpAnswer {
    HttpAnswer {
        status: 503,
        headers: vec![("retry-after".to_owned(), "1".to_owned())],
        body: json!({
            "error": "idempotency_unavailable",
            "message": "The server could not check the Idempotency-Key. Nothing ran; retry later.",
        }),
        raw_body: None,
        from_app: false,
        cause: None,
        details: None,
    }
}

fn refuse(status: u16, code: &str, message: &str) -> HttpAnswer {
    HttpAnswer::json(status, json!({ "error": code, "message": message }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_reordered_body_is_the_same_request() {
        let a = HttpRequest {
            body: serde_json::from_str(r#"{"amount":10,"currency":"BRL"}"#).unwrap(),
            ..HttpRequest::default()
        };
        let b = HttpRequest {
            body: serde_json::from_str(r#"{ "currency": "BRL", "amount": 10 }"#).unwrap(),
            ..HttpRequest::default()
        };
        assert_eq!(fingerprint(&a), fingerprint(&b));
        let c = HttpRequest {
            body: json!({ "amount": 11, "currency": "BRL" }),
            ..HttpRequest::default()
        };
        assert_ne!(fingerprint(&a), fingerprint(&c));
    }

    #[test]
    fn a_journal_error_reads_back_as_the_error() {
        let err = BlokError::new(
            "card_declined",
            "No funds: try again",
            "pay/charge@1",
            ErrorCategory::Internal,
        );
        let back = error_of_text(Some(&err.to_string()));
        assert_eq!(
            (
                back.code.as_str(),
                back.node.as_str(),
                back.message.as_str()
            ),
            ("card_declined", "pay/charge@1", "No funds: try again")
        );
        assert_eq!(error_of_text(Some("garbled")).code, "unexpected");
    }

    #[test]
    fn run_ids_do_not_repeat() {
        let ids: Vec<String> = (0..120).map(|_| new_run_id(1)).collect();
        assert!(ids.is_sorted_by(|a, b| a < b), "{ids:?}");
    }
}
