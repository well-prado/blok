//! A route that talks both ways inside one request (`trigger.http.frames`, ADR 0067): each message
//! of the body is one run of the workflow the trigger names, whose answer goes back while the body
//! is still open. The next message is read only once that run ended.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use blok_domain::{BlokError, FramePrefix, HttpFrames, Principal};
use blok_engine::{CallOptions, Engine};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::handler::{
    AnswerOptions, HttpAnswer, HttpBinding, HttpRequest, check_query, payload, unwrap_http_response,
};
use crate::lines::{invalid, not_taken, refusal, too_large};
use crate::live::{Heard, Listener, LiveHost};
use crate::signature::header_first;

/// Where the adapter finds the rest of the answer [`crate::answer`] started.
#[derive(Default)]
pub struct FrameSlot {
    host: Option<Arc<dyn LiveHost>>,
    stream: Mutex<Option<FrameStream>>,
}

impl std::fmt::Debug for FrameSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameSlot").finish_non_exhaustive()
    }
}

impl FrameSlot {
    /// `host` tells an open request that the server is stopping.
    #[must_use]
    pub fn new(host: Option<Arc<dyn LiveHost>>) -> Self {
        Self {
            host,
            stream: Mutex::default(),
        }
    }

    /// The request whose first messages are answered, when it goes on.
    pub fn take(&self) -> Option<FrameStream> {
        self.stream
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

/// The `frames` of a route, when `request` is made of messages.
#[must_use]
pub fn framed<'a>(binding: &'a HttpBinding, content_type: Option<&str>) -> Option<&'a HttpFrames> {
    let frames = binding.frames.as_ref()?;
    frames.takes(content_type).then_some(frames)
}

/// Cuts bytes into messages, keeping no more than what arrived last and one unfinished message.
#[derive(Debug)]
struct Splitter {
    prefix: FramePrefix,
    max: usize,
    held: Vec<u8>,
    /// Where the next message begins in `held`.
    at: usize,
}

impl Splitter {
    const fn new(prefix: FramePrefix, max: usize) -> Self {
        Self {
            prefix,
            max,
            held: Vec::new(),
            at: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.held.drain(..self.at);
        self.at = 0;
        self.held.extend_from_slice(bytes);
    }

    /// The next whole message, without its length; an error once one is over the limit.
    fn next(&mut self) -> Result<Option<Vec<u8>>, usize> {
        let rest = &self.held[self.at..];
        let skip = usize::from(self.prefix.skip);
        let head = skip + usize::from(self.prefix.bytes);
        let Some(length) = rest.get(skip..head) else {
            return Ok(None);
        };
        let length = length.iter().fold(0, |n, b| (n << 8) | usize::from(*b));
        if length > self.max {
            return Err(self.max);
        }
        let Some(message) = rest.get(head..head + length) else {
            return Ok(None);
        };
        let frame = [&rest[..skip], message].concat();
        self.at += head + length;
        Ok(Some(frame))
    }

    const fn is_empty(&self) -> bool {
        self.at == self.held.len()
    }
}

/// Appends `frame` to `out` with its length in front, or says why it cannot be sent.
fn write_frame(prefix: FramePrefix, frame: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
    let (skip, bytes) = (usize::from(prefix.skip), usize::from(prefix.bytes));
    let Some((flags, message)) = frame.split_at_checked(skip) else {
        return Err(format!(
            "is shorter than the {skip} bytes before its length"
        ));
    };
    let length = (message.len() as u64).to_be_bytes();
    let (over, length) = length.split_at(length.len() - bytes);
    if over.iter().any(|b| *b != 0) {
        return Err(format!("is too long for a length of {bytes} bytes"));
    }
    out.extend_from_slice(flags);
    out.extend_from_slice(length);
    out.extend_from_slice(message);
    Ok(())
}

/// `frames` in base64 as they go in a body: what a test sends.
///
/// # Errors
/// One is not base64, or does not fit the prefix.
pub fn join_frames(prefix: FramePrefix, frames: &[String]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for (index, frame) in frames.iter().enumerate() {
        let told = |why: String| format!("Frame {index} {why}.");
        let frame = B64
            .decode(frame)
            .map_err(|why| told(format!("is not base64: {why}")))?;
        write_frame(prefix, &frame, &mut out).map_err(told)?;
    }
    Ok(out)
}

/// The messages of a body in base64, and whether it ended between two of them: what a test reads.
#[must_use]
pub fn split_frames(prefix: FramePrefix, body: &[u8]) -> (Vec<String>, bool) {
    let mut splitter = Splitter::new(prefix, usize::MAX);
    splitter.push(body);
    let mut frames = Vec::new();
    while let Ok(Some(frame)) = splitter.next() {
        frames.push(B64.encode(frame));
    }
    (frames, splitter.is_empty())
}

/// A request made of messages, between two of them.
pub struct FrameStream {
    frames: HttpFrames,
    request: HttpRequest,
    principal: Option<Principal>,
    listener: Option<Box<dyn Listener>>,
    splitter: Splitter,
    index: u64,
    /// The sender finished the body.
    whole: bool,
    done: bool,
    cut: bool,
}

impl std::fmt::Debug for FrameStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FrameStream")
            .field("index", &self.index)
            .field("done", &self.done)
            .field("cut", &self.cut)
            .finish_non_exhaustive()
    }
}

/// What a run answered to one message.
struct Reply {
    /// Its message, framed; nothing when it had none.
    bytes: Vec<u8>,
    ans: HttpAnswer,
}

/// Answers a request made of messages: with the answer to the first one, the rest left in the
/// options' [`FrameSlot`]. An adapter without one gets the answers to all of them.
pub(crate) async fn answer_frames(
    binding: &HttpBinding,
    frames: &HttpFrames,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
    principal: Option<Principal>,
) -> HttpAnswer {
    // Its body is no `body` to check: the workflow reads each message.
    let request = match check_query(binding, request) {
        Ok(typed) => typed.unwrap_or_else(|| request.clone()),
        Err(refused) => return refused,
    };
    let sent = header_first(&request.headers, "content-type").map(str::to_owned);
    let kind = frames.content_type.clone().or(sent).unwrap_or_default();
    let host = options.frames.as_ref().and_then(|slot| slot.host.as_ref());
    let mut stream = FrameStream {
        frames: frames.clone(),
        request,
        principal,
        listener: host.map(|host| host.listen(&[])),
        splitter: Splitter::new(frames.prefix, frames.max_frame_bytes()),
        index: 0,
        whole: false,
        done: false,
        cut: false,
    };
    let mut ans = HttpAnswer::json(binding.success, Value::Null);
    let mut out = Vec::new();
    loop {
        match stream.step(binding, engine, options).await {
            // The run chose another answer than a stream: a refusal of its own.
            Ok(Some(reply)) if stream.index == 1 && reply.ans.status >= 300 => return reply.ans,
            Ok(Some(reply)) => {
                if stream.index == 1 {
                    ans.headers = reply.ans.headers;
                }
                out.extend(reply.bytes);
            }
            Ok(None) => break,
            Err(refused) => return refused,
        }
        if let Some(slot) = &options.frames {
            *slot.stream.lock().unwrap_or_else(PoisonError::into_inner) = Some(stream);
            break;
        }
    }
    for (name, value) in [
        ("content-type", kind.as_str()),
        ("cache-control", "no-store, no-transform"),
        ("x-accel-buffering", "no"),
    ] {
        let named = |(k, _): &(String, String)| k.eq_ignore_ascii_case(name);
        if !ans.headers.iter().any(named) {
            ans.headers.push((name.to_owned(), value.to_owned()));
        }
    }
    ans.raw_body = Some(out);
    ans
}

impl FrameStream {
    /// The answer to the next message that has one; `None` at the end of the request. A failure
    /// ends it too, and [`Self::cut`] then says that it did not end well.
    pub async fn next(
        &mut self,
        binding: &HttpBinding,
        engine: &Engine,
        options: &AnswerOptions,
    ) -> Option<Vec<u8>> {
        loop {
            match self.step(binding, engine, options).await {
                Ok(Some(reply)) if reply.bytes.is_empty() => {}
                Ok(Some(reply)) => return Some(reply.bytes),
                Ok(None) => return None,
                Err(ans) => {
                    let code = ans.body["error"].as_str().unwrap_or("-");
                    let (id, index) = (&binding.workflow_id, self.index);
                    options.log.info(&format!(
                        "frames cut at message {index}: error={code} workflow={id}"
                    ));
                    self.cut = true;
                    self.done = true;
                    return None;
                }
            }
        }
    }

    /// Whether the connection is to be cut, not closed: a clean end would say that every message
    /// was taken.
    #[must_use]
    pub const fn cut(&self) -> bool {
        self.cut
    }

    async fn step(
        &mut self,
        binding: &HttpBinding,
        engine: &Engine,
        options: &AnswerOptions,
    ) -> Result<Option<Reply>, HttpAnswer> {
        if self.done {
            return Ok(None);
        }
        let Some(frame) = self.frame(options).await? else {
            self.done = true;
            return Ok(None);
        };
        check_caller(self.principal.as_ref(), options).await?;
        let mut input = payload(binding, &self.request, options);
        input["body"] = json!({ "frame": B64.encode(frame), "index": self.index });
        self.index += 1;
        let call = CallOptions {
            auth: self.principal.clone(),
            caller_waits: true,
            started_by: Some("http"),
            ..CallOptions::default()
        };
        let ran = engine
            .call_with_options(&self.frames.run, input, call)
            .await;
        let busy = "A message could not be taken yet. Send it again.";
        let failed = |err: &BlokError| not_taken(binding, err, options, "frame_not_taken", busy);
        let ans = unwrap_http_response(binding.success, ran.map_err(|err| failed(&err))?)?;
        let bytes = self.reply(&ans.body).map_err(|why| {
            let why = format!("The answer to a message is {{ \"frame\"?, \"end\"? }}: {why}.");
            failed(&BlokError::invalid_output(why, &self.frames.run))
        })?;
        self.done = ans.body["end"] == json!(true);
        Ok(Some(Reply { bytes, ans }))
    }

    fn reply(&self, body: &Value) -> Result<Vec<u8>, String> {
        let frame = match &body["frame"] {
            Value::Null => return Ok(Vec::new()),
            Value::String(frame) => B64
                .decode(frame)
                .map_err(|why| format!("this \"frame\" is not base64: {why}"))?,
            _ => return Err("this \"frame\" is not text".to_owned()),
        };
        let mut out = Vec::with_capacity(frame.len() + 4);
        write_frame(self.frames.prefix, &frame, &mut out)
            .map_err(|why| format!("this \"frame\" {why}"))?;
        Ok(out)
    }

    /// The next message, waiting for its bytes; `None` when the sender finished between two.
    async fn frame(&mut self, options: &AnswerOptions) -> Result<Option<Vec<u8>>, HttpAnswer> {
        loop {
            let next = self.splitter.next();
            if let Some(frame) = next.map_err(|max| too_large(max as u64))? {
                return Ok(Some(frame));
            }
            if !self.whole
                && let Some(bytes) = self.read(options).await?
            {
                self.splitter.push(&bytes);
                continue;
            }
            self.whole = true;
            if self.splitter.is_empty() {
                return Ok(None);
            }
            return Err(invalid("The body ended inside a message."));
        }
    }

    async fn read(&mut self, options: &AnswerOptions) -> Result<Option<Vec<u8>>, HttpAnswer> {
        let Some(source) = &options.lines else {
            // An adapter that hands the body over whole (Node, Python).
            self.whole = true;
            return Ok(options.raw.clone());
        };
        let mut source = source.lock().await;
        let stopping = async {
            match &mut self.listener {
                Some(listener) => while listener.next().await != Heard::Closing {},
                None => std::future::pending().await,
            }
        };
        let idle = Duration::from_millis(self.frames.idle_ms());
        let chunk = tokio::select! {
            // A message that is already here is taken, even while the server stops.
            biased;
            chunk = timeout(idle, source.next()) => chunk,
            () = stopping => {
                return Err(refusal(503, "frame_not_taken", "The server is stopping. Send it again."));
            }
        };
        let quiet = "The body stopped arriving before its end.";
        chunk
            .map_err(|_| refusal(408, "request_timeout", quiet))?
            .transpose()
            .map_err(|why| invalid(&format!("The body broke off before its end: {why}.")))
    }
}

/// A caller's token stops working in the middle of a request as it does between two.
async fn check_caller(
    principal: Option<&Principal>,
    options: &AnswerOptions,
) -> Result<(), HttpAnswer> {
    let Some(principal) = principal else {
        return Ok(());
    };
    let exp = principal.claims.get("exp").and_then(Value::as_u64);
    let why = if exp.is_some_and(|exp| exp.saturating_mul(1_000) <= options.clock.now_ms()) {
        "The sign-in expired. Sign in and send the message again."
    } else if options.revoked(principal).await {
        "The session was ended. Sign in and send the message again."
    } else {
        return Ok(());
    };
    Err(refusal(401, "unauthenticated", why))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn messages_are_the_same_however_the_bytes_were_cut() {
        for (skip, bytes) in [(0, 3), (1, 4), (2, 1)] {
            let prefix = FramePrefix { skip, bytes };
            let sent: Vec<String> = [&b"first"[..], b"\0\0", &[7; 200]]
                .map(|frame| B64.encode(frame))
                .into();
            let body = join_frames(prefix, &sent).unwrap();
            assert_eq!(split_frames(prefix, &body), (sent.clone(), true));
            assert!(!split_frames(prefix, &body[..body.len() - 1]).1);
            for size in 1..9 {
                let mut splitter = Splitter::new(prefix, 200);
                let mut got = Vec::new();
                for piece in body.chunks(size) {
                    splitter.push(piece);
                    while let Some(frame) = splitter.next().unwrap() {
                        got.push(B64.encode(frame));
                    }
                }
                assert_eq!(got, sent, "{skip} {bytes} {size}");
                assert!(splitter.is_empty());
            }
        }
    }

    #[test]
    fn a_message_over_the_limit_is_refused_by_its_length_alone() {
        let prefix = FramePrefix { skip: 1, bytes: 4 };
        let mut splitter = Splitter::new(prefix, 10);
        splitter.push(&[0, 0, 0, 0, 11]);
        assert_eq!(splitter.next(), Err(10));
    }

    #[test]
    fn a_message_its_prefix_cannot_hold_is_not_written() {
        let one = FramePrefix { skip: 1, bytes: 1 };
        let mut out = Vec::new();
        assert!(write_frame(one, &[], &mut out).is_err());
        assert!(write_frame(one, &[0; 257], &mut out).is_err());
        assert_eq!(out, Vec::<u8>::new());
        write_frame(one, &[9, 1, 2], &mut out).unwrap();
        assert_eq!(out, [9, 2, 1, 2]);
    }
}
