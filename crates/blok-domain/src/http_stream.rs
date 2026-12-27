//! `trigger.http.stream` and a step's `stream` (ADR 0071): the pieces a node writes while it works
//! go to the caller as they come.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::access::ACCESS_STEP;
use crate::expr::{TemplatePart, parse_template};
use crate::http_lines::waits;
use crate::ir::{Branch, Entry, HttpTrigger, Workflow};
use crate::problem::{Code, Problem};
use crate::referenced_units;
use crate::response::MaxAge;

/// How the pieces go out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamAs {
    /// `text/event-stream`.
    #[default]
    Sse,
    /// `application/x-ndjson`: each event's data on a line.
    Ndjson,
}

/// `"stream": { "as": "sse" }` on an http trigger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpStream {
    #[serde(default, rename = "as")]
    pub format: StreamAs,
}

/// `"stream": { "data": "${chunk.text}", "event": "delta" }` on a step: the event each piece its
/// node writes becomes. Templates over what the step reads, and `chunk`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepStream {
    /// The event's data; the piece itself when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Sends only the pieces this holds for.
    #[serde(default, rename = "if", skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
}

/// What is wrong with a route's `stream`.
pub(crate) fn problems(workflow: &Workflow, http: &HttpTrigger) -> Vec<String> {
    if http.stream.is_none() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (field, set) in [
        ("live", http.live.is_some()),
        ("lines", http.lines.is_some()),
        ("frames", http.frames.is_some()),
        ("idempotency", http.idempotency.is_some()),
    ] {
        if set {
            out.push(format!(
                "The trigger has \"stream\" and \"{field}\", which do not go together. Keep one."
            ));
        }
    }
    let mut before = BTreeSet::from(["request", "auth", "env"]);
    if !steps_before(&workflow.steps, &mut before) {
        out.push(
            "The trigger has \"stream\", and no step sends anything while it works. Give the step whose node writes its answer in pieces a \"stream\", or take the trigger's out."
                .to_owned(),
        );
    }
    if !matches!(&workflow.result, Some(Value::Object(result)) if result.contains_key("events")) {
        out.push(
            "A streamed route's result is { \"events\": [{ \"data\", \"id\"?, \"event\"? }] }, what is sent after the last piece ([] for nothing), and this one has no \"events\"."
                .to_owned(),
        );
    }
    if let Some(response) = &workflow.response {
        out.extend(response_problems(response, &before));
    }
    out
}

/// Whether a step of `entries` streams; `names` gets the steps that ended before it, whose output
/// the answer's headers may read.
fn steps_before<'a>(entries: &'a [Entry], names: &mut BTreeSet<&'a str>) -> bool {
    entries.iter().any(|entry| match entry {
        Entry::Step(step) => {
            if step.stream.is_none() {
                names.insert(&step.name);
            }
            step.stream.is_some()
        }
        // Branches run side by side, or one of them runs: what one made is not there for all.
        Entry::Parallel { parallel } => {
            let mut inside = BTreeSet::new();
            let streams = parallel
                .iter()
                .filter(|one| steps_before(std::slice::from_ref(*one), &mut inside))
                .count();
            if streams == 0 {
                names.append(&mut inside);
            }
            streams > 0
        }
        Entry::Conditions { conditions } => {
            let mut inside = BTreeSet::new();
            let streams = conditions
                .iter()
                .filter(|branch| match branch {
                    Branch::If { steps, .. } | Branch::Else { steps } => {
                        steps_before(steps, &mut inside)
                    }
                })
                .count();
            if streams == 0 {
                names.append(&mut inside);
            }
            streams > 0
        }
        Entry::Transaction(tx) => steps_before(&tx.steps, names),
        Entry::Fail(_) | Entry::Wait(_) => false,
    })
}

/// The answer's status, headers and cookies leave with the first piece, so they read only what is
/// known by then.
fn response_problems(response: &crate::HttpResponse, before: &BTreeSet<&str>) -> Vec<String> {
    let mut out = Vec::new();
    for (field, set) in [
        ("page", response.page.is_some()),
        ("redirect", response.redirect.is_some()),
        ("location", response.location.is_some()),
        ("wait", response.wait.is_some()),
        ("flash", !response.flash.is_empty()),
    ] {
        if set {
            out.push(format!(
                "A streamed route answers with events: take \"{field}\" out of its response."
            ));
        }
    }
    let headers = response.headers.iter();
    let cookies = response.cookies.iter().flat_map(|(name, cookie)| {
        let age = match &cookie.max_age {
            Some(MaxAge::From(text)) => Some(text),
            _ => None,
        };
        std::iter::once(&cookie.value)
            .chain(age)
            .map(move |text| (name, text))
    });
    let status = "status".to_owned();
    let status = response.status.iter().map(|text| (&status, text));
    for (name, text) in headers.chain(cookies).chain(status) {
        for part in parse_template(text).unwrap_or_default() {
            let TemplatePart::Path(path) = part else {
                continue;
            };
            let root = path.first().map_or("", String::as_str);
            if !before.contains(root) && root != ACCESS_STEP {
                out.push(format!(
                    "The response's \"{name}\" reads ${{{}}}, and a streamed route's status, headers and cookies leave with the first piece. Read the request, auth or a step before the one that streams.",
                    crate::expr::path_text(&path)
                ));
            }
        }
    }
    out
}

/// A wait would leave the caller with an open stream that nothing continues.
pub(crate) fn check_waits(workflows: &[(String, Workflow)], problems: &mut Vec<Problem>) {
    let streams = |wf: &Workflow| {
        let http = wf.trigger.as_ref().and_then(|t| t.http.as_ref());
        http.is_some_and(|http| http.stream.is_some())
    };
    for (id, wf) in workflows.iter().filter(|(_, wf)| streams(wf)) {
        let mut todo = vec![id.clone()];
        let mut seen = BTreeSet::new();
        while let Some(unit) = todo.pop() {
            let Some((_, called)) = workflows.iter().find(|(other, _)| *other == unit) else {
                continue;
            };
            if !seen.insert(unit.clone()) {
                continue;
            }
            if waits(&called.steps) {
                let line = format!(
                    "{id}: its caller holds the stream open, and {unit} has a wait, which ends the request. Start that part as a run of its own (run/start@1)."
                );
                problems.push(
                    Problem::in_field(Code::UnfitNode, id, "trigger.http.stream", line)
                        .at_call(wf, &unit),
                );
            }
            todo.extend(referenced_units(&called.steps));
        }
    }
}
