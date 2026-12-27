//! A route that answers as things happen (`trigger.http.live`, ADR 0064): its workflow, which only
//! reads, runs again each time one of its channels speaks. A stream sends on what every run finds;
//! a long poll holds back one answer until a run has something. Between two runs there is no run,
//! no worker and no database connection, only the caller's socket and a place in the hub.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::expr::{TemplatePart, parse_template};
use blok_domain::{
    ACCESS_STEP, BlokError, HttpLive, LiveAs, Lookup, Principal, Scope, render_string,
};
use blok_engine::{CallOptions, Engine};
use serde_json::{Map, Value, json};
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::handler::{
    AnswerOptions, Asked, HttpAnswer, HttpBinding, HttpRequest, error_to_answer, failed, payload,
    respond, shape_error, take_http_bool, unwrap_http_response,
};
use crate::lines::refusal;
use crate::signature::header_first;

/// Two looks a busy channel asks for start at least this far apart.
const GAP: Duration = Duration::from_millis(50);

/// A stream with nothing to send says so this often, so no proxy in between gives up on it, and a
/// client that went away is noticed.
pub(crate) const KEEP_ALIVE: Duration = Duration::from_secs(15);

pub(crate) const EVENT_STREAM: &str = "text/event-stream";
pub(crate) const NDJSON: &str = "application/x-ndjson";

/// The most a silent stream stays open: no stream lasts longer.
const LONGEST: Duration = Duration::from_hours(1);

/// What a live route hears while it waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    /// One of its channels spoke.
    Changed,
    /// The server is stopping: end the request, so its client asks another replica.
    Closing,
}

/// The realtime hub, from the server that holds it.
pub trait LiveHost: Send + Sync {
    /// Listens to `channels` from now on.
    fn listen(&self, channels: &[String]) -> Box<dyn Listener>;
}

/// The channels of one live request; dropping it stops listening.
#[async_trait]
pub trait Listener: Send {
    /// The next thing heard. Nothing is lost when the call is given up on and made again.
    async fn next(&mut self) -> Heard;
}

/// Where the adapter finds the stream [`crate::answer`] started, to send the rest of it.
pub struct LiveSlot {
    host: Arc<dyn LiveHost>,
    stream: Mutex<Option<LiveStream>>,
}

impl std::fmt::Debug for LiveSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSlot").finish_non_exhaustive()
    }
}

impl LiveSlot {
    pub fn new(host: Arc<dyn LiveHost>) -> Self {
        Self {
            host,
            stream: Mutex::new(None),
        }
    }

    /// The stream whose first part is the answer, when the route streams and began.
    pub fn take(&self) -> Option<LiveStream> {
        self.stream
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

/// A live request between two looks.
pub struct LiveStream {
    live: HttpLive,
    request: HttpRequest,
    principal: Option<Principal>,
    listener: Option<Box<dyn Listener>>,
    /// Where the client is: what the last look answered, or what the client sent.
    cursor: Option<String>,
    looks: u64,
    looked_at: Instant,
    ends: Instant,
    /// When something was last sent, and how long after it the workflow ends a silent stream
    /// (`"idleSeconds"` in its result).
    sent_at: Instant,
    idle: Option<Duration>,
    /// The last look moved the cursor, so there may be more right now.
    more: bool,
    done: bool,
    /// The workflow said this was the last of it (`"done": true`).
    finished: bool,
}

impl std::fmt::Debug for LiveStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveStream")
            .field("cursor", &self.cursor)
            .field("looks", &self.looks)
            .field("done", &self.done)
            .finish_non_exhaustive()
    }
}

/// What ended a wait.
#[derive(PartialEq, Eq)]
enum Wake {
    Look,
    Quiet,
    Closing,
}

/// Answers a live route: the whole answer of a long poll, or the first part of a stream, whose rest
/// is left in the options' [`LiveSlot`]. An adapter without one (Node, Python, a test) gets what the
/// first look finds.
pub(crate) async fn answer_live(
    binding: &HttpBinding,
    live: &HttpLive,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
    principal: Option<Principal>,
) -> HttpAnswer {
    let auth = principal.as_ref().map_or(Value::Null, Principal::to_json);
    let refused = |err: &BlokError| failed(binding, err, request, options, &auth);
    let started = LiveStream::start(binding, live, engine, request, options, principal).await;
    let mut stream = match started {
        Ok(stream) => stream,
        Err(err) => return refused(&err),
    };
    if !live.streams() {
        return match stream.hold(binding, engine, options).await {
            Ok(Some(out)) => respond(binding.success, out, request, options),
            Ok(None) => refusal(
                401,
                "unauthenticated",
                "The session was ended. Sign in again.",
            ),
            Err(err) => refused(&err),
        };
    }
    let only = stream.listener.is_none();
    let out = match stream.look(binding, engine, options, only).await {
        Ok(out) => out,
        Err(err) => return refused(&err),
    };
    let mut ans = respond(binding.success, out, request, options);
    if ans.status >= 300 || ans.raw_body.is_some() {
        return ans;
    }
    match stream.take_events(&binding.workflow_id, &ans.body) {
        Ok(bytes) => ans.raw_body = Some(bytes),
        Err(err) => return refused(&err),
    }
    ans.body = Value::Null;
    let kind = match live.format {
        LiveAs::Ndjson => NDJSON,
        LiveAs::Sse | LiveAs::Answer => EVENT_STREAM,
    };
    stream_headers(&mut ans, kind);
    if let (Some(slot), false) = (&options.live, only) {
        *slot.stream.lock().unwrap_or_else(PoisonError::into_inner) = Some(stream);
    }
    ans
}

/// The headers of a stream nothing in between may keep, join or compress; the route's own win.
pub(crate) fn stream_headers(ans: &mut HttpAnswer, kind: &str) {
    for (name, value) in [
        ("content-type", kind),
        ("cache-control", "no-store, no-transform"),
        ("x-accel-buffering", "no"),
    ] {
        if !ans
            .headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(name))
        {
            ans.headers.push((name.to_owned(), value.to_owned()));
        }
    }
}

/// Whether the channels or the first cursor read what the route's access rule returned.
fn reads_access(live: &HttpLive) -> bool {
    live.on.iter().chain(&live.cursor).any(|text| {
        parse_template(text).is_ok_and(|parts| {
            parts.iter().any(|part| {
                matches!(part, TemplatePart::Path(path) if path.first().is_some_and(|p| p == ACCESS_STEP))
            })
        })
    })
}

/// A template over the request, its caller and its access rule; nothing when it renders to nothing or to "".
fn render(template: &str, scope: &Scope, id: &str) -> Result<Option<String>, BlokError> {
    Ok(match render_string(template, scope, id)? {
        Lookup::Absent | Lookup::Present(Value::Null) => None,
        Lookup::Present(Value::String(text)) => Some(text),
        Lookup::Present(other) => Some(other.to_string()),
    }
    .filter(|text| !text.is_empty()))
}

/// Whether the caller's token was revoked since the request began (`jwt/revoke@1`): nothing that
/// changed after that is for them. The first look follows the sign-in at once.
async fn signed_out(principal: Option<&Principal>, looks: u64, options: &AnswerOptions) -> bool {
    match principal {
        Some(principal) if looks > 0 => options.revoked(principal).await,
        _ => false,
    }
}

impl LiveStream {
    /// Starts to listen, before the first look: what changes after that look is heard.
    async fn start(
        binding: &HttpBinding,
        live: &HttpLive,
        engine: &Engine,
        request: &HttpRequest,
        options: &AnswerOptions,
        principal: Option<Principal>,
    ) -> Result<Self, BlokError> {
        let id = binding.workflow_id.as_str();
        let mut scope = Scope::new();
        let mut input = payload(binding, request, options);
        if reads_access(live) {
            input["live"] = json!({ "cursor": null, "look": 0, "last": false });
            let found = engine.call_access(id, &input, principal.clone()).await?;
            scope.set(ACCESS_STEP, found);
        }
        scope.set("request", input);
        let auth = principal.as_ref().map_or(Value::Null, Principal::to_json);
        scope.set("auth", auth);
        let sent = header_first(&request.headers, "last-event-id").filter(|id| !id.is_empty());
        let cursor = match (sent, &live.cursor) {
            (Some(id), _) => Some(id.to_owned()),
            (None, Some(template)) => render(template, &scope, id)?,
            (None, None) => None,
        };
        let mut channels = Vec::with_capacity(live.on.len());
        for template in &live.on {
            channels.extend(render(template, &scope, id)?);
        }
        let now = Instant::now();
        let mut lasts = live.timeout_ms();
        // Its caller's token stops working in the middle of a stream as it does between requests.
        if let Some(exp) = principal
            .as_ref()
            .and_then(|p| p.claims.get("exp")?.as_u64())
        {
            let left = exp
                .saturating_mul(1_000)
                .saturating_sub(options.clock.now_ms());
            lasts = lasts.min(left);
        }
        Ok(Self {
            live: live.clone(),
            request: request.clone(),
            principal,
            listener: options
                .live
                .as_ref()
                .map(|slot| slot.host.listen(&channels)),
            cursor,
            looks: 0,
            looked_at: now,
            sent_at: now,
            idle: None,
            ends: now + Duration::from_millis(lasts),
            more: false,
            done: false,
            finished: false,
        })
    }

    /// One run of the route's workflow.
    async fn look(
        &mut self,
        binding: &HttpBinding,
        engine: &Engine,
        options: &AnswerOptions,
        last: bool,
    ) -> Result<Value, BlokError> {
        engine.refuse_paused(&binding.workflow_id).await?;
        self.looks += 1;
        self.looked_at = Instant::now();
        let mut input = payload(binding, &self.request, options);
        input["live"] = json!({ "cursor": self.cursor, "look": self.looks, "last": last });
        let call = CallOptions {
            auth: self.principal.clone(),
            caller_waits: true,
            started_by: Some("http"),
            ..CallOptions::default()
        };
        engine
            .call_with_options(&binding.workflow_id, input, call)
            .await
    }

    /// A long poll: looks until there is something to answer. The look at the end of the time, or
    /// when the server stops, answers whatever it finds. `None` when its caller was signed out.
    async fn hold(
        &mut self,
        binding: &HttpBinding,
        engine: &Engine,
        options: &AnswerOptions,
    ) -> Result<Option<Value>, BlokError> {
        let mut last = self.listener.is_none();
        loop {
            if signed_out(self.principal.as_ref(), self.looks, options).await {
                return Ok(None);
            }
            let mut out = self.look(binding, engine, options, last).await?;
            if take_http_bool(&mut out, "wait") != Some(true) || last {
                return Ok(Some(out));
            }
            let again = self.next_look(options).min(self.ends);
            last = self.wait(again).await == Wake::Closing || Instant::now() >= self.ends;
        }
    }

    /// When to look again if no channel speaks: a little apart for each request, so those that came
    /// together do not all look together.
    fn next_look(&self, options: &AnswerOptions) -> Instant {
        let every = self.live.every_ms();
        let apart = options.clock.now_ms() % (every / 10).max(1);
        self.looked_at + Duration::from_millis(every + apart)
    }

    /// Waits for a channel to speak, at most until `until`.
    async fn wait(&mut self, until: Instant) -> Wake {
        let Some(listener) = &mut self.listener else {
            sleep_until(until).await;
            return Wake::Quiet;
        };
        match timeout_at(until, listener.next()).await {
            Err(_) => Wake::Quiet,
            Ok(Heard::Closing) => Wake::Closing,
            Ok(Heard::Changed) => {
                sleep_until((self.looked_at + GAP).min(self.ends)).await;
                Wake::Look
            }
        }
    }

    /// The stream's next bytes, never empty; `None` at its end. An error that passes ends it
    /// without a word, and its client comes back from its cursor; any other is told first.
    pub async fn next(
        &mut self,
        binding: &HttpBinding,
        engine: &Engine,
        options: &AnswerOptions,
    ) -> Option<Vec<u8>> {
        let quiet_at = Instant::now() + KEEP_ALIVE;
        while !self.over() {
            if !std::mem::take(&mut self.more) {
                let look_at = self.next_look(options);
                match self.wait(look_at.min(quiet_at).min(self.end())).await {
                    Wake::Closing => return None,
                    Wake::Quiet if self.over() => return None,
                    Wake::Quiet if Instant::now() < look_at => {
                        return Some(self.keep_alive());
                    }
                    Wake::Quiet | Wake::Look => {}
                }
            }
            if signed_out(self.principal.as_ref(), self.looks, options).await {
                self.done = true;
                return None;
            }
            let found = self.look(binding, engine, options, false).await;
            let found = found.and_then(|out| {
                let body = unwrap_http_response(binding.success, out)
                    .unwrap_or_else(|broken| broken)
                    .body;
                self.take_events(&binding.workflow_id, &body)
            });
            match found {
                Ok(bytes) if bytes.is_empty() => {
                    if Instant::now() >= quiet_at {
                        return Some(self.keep_alive());
                    }
                }
                Ok(bytes) => return Some(bytes),
                Err(err) => {
                    self.done = true;
                    let ans = shape_error(
                        binding,
                        error_to_answer(binding, &err, options),
                        Asked::of(options, None),
                    );
                    return (!err.retryable && !err.is_retryable_by_kernel())
                        .then(|| self.failed(&ans.body));
                }
            }
        }
        None
    }

    /// When the stream ends if nothing more is sent.
    fn end(&self) -> Instant {
        let silent = self.idle.map(|idle| self.sent_at + idle);
        silent.map_or(self.ends, |at| at.min(self.ends))
    }

    /// Whether the stream is at its end. One the workflow ends for its silence is finished, as one
    /// it called `done`.
    fn over(&mut self) -> bool {
        let now = Instant::now();
        let silent = self.idle.is_some_and(|idle| now >= self.sent_at + idle);
        self.finished |= silent && now < self.ends;
        self.done || silent || now >= self.ends
    }

    /// Whether the connection is to be cut at the stream's end, not closed: the route asks for it
    /// (`cutUnlessDone`), and the workflow never said `done`.
    pub fn cut(&self) -> bool {
        self.live.cut_unless_done && !self.finished
    }

    fn keep_alive(&self) -> Vec<u8> {
        match self.live.format {
            LiveAs::Ndjson => b"\n".to_vec(),
            LiveAs::Sse | LiveAs::Answer => b": waiting\n\n".to_vec(),
        }
    }

    fn failed(&self, body: &Value) -> Vec<u8> {
        match self.live.format {
            LiveAs::Ndjson => format!("{body}\n").into_bytes(),
            LiveAs::Sse | LiveAs::Answer => format!("event: error\ndata: {body}\n\n").into_bytes(),
        }
    }

    /// The events of a look on the wire, and where they leave the client.
    fn take_events(&mut self, workflow_id: &str, body: &Value) -> Result<Vec<u8>, BlokError> {
        let Some(events) = body.get("events").and_then(Value::as_array) else {
            let why = "A live stream answers { \"events\": [..], \"cursor\"?, \"done\"?, \"idleSeconds\"? }; this answer has no list of events.";
            return Err(BlokError::invalid_output(why, workflow_id));
        };
        self.finished = body.get("done").and_then(Value::as_bool) == Some(true);
        self.done = self.finished;
        let idle = body.get("idleSeconds").and_then(Value::as_f64);
        self.idle = idle.and_then(|secs| Duration::try_from_secs_f64(secs).ok());
        self.idle = self.idle.map(|idle| idle.min(LONGEST));
        if !events.is_empty() {
            self.sent_at = Instant::now();
        }
        let said = text(body.get("cursor"));
        let mut ids: Vec<Option<String>> = events.iter().map(|e| text(e.get("id"))).collect();
        // The client sends back the last id it saw, so the last event carries the cursor.
        if let Some(last @ None) = ids.last_mut() {
            last.clone_from(&said);
        }
        let cursor = said.or_else(|| ids.last().cloned().flatten());
        if let Some(cursor) = cursor
            && self.cursor.as_ref() != Some(&cursor)
        {
            self.cursor = Some(cursor);
            self.more = !events.is_empty();
        }
        let mut out = String::new();
        for (event, id) in events.iter().zip(ids) {
            match self.live.format {
                LiveAs::Ndjson => write_line(&mut out, event),
                LiveAs::Sse | LiveAs::Answer => write_event(&mut out, event, id),
            }
        }
        Ok(out.into_bytes())
    }
}

/// One event of `application/x-ndjson`: its data on a line.
pub(crate) fn write_line(out: &mut String, event: &Value) {
    out.push_str(&event.get("data").unwrap_or(&Value::Null).to_string());
    out.push('\n');
}

pub(crate) fn text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(text.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// One event of `text/event-stream`. Its data is JSON, or the text itself when it is a string.
pub(crate) fn write_event(out: &mut String, event: &Value, id: Option<String>) {
    let mut field = |name: &str, value: &str| {
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value);
        out.push('\n');
    };
    // A line break would start another field; an id with NUL is ignored by every client.
    let one_line = |text: &str| -> String { text.replace(['\n', '\r', '\0'], " ") };
    if let Some(id) = id {
        field("id", &one_line(&id));
    }
    if let Some(kind) = text(event.get("event")) {
        field("event", &one_line(&kind));
    }
    match event.get("data") {
        Some(Value::String(data)) => {
            for line in data.replace("\r\n", "\n").split(['\n', '\r']) {
                field("data", line);
            }
        }
        data => field("data", &data.unwrap_or(&Value::Null).to_string()),
    }
    out.push('\n');
}

/// The events of a `text/event-stream` answer as `[{ id?, event?, data }]`, data parsed as JSON
/// when it is: what a test compares.
#[must_use]
pub fn parse_events(stream: &str) -> Vec<Value> {
    let mut events = Vec::new();
    for block in stream.split("\n\n") {
        let mut event = Map::new();
        let mut data: Vec<&str> = Vec::new();
        for (name, value) in block.lines().filter_map(|line| line.split_once(':')) {
            let value = value.strip_prefix(' ').unwrap_or(value);
            match name {
                "id" | "event" => drop(event.insert(name.to_owned(), json!(value))),
                "data" => data.push(value),
                _ => {}
            }
        }
        if data.is_empty() {
            continue;
        }
        let data = data.join("\n");
        let parsed = serde_json::from_str(&data).unwrap_or(Value::String(data));
        event.insert("data".to_owned(), parsed);
        events.push(Value::Object(event));
    }
    events
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn events_are_written_as_the_protocol_reads_them() {
        let mut out = String::new();
        let event = json!({ "event": "log\nid: 9", "data": "one\r\ntwo" });
        write_event(&mut out, &event, Some("4".to_owned()));
        assert_eq!(out, "id: 4\nevent: log id: 9\ndata: one\ndata: two\n\n");
        write_event(&mut out, &json!({ "data": { "n": 1 } }), None);
        write_event(&mut out, &json!({}), None);
        out.push_str(": waiting\n\n");
        assert_eq!(
            parse_events(&out),
            vec![
                json!({ "id": "4", "event": "log id: 9", "data": "one\ntwo" }),
                json!({ "data": { "n": 1 } }),
                json!({ "data": null })
            ]
        );
    }
}
