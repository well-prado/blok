//! `trigger.http.frames`: a route that talks both ways inside one request (ADR 0067).

use serde::{Deserialize, Serialize};

use crate::http_lines::{content_type_problems, duration_problem, millis};
use crate::ir::{HttpMethod, HttpTrigger};

/// The largest message when the trigger names none.
const FRAME_BYTES: u64 = 1024 * 1024;

/// The largest message a trigger may allow: in base64 it still fits the 16 MiB line of a worker.
const MAX_FRAME_BYTES: u64 = 8 * 1024 * 1024;

const IDLE_MS: u64 = 60_000;

/// `"frames": { "run": "workflows/chats/take@1", "prefix": { "bytes": 3 }, "contentTypes": [..] }`:
/// the body is messages, each with its length in front. Each one is a run of `run`, whose answer
/// goes back at once, framed the same way, while the body is still open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HttpFrames {
    /// The workflow that takes each message as `${request.body.frame}`, in base64.
    pub run: String,
    pub prefix: FramePrefix,
    /// The request content types that are messages; a request of any other type is an ordinary one.
    pub content_types: Vec<String>,
    /// The content type of the answer (the request's own when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_frame_bytes: Option<u64>,
    /// A sender that sends nothing for this long is given up on (1 minute when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle: Option<String>,
}

/// Where a message says how long it is: `bytes` bytes, big-endian, after the first `skip` bytes,
/// which are part of the message (gRPC and Connect: 1 of flags, then 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FramePrefix {
    #[serde(default)]
    pub skip: u8,
    pub bytes: u8,
}

impl HttpFrames {
    /// Whether a request whose `Content-Type` is `sent` is made of messages.
    #[must_use]
    pub fn takes(&self, sent: Option<&str>) -> bool {
        let kind = sent.unwrap_or("").split(';').next().unwrap_or("").trim();
        self.content_types
            .iter()
            .any(|own| kind.eq_ignore_ascii_case(own))
    }

    #[must_use]
    pub fn idle_ms(&self) -> u64 {
        millis(self.idle.as_deref()).unwrap_or(IDLE_MS)
    }

    #[must_use]
    pub fn max_frame_bytes(&self) -> usize {
        usize::try_from(self.max_frame_bytes.unwrap_or(FRAME_BYTES)).unwrap_or(usize::MAX)
    }
}

/// What is wrong with a trigger's `frames`, taken alone.
pub(crate) fn problems(http: &HttpTrigger) -> Vec<String> {
    let Some(frames) = &http.frames else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if !(1..=4).contains(&frames.prefix.bytes) || frames.prefix.skip > 16 {
        out.push(
            "The trigger's frames.prefix has 1 to 4 length bytes, after at most 16 to skip."
                .to_owned(),
        );
    }
    if !(1..=MAX_FRAME_BYTES).contains(&frames.max_frame_bytes.unwrap_or(1)) {
        out.push(format!(
            "The trigger's frames.maxFrameBytes must be from 1 to {MAX_FRAME_BYTES}."
        ));
    }
    if http
        .routes()
        .any(|(method, _)| matches!(method, HttpMethod::Get | HttpMethod::Delete))
    {
        out.push(
            "The trigger reads messages from its body, and a GET or DELETE has none. Make it a POST, PUT or PATCH."
                .to_owned(),
        );
    }
    out.extend(duration_problem(
        "frames.idle",
        frames.idle.as_deref(),
        1_000,
        3_600_000,
    ));
    if frames.content_types.is_empty() {
        out.push(
            "The trigger's frames.contentTypes is empty. Name the content type of a request made of messages."
                .to_owned(),
        );
    }
    let kinds = frames.content_types.iter().chain(&frames.content_type);
    out.extend(content_type_problems("frames.contentTypes", kinds));
    // The first two need the whole body before the first run; the others read it another way.
    for (field, set) in [
        ("signature", http.signature.is_some()),
        ("idempotency", http.idempotency.is_some()),
        ("lines", http.lines.is_some()),
        ("live", http.live.is_some()),
    ] {
        if set {
            out.push(format!(
                "The trigger has \"frames\" and \"{field}\", which do not go together. Keep one."
            ));
        }
    }
    out
}
