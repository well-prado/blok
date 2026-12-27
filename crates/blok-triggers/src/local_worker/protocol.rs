//! The lines the host writes to a worker and the frames it reads back (ADR 0019, ADR 0025).

use blok_domain::error::RETRY_AFTER_MS;
use blok_domain::{BlokError, ErrorCategory, KV_READ};
use blok_engine::streams_source::{CODE_SOURCE_LOST, SourceMessage};
use blok_engine::{
    CODE_CLIENT_CLOSED, CODE_KV_INVALID, CODE_KV_NOT_A_NUMBER, CODE_KV_UNAVAILABLE, CODE_SQL_BUSY,
    CODE_SQL_EXPECT_FAILED, KV_EFFECT, KvOp, NodeContext, ResolvedConnections, SqlResult,
    SqlStatement,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout};

use super::output::forward_user_output;
use super::telling::is_telling;

/// The longest line either side writes: a request over it is refused with `input_too_large`, a
/// frame over it is skipped and fails its request with `output_too_large` (ADR 0019).
pub(super) const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// The largest `err.details` a run keeps; over it the error stands without them (BLOK-394).
const MAX_DETAILS_BYTES: usize = 64 * 1024;
/// ASCII record separator that opens every protocol frame on a worker's stdout.
const FRAME_MARKER: u8 = 0x1e;
/// A request for no module, with id 0: every bootstrap answers it with an `invalid_handler` frame,
/// which proves the process speaks the protocol; a concurrent one echoes the id, and one whose
/// requests block their thread adds `"yields": "calls"` (ADR 0025).
const PROBE: &[u8] =
    b"{\"ctx\":{\"connections\":{},\"nodeId\":\"\",\"runId\":\"\"},\"id\":0,\"input\":{},\"module\":\"\"}\n";

/// The probe again, under request `id`: a health check of a worker that takes many at once.
pub(super) fn ping_request(id: u64) -> Value {
    serde_json::json!({
        "ctx": { "connections": {}, "nodeId": "", "runId": "" },
        "id": id,
        "input": {},
        "module": "",
    })
}

/// One request line, written straight from the borrowed input, its fields in key order.
#[derive(Debug, Serialize)]
pub(super) struct WorkerRequest<'a> {
    pub ctx: WorkerCtx<'a>,
    pub id: u64,
    pub input: &'a Value,
    pub module: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct WorkerCtx<'a> {
    pub connections: &'a ResolvedConnections,
    pub node_id: &'a str,
    pub run_id: Option<&'a str>,
    /// `<runId>:<step path>`, the same on every retry and replay of this step in this run: an
    /// idempotency key for the outside world (a PSP charge). None outside a run's step.
    pub step_key: Option<String>,
    /// The attempt running this step, from 1 (`NodeContext::attempt`).
    pub attempt: u32,
    /// How many times this step has started in its run, this call included
    /// (`NodeContext::step_starts`).
    pub step_starts: u32,
    /// The run's W3C `traceparent` (`NodeContext::traceparent`): a handler that calls another
    /// service sends it, so that service joins the run's trace (ADR 0031).
    pub traceparent: Option<&'a str>,
    /// Where a stream's source left off (`stream.source`, ADR 0061); absent for any other call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<&'a Value>,
    /// Whether `ctx.write` is lent to this call (ADR 0071): its bootstrap then puts the function
    /// here, and a handler tests for it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub write: bool,
    /// Now in unix ms: the bench's fixed instant (`NodeContext::now_ms`), else the host clock.
    /// A handler reads `ctx.now` instead of its language's clock so a test can fix the time.
    pub now: u64,
}

impl<'a> WorkerCtx<'a> {
    pub(super) fn of(ctx: &'a NodeContext) -> Self {
        let step_key = match (&ctx.run_id, &ctx.step_key) {
            (Some(run), Some(step)) => Some(format!("{run}:{step}")),
            _ => None,
        };
        Self {
            connections: &ctx.connections,
            node_id: &ctx.contract.id,
            run_id: ctx.run_id.as_deref(),
            step_key,
            attempt: ctx.attempt,
            step_starts: ctx.step_starts,
            traceparent: ctx.traceparent.as_deref(),
            cursor: ctx.source.as_ref().map(|feed| &feed.cursor),
            write: ctx.write.is_some(),
            now: ctx.now_ms.unwrap_or_else(host_now_ms),
        }
    }
}

fn host_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The host's answer to a worker's call, carrying the id of the request that made it.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub(super) enum CallReply {
    Done {
        id: u64,
        ok: bool,
        results: Vec<SqlResult>,
    },
    /// The answer of a `kv` call (ADR 0050).
    Kv { id: u64, ok: bool, value: Value },
    Refused {
        code: &'static str,
        id: u64,
        message: String,
        ok: bool,
    },
}

impl CallReply {
    pub(super) fn refused(id: u64, code: &'static str, message: String) -> Self {
        Self::Refused {
            code,
            id,
            message,
            ok: false,
        }
    }
}

/// A frame from a worker: a response, or a call (`"call": "sql"`) the host answers on stdin.
/// `id` is the request's; a one-at-a-time worker leaves it out.
#[derive(Debug, Deserialize)]
pub(super) struct WorkerResponse {
    pub id: Option<u64>,
    #[serde(default)]
    pub ok: bool,
    pub output: Option<Value>,
    pub code: Option<String>,
    pub message: Option<String>,
    /// With an error: how long the service asked to wait before the next try (BLOK-262). Any
    /// JSON, so a handler's odd value never breaks the frame; only a positive number counts.
    #[serde(default, rename = "retryAfterMs")]
    pub retry_after_ms: Option<Value>,
    /// With an error: what the handler said about it (`err.details`), read as `${error.details}`
    /// (BLOK-394). Only an object counts.
    pub details: Option<Value>,
    pub call: Option<String>,
    #[serde(default)]
    pub statements: Vec<SqlStatement>,
    /// A `kv` call's fields (ADR 0050): `op` and what it names. Plain fields, not a flattened
    /// struct: `flatten` would buffer every response's whole output before reading it. Any JSON
    /// where a handler chooses the value, so an odd one is refused instead of breaking the frame.
    pub op: Option<String>,
    pub key: Option<Value>,
    pub value: Option<Value>,
    #[serde(rename = "ttlMs")]
    pub ttl_ms: Option<Value>,
    pub by: Option<Value>,
    #[serde(default)]
    pub fresh: bool,
    pub channel: Option<Value>,
    pub payload: Option<Value>,
    /// A `deliver` call's messages and the cursor past them (ADR 0061).
    #[serde(default)]
    pub messages: Vec<SourceMessage>,
    pub cursor: Option<Value>,
    /// A `write` call's piece of the answer (ADR 0071).
    #[serde(default)]
    pub chunk: Value,
    /// A `log` call's line (ADR 0072), its text in `message`. Any JSON where a handler chooses the
    /// value, so an odd one never breaks the frame.
    pub level: Option<Value>,
    pub fields: Option<Value>,
    #[serde(default)]
    pub printed: bool,
    /// A `metric` call's (ADR 0072), its number in `value`.
    pub kind: Option<Value>,
    pub name: Option<Value>,
    pub labels: Option<Value>,
    /// In the probe's answer: `"calls"` when the worker takes more requests only at their calls.
    pub yields: Option<String>,
}

impl WorkerResponse {
    /// The `kv` call a frame asks for, or why none.
    fn kv_op(&self) -> Result<KvOp, String> {
        let key = || kv_name("key", self.key.as_ref());
        let ttl_ms = || {
            let whole = |ttl: &Value| {
                ttl.as_u64()
                    .ok_or_else(|| format!("a kv ttlMs is a whole number of ms from 1, not {ttl}"))
            };
            self.ttl_ms.as_ref().map(whole).transpose()
        };
        Ok(match self.op.as_deref() {
            Some("get") => KvOp::Get {
                key: key()?,
                fresh: self.fresh,
            },
            Some("set") => KvOp::Set {
                key: key()?,
                value: self.value.clone().unwrap_or(Value::Null),
                ttl_ms: ttl_ms()?,
            },
            Some("del") => KvOp::Del { key: key()? },
            Some("incr") => KvOp::Incr {
                key: key()?,
                by: match &self.by {
                    None => 1,
                    Some(by) => by
                        .as_i64()
                        .ok_or_else(|| format!("kv incr adds a whole number, not {by}"))?,
                },
                ttl_ms: ttl_ms()?,
            },
            Some("publish") => KvOp::Publish {
                channel: kv_name("channel", self.channel.as_ref())?,
                payload: self.payload.clone().unwrap_or(Value::Null),
            },
            other => return Err(format!("ctx.kv has no \"{}\" call", other.unwrap_or(""))),
        })
    }
}

/// A `kv` call's key or channel; an absent one is empty, which the store refuses.
fn kv_name(what: &str, name: Option<&Value>) -> Result<String, String> {
    match name {
        None => Ok(String::new()),
        Some(Value::String(name)) => Ok(name.clone()),
        Some(other) => Err(format!("a kv {what} is a text, not {other}")),
    }
}

/// How many requests a worker takes at once, from its answer to the probe (ADR 0025).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Takes {
    /// One at a time; its frames carry no id.
    One,
    /// Many, whatever they are doing: an event loop.
    Many,
    /// Another only while each of its requests waits on a call: a request holds its thread.
    AtCalls,
}

/// Round-trips the probe: whether the worker answered, and how many requests it takes at once.
pub(super) async fn probe(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    node_id: &str,
) -> Result<Takes, BlokError> {
    stdin
        .write_all(PROBE)
        .await
        .map_err(|e| BlokError::unexpected(format!("write worker stdin: {e}"), node_id))?;
    let Read::Frame(line, start) = read_frame(stdout)
        .await
        .map_err(|e| BlokError::unexpected(e, node_id))?
    else {
        return Err(BlokError::unexpected(
            "worker probe answer too large",
            node_id,
        ));
    };
    Ok(match parse_frame(&line[start..]) {
        Ok(frame) if frame.id == Some(0) && frame.yields.as_deref() == Some("calls") => {
            Takes::AtCalls
        }
        Ok(frame) if frame.id == Some(0) => Takes::Many,
        _ => Takes::One,
    })
}

pub(super) fn encode_line(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut json = serde_json::to_string(value).map_err(|e| format!("encode worker line: {e}"))?;
    // Node's readline also ends a line at U+2028/U+2029, which JSON leaves raw in strings.
    if json.contains(['\u{2028}', '\u{2029}']) {
        json = json
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
    }
    json.push('\n');
    Ok(json.into_bytes())
}

pub(super) fn parse_frame(bytes: &[u8]) -> Result<WorkerResponse, String> {
    serde_json::from_slice(bytes).map_err(|e| {
        let preview: String = String::from_utf8_lossy(bytes).chars().take(160).collect();
        format!("invalid worker JSON response ({e}): {preview}")
    })
}

/// What the next frame on a worker's stdout is.
pub(super) enum Read {
    /// A whole frame: the line, and where the frame starts in it.
    Frame(Vec<u8>, usize),
    /// A frame over `MAX_LINE_BYTES`, already skipped up to its newline.
    Oversized(Oversized),
}

/// A frame too large to read: its size, and what its first `MAX_LINE_BYTES` say about it.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Oversized {
    /// The request it belongs to, when its top-level `id` comes before the cut.
    pub id: Option<u64>,
    /// A call (`"call": ..`) rather than a response.
    pub call: bool,
    /// That call is a log line or a metric, which gets no reply.
    pub telling: bool,
    pub bytes: u64,
}

/// Reads stdout until the next protocol frame (`\x1e{..}\n`). Bytes before the marker are user
/// output (a stray `print`, native code writing to fd 1) and are forwarded to stderr, a line at
/// most `MAX_LINE_BYTES` at a time. A frame longer than that is skipped to its newline, so the
/// stream stays in step and the worker can serve the next request.
pub(super) async fn read_frame(stdout: &mut BufReader<ChildStdout>) -> Result<Read, String> {
    loop {
        let mut line_buf = Vec::new();
        let n = (&mut *stdout)
            .take(MAX_LINE_BYTES as u64)
            .read_until(b'\n', &mut line_buf)
            .await
            .map_err(|e| format!("read worker stdout: {e}"))?;
        if n == 0 {
            return Err("persistent worker exited before returning a response".to_owned());
        }
        let Some(marker) = line_buf.iter().position(|b| *b == FRAME_MARKER) else {
            forward_user_output(&line_buf, "");
            continue;
        };
        forward_user_output(&line_buf[..marker], "");
        if line_buf.last() == Some(&b'\n') {
            return Ok(Read::Frame(line_buf, marker + 1));
        }
        let head = frame_head(&line_buf[marker + 1..]);
        let rest = skip_line(stdout).await?;
        let bytes = (line_buf.len() - marker - 1) as u64 + rest.saturating_sub(1);
        return Ok(Read::Oversized(Oversized { bytes, ..head }));
    }
}

/// Discards stdout up to and including the next newline; returns how many bytes that was.
async fn skip_line(stdout: &mut BufReader<ChildStdout>) -> Result<u64, String> {
    let mut skipped = 0u64;
    loop {
        let buf = stdout
            .fill_buf()
            .await
            .map_err(|e| format!("read worker stdout: {e}"))?;
        if buf.is_empty() {
            return Err("persistent worker exited in the middle of a frame".to_owned());
        }
        let (n, done) = match buf.iter().position(|b| *b == b'\n') {
            Some(at) => (at + 1, true),
            None => (buf.len(), false),
        };
        stdout.consume(n);
        skipped += n as u64;
        if done {
            return Ok(skipped);
        }
    }
}

/// The top-level `id` and `call` keys of the start of a frame: every bootstrap writes them
/// before the output or the statements, so a frame cut short still names its request.
pub(super) fn frame_head(frame: &[u8]) -> Oversized {
    let mut head = Oversized::default();
    let (mut depth, mut in_str, mut escaped) = (0usize, false, false);
    let (mut start, mut key) = (0, 0..0);
    for (at, &byte) in frame.iter().enumerate() {
        if in_str {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_str = false;
                key = start..at;
            }
            continue;
        }
        match byte {
            b'"' => (in_str, start) = (true, at + 1),
            b'{' | b'[' => depth += 1,
            b'}' | b']' if depth <= 1 => break,
            b'}' | b']' => depth -= 1,
            b':' if depth == 1 => match &frame[key.clone()] {
                b"id" => head.id = leading_u64(&frame[at + 1..]),
                b"call" => {
                    head.call = true;
                    head.telling = leading_name(&frame[at + 1..]).is_some_and(is_telling);
                }
                _ => {}
            },
            _ => {}
        }
    }
    head
}

/// The short string a value opens with.
fn leading_name(bytes: &[u8]) -> Option<&str> {
    let text = bytes.trim_ascii_start().strip_prefix(b"\"")?;
    let end = text.iter().take(16).position(|b| *b == b'"')?;
    std::str::from_utf8(&text[..end]).ok()
}

fn leading_u64(bytes: &[u8]) -> Option<u64> {
    let bytes = bytes.trim_ascii_start();
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    std::str::from_utf8(&bytes[..digits]).ok()?.parse().ok()
}

/// What a response frame means for the step: its output, or the business error it carries.
pub(super) fn outcome(frame: WorkerResponse, ctx: &NodeContext) -> Result<Value, BlokError> {
    if frame.ok {
        return Ok(frame
            .output
            .unwrap_or_else(|| Value::Object(serde_json::Map::new())));
    }
    let code = frame
        .code
        .unwrap_or_else(|| "node_runtime_error".to_owned());
    let message = frame
        .message
        .unwrap_or_else(|| "local node handler failed".to_owned());
    if code == CODE_SQL_BUSY {
        // The host's own passing error, let through: retryable whatever the contract declares.
        let id = &ctx.contract.id;
        return Err(BlokError::new(code, message, id, ErrorCategory::Dependency));
    }
    let mut error = ctx.fail(&code, message);
    if let Some(Value::Object(mut details)) = frame.details {
        // The wait has a field of its own, checked below.
        details.remove(RETRY_AFTER_MS);
        let details = Value::Object(details);
        if serde_json::to_string(&details).is_ok_and(|text| text.len() <= MAX_DETAILS_BYTES) {
            error = error.with_details(details);
        }
    }
    // Only with a retryable error: a wait says nothing about an error that is not tried again.
    let wait = frame.retry_after_ms.as_ref().and_then(Value::as_f64);
    match wait {
        Some(ms) if error.retryable && ms.is_finite() && ms >= 1.0 => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let ms = ms.ceil().min(9.0e15) as u64;
            Err(error.with_retry_after_ms(ms))
        }
        _ => Err(error),
    }
}

/// Answers request `id`'s call frame. `ctx.sql` reaches the database only when the engine lent it,
/// that is when the node's contract declares `effects: ["db"]` (ADR 0020).
pub(super) async fn answer_call(frame: &WorkerResponse, ctx: &NodeContext, id: u64) -> CallReply {
    if frame.call.as_deref() == Some("kv") {
        return answer_kv(frame, ctx, id).await;
    }
    if frame.call.as_deref() == Some("stopped") {
        let stopped = ctx.stop.as_ref().is_some_and(blok_engine::StopFlag::is_up);
        return CallReply::Kv {
            id,
            ok: true,
            value: Value::from(stopped),
        };
    }
    if frame.call.as_deref() == Some("deliver") {
        return answer_deliver(frame, ctx, id).await;
    }
    if frame.call.as_deref() == Some("write") {
        return answer_write(frame, ctx, id).await;
    }
    if frame.call.as_deref() != Some("sql") {
        let call = frame.call.as_deref().unwrap_or_default();
        let message = format!("The Blok host has no \"{call}\" call.");
        return CallReply::refused(id, "unknown_call", message);
    }
    let Some(gateway) = &ctx.sql else {
        if ctx.contract.uses_db() {
            let message = "This Blok host has no database for ctx.sql.".to_owned();
            return CallReply::refused(id, "sql_unavailable", message);
        }
        let message = format!(
            "{} must declare effects: [\"db\"] in its contract to use ctx.sql ([\"db.read\"] to only read).",
            ctx.contract.id
        );
        return CallReply::refused(id, "capability_denied", message);
    };
    match gateway.run(&frame.statements).await {
        Ok(results) => CallReply::Done {
            id,
            ok: true,
            results,
        },
        // A failed `expect` is the handler's answer to give (ADR 0027); any other failure is
        // the database's, `sql_error` (ADR 0020).
        Err(err) if err.code == CODE_SQL_EXPECT_FAILED => {
            CallReply::refused(id, CODE_SQL_EXPECT_FAILED, err.message)
        }
        // A passing failure (no connection in time, a deadlock victim) is `sql_busy`, which a
        // durable run retries; any other is the statement's own, `sql_error`.
        Err(err) if err.retryable => CallReply::refused(id, CODE_SQL_BUSY, err.message),
        Err(err) => CallReply::refused(id, "sql_error", err.message),
    }
}

/// Answers a `kv` call: `ctx.kv` reaches the store only when the engine lent it, that is when the
/// node's contract declares `effects: ["kv"]` (`["kv.read"]` for `get`; ADR 0050).
async fn answer_kv(frame: &WorkerResponse, ctx: &NodeContext, id: u64) -> CallReply {
    let op = match frame.kv_op() {
        Ok(op) => op,
        Err(message) => return CallReply::refused(id, CODE_KV_INVALID, message),
    };
    let Some(store) = &ctx.kv else {
        if ctx
            .contract
            .effects
            .iter()
            .any(|e| e == KV_EFFECT || e == KV_READ)
        {
            let message = "This Blok host has no key-value store for ctx.kv.".to_owned();
            return CallReply::refused(id, CODE_KV_UNAVAILABLE, message);
        }
        let message = format!(
            "{} must declare effects: [\"kv\"] in its contract to use ctx.kv ([\"kv.read\"] to only read).",
            ctx.contract.id
        );
        return CallReply::refused(id, "capability_denied", message);
    };
    match store.call(op).await {
        Ok(value) => CallReply::Kv {
            id,
            ok: true,
            value,
        },
        Err(err) => CallReply::refused(id, kv_code(&err.code), err.message),
    }
}

/// Answers a `deliver` call once the messages are stored: only then may the node tell its broker.
async fn answer_deliver(frame: &WorkerResponse, ctx: &NodeContext, id: u64) -> CallReply {
    let Some(feed) = &ctx.source else {
        let message = format!(
            "ctx.deliver only works in a node that a `stream` trigger names as its \"source\"; {} was called another way.",
            ctx.contract.id
        );
        return CallReply::refused(id, "capability_denied", message);
    };
    match feed
        .sink
        .deliver(&frame.messages, frame.cursor.as_ref())
        .await
    {
        Ok(stored) => CallReply::Kv {
            id,
            ok: true,
            value: Value::from(stored),
        },
        Err(err) if err.code == CODE_SOURCE_LOST => {
            CallReply::refused(id, CODE_SOURCE_LOST, err.message)
        }
        Err(err) if err.retryable => CallReply::refused(id, CODE_SQL_BUSY, err.message),
        Err(err) => CallReply::refused(id, "deliver_failed", err.message),
    }
}

/// Answers a `write` call once there is room for the next piece, so a handler that awaits it goes
/// at its caller's pace.
async fn answer_write(frame: &WorkerResponse, ctx: &NodeContext, id: u64) -> CallReply {
    let Some(writer) = &ctx.write else {
        let message = format!(
            "Nobody listens to the pieces of {}: call ctx.write only when it is there, and declare \"writes\" in the contract.",
            ctx.contract.id
        );
        return CallReply::refused(id, "capability_denied", message);
    };
    match writer.write(frame.chunk.clone()).await {
        Ok(()) => CallReply::Kv {
            id,
            ok: true,
            value: Value::Null,
        },
        Err(err) if err.code == CODE_CLIENT_CLOSED => {
            CallReply::refused(id, CODE_CLIENT_CLOSED, err.message)
        }
        Err(err) => CallReply::refused(id, "invalid_output", err.message),
    }
}

/// The reply's code: the store's own codes pass as they are.
fn kv_code(code: &str) -> &'static str {
    match code {
        CODE_KV_INVALID => CODE_KV_INVALID,
        CODE_KV_NOT_A_NUMBER => CODE_KV_NOT_A_NUMBER,
        "capability_denied" => "capability_denied",
        _ => CODE_KV_UNAVAILABLE,
    }
}
