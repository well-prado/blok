//! A route that reads its body line by line (`trigger.http.lines`, ADR 0062): each batch of NDJSON
//! lines is one run of the workflow the trigger names, and the next bytes are read only once that
//! run ended, so the sender is slowed to the app's pace and no more than one batch is in memory.

use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, HttpLines, Principal};
use blok_engine::{CallOptions, Engine};
use serde_json::{Map, Value, json};
use tokio::time::{Instant, timeout, timeout_at};

use crate::handler::{
    AnswerOptions, CODE_INVALID_REQUEST, HttpAnswer, HttpBinding, HttpRequest, error_to_answer,
    payload,
};
use crate::signature::header_first;

/// The code of a body over its route's `maxBodyBytes`.
pub const CODE_PAYLOAD_TOO_LARGE: &str = "payload_too_large";

/// A batch runs once it holds this many bytes, whatever its number of lines.
const BATCH_BYTES: usize = 4 * 1024 * 1024;

/// How much of a line over the limit the workflow gets, to tell which one it was.
const HEAD_BYTES: usize = 512;

/// The request's body as it arrives, from the server that holds the connection.
#[async_trait]
pub trait BodySource: Send {
    /// The next bytes, `None` once the sender finished the body; an error when it broke off.
    async fn next(&mut self) -> Option<Result<Vec<u8>, String>>;
}

/// Splits bytes into lines, keeping no more than one line's limit of an unfinished one.
struct Splitter {
    max: usize,
    partial: Vec<u8>,
    /// Bytes of a line over the limit seen so far, its head already in `partial`.
    skipped: Option<usize>,
    /// Physical lines ended so far, for messages (blank ones count).
    row: usize,
    /// Lines handed on so far (blank ones do not count).
    index: u64,
}

/// One line for the workflow, and the bytes it took.
struct Line {
    value: Value,
    bytes: usize,
    too_large: bool,
}

impl Splitter {
    const fn new(max: usize) -> Self {
        Self {
            max,
            partial: Vec::new(),
            skipped: None,
            row: 0,
            index: 0,
        }
    }

    /// Takes `bytes` up to the end of their first line: that line, if it is one, and the rest.
    fn take<'a>(&mut self, bytes: &'a [u8]) -> Result<(Option<Line>, &'a [u8]), String> {
        let Some(end) = bytes.iter().position(|b| *b == b'\n') else {
            self.keep(bytes);
            return Ok((None, &[]));
        };
        self.keep(&bytes[..end]);
        Ok((self.finish()?, &bytes[end + 1..]))
    }

    fn keep(&mut self, bytes: &[u8]) {
        let held = self.skipped.unwrap_or(self.partial.len());
        if self.skipped.is_none() && held + bytes.len() <= self.max {
            self.partial.extend_from_slice(bytes);
            return;
        }
        self.skipped = Some(held + bytes.len());
        self.partial.truncate(HEAD_BYTES);
        let missing = HEAD_BYTES - self.partial.len();
        self.partial
            .extend_from_slice(&bytes[..missing.min(bytes.len())]);
    }

    /// The line held so far, at its end or the body's; a blank one is none.
    fn finish(&mut self) -> Result<Option<Line>, String> {
        self.row += 1;
        let raw = std::mem::take(&mut self.partial);
        let index = self.index;
        if let Some(bytes) = self.skipped.take() {
            self.index += 1;
            let value = json!({
                "index": index, "value": null, "error": "line_too_large", "bytes": bytes,
                "head": String::from_utf8_lossy(&raw),
            });
            return Ok(Some(Line {
                value,
                bytes: HEAD_BYTES,
                too_large: true,
            }));
        }
        if raw.trim_ascii().is_empty() {
            return Ok(None);
        }
        let value: Value = serde_json::from_slice(&raw)
            .map_err(|why| format!("Line {} is not JSON: {why}.", self.row))?;
        self.index += 1;
        Ok(Some(Line {
            value: json!({ "index": index, "value": value }),
            bytes: raw.len(),
            too_large: false,
        }))
    }
}

/// The lines not yet run, and what the finished runs add up to.
#[derive(Default)]
struct Intake {
    pending: Vec<Value>,
    /// When the first pending line came.
    since: Option<Instant>,
    bytes: usize,
    lines: u64,
    too_large: u64,
    batches: u64,
    /// The sum of each whole number the runs answered with, by name.
    totals: Map<String, Value>,
}

impl Intake {
    fn push(&mut self, line: Line) {
        self.lines += 1;
        self.since.get_or_insert_with(Instant::now);
        self.too_large += u64::from(line.too_large);
        self.bytes += line.bytes;
        self.pending.push(line.value);
    }

    const fn is_full(&self, batch: usize) -> bool {
        self.pending.len() >= batch || self.bytes >= BATCH_BYTES
    }

    /// When the pending lines run, full batch or not.
    fn due(&self, lines: &HttpLines) -> Option<Instant> {
        Some(self.since? + Duration::from_millis(lines.linger_ms()))
    }

    fn add(&mut self, out: &Value) {
        self.batches += 1;
        for (name, value) in out.as_object().into_iter().flatten() {
            if let Some(n) = value.as_i64() {
                let sum = self.totals.get(name).and_then(Value::as_i64).unwrap_or(0);
                self.totals
                    .insert(name.clone(), json!(sum.saturating_add(n)));
            }
        }
    }

    /// The body the route's own workflow reads.
    fn summary(self) -> Value {
        json!({
            "lines": self.lines, "tooLarge": self.too_large, "batches": self.batches,
            "totals": self.totals,
        })
    }
}

/// Who takes the lines: the route, its caller and the engine.
pub(crate) struct Taker<'a> {
    pub binding: &'a HttpBinding,
    pub engine: &'a Engine,
    pub request: &'a HttpRequest,
    pub options: &'a AnswerOptions,
    pub principal: Option<&'a Principal>,
}

impl Taker<'_> {
    /// Runs every line of the body through `lines.run`; the request for the route's own workflow,
    /// whose body counts them, or the answer that ended the request early.
    pub(crate) async fn take(&self, lines: &HttpLines) -> Result<HttpRequest, HttpAnswer> {
        self.check_content_type(lines)?;
        let mut intake = Intake::default();
        let mut splitter = Splitter::new(lines.max_line_bytes());
        if let Some(source) = &self.options.lines {
            let mut source = source.lock().await;
            let mut taken = 0_u64;
            while let Some(bytes) = self.read(source.as_mut(), lines, &mut intake).await? {
                taken = taken.saturating_add(bytes.len() as u64);
                self.check_size(taken)?;
                self.split(lines, &mut splitter, &mut intake, &bytes)
                    .await?;
                // A sender that never stops would otherwise hold its first lines back.
                if intake.due(lines).is_some_and(|due| due <= Instant::now()) {
                    self.run(lines, &mut intake).await?;
                }
            }
        } else if let Some(raw) = &self.options.raw {
            // An adapter that hands the body over whole (Node, Python).
            self.check_size(raw.len() as u64)?;
            self.split(lines, &mut splitter, &mut intake, raw).await?;
        }
        if let Some(line) = splitter.finish().map_err(|why| invalid(&why))? {
            intake.push(line);
        }
        self.run(lines, &mut intake).await?;
        Ok(HttpRequest {
            body: intake.summary(),
            ..self.request.clone()
        })
    }

    /// The next bytes. While the sender is quiet, the lines it already sent run once they are due.
    async fn read(
        &self,
        source: &mut dyn BodySource,
        lines: &HttpLines,
        intake: &mut Intake,
    ) -> Result<Option<Vec<u8>>, HttpAnswer> {
        let mut next = source.next();
        let soon = match intake.due(lines) {
            Some(due) => timeout_at(due, &mut next).await.ok(),
            None => None,
        };
        let chunk = if let Some(chunk) = soon {
            chunk
        } else {
            self.run(lines, intake).await?;
            let why = "The body stopped arriving before its end.";
            timeout(Duration::from_millis(lines.idle_ms()), next)
                .await
                .map_err(|_| refusal(408, "request_timeout", why))?
        };
        chunk
            .transpose()
            .map_err(|why| invalid(&format!("The body broke off before its end: {why}.")))
    }

    async fn split(
        &self,
        lines: &HttpLines,
        splitter: &mut Splitter,
        intake: &mut Intake,
        mut bytes: &[u8],
    ) -> Result<(), HttpAnswer> {
        while !bytes.is_empty() {
            let (line, rest) = splitter.take(bytes).map_err(|why| invalid(&why))?;
            bytes = rest;
            if let Some(line) = line {
                intake.push(line);
            }
            if intake.is_full(lines.batch()) {
                self.run(lines, intake).await?;
            }
        }
        Ok(())
    }

    /// Runs the pending lines, if any, and waits for the run to end.
    async fn run(&self, lines: &HttpLines, intake: &mut Intake) -> Result<(), HttpAnswer> {
        if intake.pending.is_empty() {
            return Ok(());
        }
        intake.bytes = 0;
        intake.since = None;
        let mut input = payload(self.binding, self.request, self.options);
        input["body"] = json!({ "lines": std::mem::take(&mut intake.pending) });
        let call = CallOptions {
            auth: self.principal.cloned(),
            caller_waits: true,
            started_by: Some("http"),
            ..CallOptions::default()
        };
        let ran = self.engine.call_with_options(&lines.run, input, call).await;
        intake.add(&ran.map_err(|err| self.failed(&err))?);
        Ok(())
    }

    /// A batch that failed ends the request.
    fn failed(&self, err: &BlokError) -> HttpAnswer {
        let busy = "Some lines could not be taken yet. Send the body again.";
        not_taken(self.binding, err, self.options, "lines_not_taken", busy)
    }

    fn check_content_type(&self, lines: &HttpLines) -> Result<(), HttpAnswer> {
        let sent = header_first(&self.request.headers, "content-type").unwrap_or("");
        let kind = sent.split(';').next().unwrap_or("").trim();
        let known = [
            "application/x-ndjson",
            "application/ndjson",
            "application/jsonl",
        ];
        let own = lines.content_types.iter().map(String::as_str);
        if known
            .into_iter()
            .chain(own)
            .any(|k| kind.eq_ignore_ascii_case(k))
        {
            return Ok(());
        }
        Err(refusal(
            415,
            "unsupported_media_type",
            "Send the body as application/x-ndjson, one JSON value per line.",
        ))
    }

    fn check_size(&self, bytes: u64) -> Result<(), HttpAnswer> {
        match self.binding.max_body_bytes {
            Some(max) if bytes > max => Err(too_large(max)),
            _ => Ok(()),
        }
    }
}

/// The answer to a body over `max` bytes.
#[must_use]
pub fn too_large(max: u64) -> HttpAnswer {
    refusal(
        413,
        CODE_PAYLOAD_TOO_LARGE,
        &format!("The body is over {max} bytes, the most this route takes."),
    )
}

/// The answer to a run that failed with part of a body. One that will still be retried has not taken
/// it yet, so the sender is told to send again (`code`, `busy`) rather than that it is in.
pub(crate) fn not_taken(
    binding: &HttpBinding,
    err: &BlokError,
    options: &AnswerOptions,
    code: &str,
    busy: &str,
) -> HttpAnswer {
    let ans = error_to_answer(binding, err, options);
    if ans.status != 202 {
        return ans;
    }
    let mut busy = refusal(503, code, busy);
    busy.headers
        .push(("retry-after".to_owned(), "1".to_owned()));
    busy
}

pub(crate) fn invalid(why: &str) -> HttpAnswer {
    refusal(400, CODE_INVALID_REQUEST, why)
}

pub(crate) fn refusal(status: u16, code: &str, message: &str) -> HttpAnswer {
    HttpAnswer::json(status, json!({ "error": code, "message": message }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Every line of `body` cut in pieces of `size` bytes.
    fn split(body: &[u8], size: usize, max: usize) -> Result<Vec<Value>, String> {
        let mut splitter = Splitter::new(max);
        let mut out = Vec::new();
        for mut piece in body.chunks(size) {
            while !piece.is_empty() {
                let (line, rest) = splitter.take(piece)?;
                out.extend(line.map(|l| l.value));
                piece = rest;
            }
            assert!(splitter.partial.len() <= max.max(HEAD_BYTES));
        }
        out.extend(splitter.finish()?.map(|l| l.value));
        Ok(out)
    }

    #[test]
    fn lines_are_the_same_however_the_bytes_were_cut() {
        let long = format!("{{\"index\":2,\"pad\":\"{}\"}}", "é".repeat(600));
        let body = format!("{{\"a\":\"é\"}}\r\n\n  \n[1]\n{long}\nnull");
        let whole = split(body.as_bytes(), usize::MAX, 100).unwrap();
        assert_eq!(whole.len(), 4, "{whole:?}");
        assert_eq!(whole[0], json!({ "index": 0, "value": { "a": "é" } }));
        assert_eq!(whole[3], json!({ "index": 3, "value": null }));
        assert_eq!(whole[2]["error"], "line_too_large");
        assert_eq!(whole[2]["bytes"], long.len());
        assert!(
            whole[2]["head"]
                .as_str()
                .unwrap()
                .starts_with("{\"index\":2,")
        );
        for size in 1..64 {
            assert_eq!(split(body.as_bytes(), size, 100).unwrap(), whole, "{size}");
        }
    }

    #[test]
    fn a_line_at_the_limit_passes_and_one_byte_more_does_not() {
        let line = b"\"12345678\"";
        assert_eq!(split(line, 3, 10).unwrap()[0]["value"], "12345678");
        assert_eq!(split(line, 3, 9).unwrap()[0]["error"], "line_too_large");
    }

    #[test]
    fn a_line_that_is_not_json_names_its_row() {
        let why = split(b"1\n\n{oops}\n", 4, 100).unwrap_err();
        assert!(why.starts_with("Line 3 is not JSON"), "{why}");
        assert!(split(b"\"\xff\"\n", 4, 100).is_err());
    }
}
