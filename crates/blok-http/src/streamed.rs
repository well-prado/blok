//! A route that sends its answer while its workflow works (`trigger.http.stream`, ADR 0071): each
//! piece a step's node writes goes out as it comes, then the events of the workflow's `result`.
//! Until the first piece the answer is an ordinary one, so a run that fails early has a status.

use std::sync::{Arc, Mutex, PoisonError};

use blok_domain::{BlokError, HttpStream, Principal, StreamAs};
use blok_engine::trace_context::{incoming_trace, with_trace};
use blok_engine::{CallOptions, Engine, Pieces, StreamOut};
use serde_json::{Map, Value, json};
use tokio::task::JoinHandle;

use crate::handler::{
    AnswerOptions, Asked, HttpAnswer, HttpBinding, HttpRequest, error_to_answer, failed, payload,
    respond, shape_error, unwrap_http_response,
};
use crate::live::{
    EVENT_STREAM, KEEP_ALIVE, NDJSON, stream_headers, text, write_event, write_line,
};

/// The most that goes out in one write when pieces come faster than the caller takes them.
const WRITE_AT_ONCE: usize = 64 * 1024;

type Ended = Result<Value, BlokError>;

/// Where the adapter finds the rest of the answer [`crate::answer`] began.
pub struct StreamSlot {
    /// The run outlives the request: a caller that leaves cancels the step that writes, and the
    /// run then ends as any failed run does, its undos done.
    engine: Arc<Engine>,
    rest: Mutex<Option<StepsStream>>,
}

impl std::fmt::Debug for StreamSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamSlot").finish_non_exhaustive()
    }
}

impl StreamSlot {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self {
            engine,
            rest: Mutex::new(None),
        }
    }

    /// What is still to come of the answer, when a piece of it began it.
    pub fn take(&self) -> Option<StepsStream> {
        self.rest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

/// An answer under way: the run, and the pieces it still sends.
#[derive(Debug)]
pub struct StepsStream {
    format: StreamAs,
    pieces: Pieces,
    run: Option<JoinHandle<Ended>>,
    /// The run was lost, not ended: the connection breaks rather than close as if all was said.
    lost: bool,
}

/// Answers a route with `stream`: the whole answer when the run ends before any piece, else its
/// beginning, whose rest is left in the options' [`StreamSlot`]. An adapter without one gets all
/// of it at the end.
pub(crate) async fn answer_streamed(
    binding: &HttpBinding,
    stream: &HttpStream,
    engine: &Engine,
    request: &HttpRequest,
    options: &AnswerOptions,
    principal: Option<Principal>,
) -> HttpAnswer {
    let auth = principal.as_ref().map_or(Value::Null, Principal::to_json);
    let refused = |err: &BlokError| failed(binding, err, request, options, &auth);
    let (out, mut pieces) = StreamOut::new();
    let call = CallOptions {
        auth: principal,
        caller_waits: true,
        stream: Some(out),
        started_by: Some("http"),
        ..CallOptions::default()
    };
    let input = payload(binding, request, options);
    let id = binding.workflow_id.clone();
    let Some(slot) = &options.stream else {
        let run = engine.call_with_options(&id, input, call);
        let (ended, sent) = tokio::join!(run, all(&mut pieces));
        return whole(
            binding,
            stream.format,
            request,
            options,
            ended,
            &sent,
            &pieces,
        )
        .unwrap_or_else(|err| refused(&err));
    };
    let engine = Arc::clone(&slot.engine);
    let traced = with_trace(incoming_trace(), async move {
        engine.call_with_options(&id, input, call).await
    });
    let run = tokio::spawn(traced);
    let Some(first) = pieces.next().await else {
        let ended = run.await.unwrap_or_else(|_| Err(run_lost(binding)));
        return whole(
            binding,
            stream.format,
            request,
            options,
            ended,
            &[],
            &pieces,
        )
        .unwrap_or_else(|err| refused(&err));
    };
    let mut ans = beginning(binding, request, options, &pieces);
    ans.raw_body = Some(written(stream.format, &[first]));
    head(&mut ans, stream.format);
    let rest = StepsStream {
        format: stream.format,
        pieces,
        run: Some(run),
        lost: false,
    };
    *slot.rest.lock().unwrap_or_else(PoisonError::into_inner) = Some(rest);
    ans
}

async fn all(pieces: &mut Pieces) -> Vec<Value> {
    let mut sent = Vec::new();
    while let Some(piece) = pieces.next().await {
        sent.push(piece);
    }
    sent
}

/// The answer of a run that ended with `sent` still to go out. With no piece sent, one that failed
/// or whose `$http` is no success is an ordinary answer.
fn whole(
    binding: &HttpBinding,
    format: StreamAs,
    request: &HttpRequest,
    options: &AnswerOptions,
    ended: Ended,
    sent: &[Value],
    pieces: &Pieces,
) -> Result<HttpAnswer, BlokError> {
    let (mut ans, last) = if sent.is_empty() {
        let mut ans = respond(binding.success, ended?, request, options);
        if ans.status >= 300 || ans.raw_body.is_some() {
            return Ok(ans);
        }
        let last = events(binding, &std::mem::take(&mut ans.body))?;
        (ans, written(format, &last))
    } else {
        let ans = beginning(binding, request, options, pieces);
        (ans, end(binding, format, options, ended))
    };
    let mut body = written(format, sent);
    body.extend(last);
    ans.raw_body = Some(body);
    head(&mut ans, format);
    Ok(ans)
}

/// The status, headers and cookies the workflow's `response` gave when its first streaming step
/// began.
fn beginning(
    binding: &HttpBinding,
    request: &HttpRequest,
    options: &AnswerOptions,
    pieces: &Pieces,
) -> HttpAnswer {
    let http = pieces.opening().cloned().unwrap_or_else(Map::new);
    respond(binding.success, json!({ "$http": http }), request, options)
}

fn head(ans: &mut HttpAnswer, format: StreamAs) {
    let kind = match format {
        StreamAs::Sse => EVENT_STREAM,
        StreamAs::Ndjson => NDJSON,
    };
    stream_headers(ans, kind);
}

fn written(format: StreamAs, events: &[Value]) -> Vec<u8> {
    let mut out = String::new();
    for event in events {
        match format {
            StreamAs::Sse => write_event(&mut out, event, text(event.get("id"))),
            StreamAs::Ndjson => write_line(&mut out, event),
        }
    }
    out.into_bytes()
}

/// The events a workflow's `result` ends the stream with.
fn events(binding: &HttpBinding, body: &Value) -> Result<Vec<Value>, BlokError> {
    let found = body.get("events").and_then(Value::as_array).cloned();
    found.ok_or_else(|| {
        let why =
            "A streamed route's result is { \"events\": [..] }; this one has no list of events.";
        BlokError::invalid_output(why, &binding.workflow_id)
    })
}

/// The last of a stream that began: the result's events, or the error the run ended with.
fn end(binding: &HttpBinding, format: StreamAs, options: &AnswerOptions, ended: Ended) -> Vec<u8> {
    let last = ended.and_then(|out| {
        let ans = unwrap_http_response(binding.success, out).unwrap_or_else(|broken| broken);
        events(binding, &ans.body)
    });
    match last {
        Ok(events) => written(format, &events),
        Err(err) => {
            let ans = shape_error(
                binding,
                error_to_answer(binding, &err, options),
                Asked::of(options, None),
            );
            written(format, &[json!({ "event": "error", "data": ans.body })])
        }
    }
}

fn run_lost(binding: &HttpBinding) -> BlokError {
    BlokError::unexpected("The run stopped without an answer.", &binding.workflow_id)
}

impl StepsStream {
    /// The stream's next bytes, never empty; `None` at its end.
    pub async fn next(
        &mut self,
        binding: &HttpBinding,
        options: &AnswerOptions,
    ) -> Option<Vec<u8>> {
        self.run.as_ref()?;
        let Ok(piece) = tokio::time::timeout(KEEP_ALIVE, self.pieces.next()).await else {
            return Some(match self.format {
                StreamAs::Sse => b": working\n\n".to_vec(),
                StreamAs::Ndjson => b"\n".to_vec(),
            });
        };
        let Some(piece) = piece else {
            let Ok(ended) = self.run.take()?.await else {
                self.lost = true;
                return None;
            };
            return Some(end(binding, self.format, options, ended)).filter(|last| !last.is_empty());
        };
        let mut out = written(self.format, &[piece]);
        while out.len() < WRITE_AT_ONCE
            && let Some(piece) = self.pieces.ready()
        {
            out.extend(written(self.format, &[piece]));
        }
        Some(out)
    }

    /// Whether the connection is to be cut at the stream's end, not closed.
    #[must_use]
    pub const fn cut(&self) -> bool {
        self.lost
    }
}
