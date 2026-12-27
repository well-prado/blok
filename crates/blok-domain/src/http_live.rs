//! `trigger.http.live`: a route that answers as things happen (ADR 0064). Its workflow, which only
//! reads, runs again each time one of the route's channels speaks, and what it found is sent on.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::access::{ACCESS_STEP, access_step};
use crate::checker::NodeShape;
use crate::expr::{TemplatePart, parse_template};
use crate::http_lines::waits;
use crate::ir::{HttpTrigger, Workflow, parse_duration_ms};
use crate::problem::{Code, Problem};
use crate::{DB_READ, DB_TOUCH, KV_READ, referenced_units};

/// How long one request lasts when the trigger says nothing: a stream, then a long poll.
const STREAM_MS: u64 = 300_000;
const ANSWER_MS: u64 = 25_000;
/// How often the workflow looks again with no channel speaking, and the least a trigger may ask.
const EVERY_MS: u64 = 15_000;
const MIN_EVERY_MS: u64 = 1_000;
const MAX_TIMEOUT_MS: u64 = 3_600_000;

/// How a live route sends what its workflow finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LiveAs {
    /// `text/event-stream`: every look's events, until the workflow is done or the time is up.
    #[default]
    Sse,
    /// `application/x-ndjson`: as `sse`, each event's data on a line.
    Ndjson,
    /// One ordinary answer, held back while `response.wait` is true (a long poll).
    Answer,
}

/// `"live": { "on": ["run:${request.params.id}"], "as": "sse", "timeout": "5m" }`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HttpLive {
    /// The channels that make the workflow look again (templates over `request`, `auth` and
    /// the `access` rule's output).
    pub on: Vec<String>,
    #[serde(default, rename = "as")]
    pub format: LiveAs,
    /// Where a client starts when it sends no `Last-Event-ID` (a template: `${request.query.after}`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// Looks again after this long with no channel speaking: a notice is a hint and may be lost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every: Option<String>,
    /// How long one request lasts; the client then asks again from where it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    /// A stream that ends before the workflow said `done` (its time, a stopping server, an error)
    /// is cut, for a client that takes a clean end as the last of it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut_unless_done: bool,
}

impl HttpLive {
    /// Milliseconds between two looks with no channel speaking.
    #[must_use]
    pub fn every_ms(&self) -> u64 {
        millis(self.every.as_deref()).unwrap_or(EVERY_MS)
    }

    /// Milliseconds one request lasts.
    #[must_use]
    pub fn timeout_ms(&self) -> u64 {
        millis(self.timeout.as_deref()).unwrap_or(match self.format {
            LiveAs::Answer => ANSWER_MS,
            LiveAs::Sse | LiveAs::Ndjson => STREAM_MS,
        })
    }

    /// Whether it answers with a stream of events.
    #[must_use]
    pub fn streams(&self) -> bool {
        self.format != LiveAs::Answer
    }
}

fn millis(raw: Option<&str>) -> Option<u64> {
    raw.and_then(|raw| parse_duration_ms(raw).ok())
}

/// What is wrong with a workflow's `live`, or with its `response.wait` without one.
pub(crate) fn problems(workflow: &Workflow, http: &HttpTrigger) -> Vec<String> {
    let response = workflow.response.as_ref();
    let waiting = response.is_some_and(|r| r.wait.is_some());
    let Some(live) = &http.live else {
        return waiting
            .then(|| {
                "The response's \"wait\" holds back a live route's answer, and the trigger has no \"live\"."
                    .to_owned()
            })
            .into_iter()
            .collect();
    };
    let mut out = template_problems(live, access_step(workflow).is_some());
    out.extend(duration_problems(live));
    if live.on.is_empty() {
        out.push(
            "The trigger's live.on is empty. Name the channels that make the workflow look again."
                .to_owned(),
        );
    }
    for (field, set) in [
        ("idempotency", http.idempotency.is_some()),
        ("lines", http.lines.is_some()),
    ] {
        if set {
            out.push(format!(
                "The trigger has \"live\" and \"{field}\", which do not go together. Keep one."
            ));
        }
    }
    let leaves =
        |r: &crate::HttpResponse| r.page.is_some() || r.redirect.is_some() || r.location.is_some();
    if response.is_some_and(leaves) {
        out.push(
            "A live route answers with data: take \"page\", \"redirect\" and \"location\" out of its response."
                .to_owned(),
        );
    }
    if live.cut_unless_done && !live.streams() {
        out.push(
            "The trigger's live.cutUnlessDone is for a stream, and live.as is \"answer\". Take it out."
                .to_owned(),
        );
    }
    if live.streams() {
        if waiting {
            out.push(
                "The response's \"wait\" is for live.as \"answer\". A stream waits by itself when a look finds no events."
                    .to_owned(),
            );
        }
        if let Some(Value::Object(result)) = &workflow.result
            && !result.contains_key("events")
        {
            out.push(
                "A live stream's result is { \"events\": [{ \"data\", \"id\"?, \"event\"? }], \"cursor\"?, \"done\"?, \"idleSeconds\"? }, and this one has no \"events\"."
                    .to_owned(),
            );
        }
    } else if !waiting {
        out.push(
            "A route with live.as \"answer\" says when it has nothing to answer yet: set the response's \"wait\" to a condition, like \"${found.rows.0} == null\"."
                .to_owned(),
        );
    }
    out
}

/// A channel's name and the first cursor read the request, the caller and what the route's access
/// rule returned, and nothing another step made.
fn template_problems(live: &HttpLive, access: bool) -> Vec<String> {
    let mut out = Vec::new();
    for name in live.on.iter().filter(|name| name.starts_with("${")) {
        out.push(format!(
            "The trigger's live.on \"{name}\" begins with a value. Begin it with fixed text (run:${{request.params.id}}), which keeps the route's channels apart from the open ones."
        ));
    }
    for (at, text) in live
        .on
        .iter()
        .map(|text| ("live.on", text))
        .chain(live.cursor.iter().map(|text| ("live.cursor", text)))
    {
        match parse_template(text) {
            Err(why) => out.push(format!("The trigger's {at} \"{text}\": {why}")),
            Ok(parts) => {
                for part in parts {
                    let TemplatePart::Path(path) = part else {
                        continue;
                    };
                    let known = match path.first().map(String::as_str) {
                        Some("request" | "auth") => true,
                        Some(ACCESS_STEP) => access,
                        _ => false,
                    };
                    if !known {
                        out.push(format!(
                            "The trigger's {at} \"{text}\" reads ${{{}}}. Only the request, auth and the output of the route's access rule are known before the workflow runs.",
                            crate::expr::path_text(&path)
                        ));
                    }
                }
            }
        }
    }
    out
}

fn duration_problems(live: &HttpLive) -> Vec<String> {
    let mut out = Vec::new();
    for (at, raw, least) in [
        ("live.every", &live.every, MIN_EVERY_MS),
        ("live.timeout", &live.timeout, MIN_EVERY_MS),
    ] {
        let Some(raw) = raw else { continue };
        match parse_duration_ms(raw) {
            Err(why) => out.push(format!("The trigger's {at}: {why}")),
            Ok(ms) if !(least..=MAX_TIMEOUT_MS).contains(&ms) => out.push(format!(
                "The trigger's {at} is \"{raw}\". It is from 1s to 1h."
            )),
            Ok(_) => {}
        }
    }
    out
}

/// Every step of a live route, and of the workflows it calls, only reads this app's own data: it
/// runs again and again, and a run that changes something, waits or calls out is journaled.
pub(crate) fn check_reads(
    workflows: &[(String, Workflow)],
    node: &dyn Fn(&str) -> Option<NodeShape>,
    problems: &mut Vec<Problem>,
) {
    for (id, wf) in workflows {
        let looks = |wf: &Workflow| wf.trigger.as_ref()?.http.as_ref()?.live.clone();
        if looks(wf).is_none() {
            continue;
        }
        let mut todo = vec![id.clone()];
        let mut seen = BTreeSet::new();
        while let Some(unit) = todo.pop() {
            if !seen.insert(unit.clone()) {
                continue;
            }
            if let Some((_, called)) = workflows.iter().find(|(other, _)| *other == unit) {
                if waits(&called.steps) {
                    let line = format!(
                        "{id}: a live route looks again by itself, and {unit} has a wait. Take the wait out."
                    );
                    problems.push(
                        Problem::in_field(Code::UnfitNode, id, "trigger.http.live", line)
                            .at_call(wf, &unit),
                    );
                }
                todo.extend(referenced_units(&called.steps));
                continue;
            }
            let effects = node(&unit).map(|shape| shape.effects).unwrap_or_default();
            if let Some(effect) = effects
                .iter()
                .find(|e| ![DB_READ, DB_TOUCH, KV_READ].contains(&e.as_str()))
            {
                let line = format!(
                    "{id}: a live route runs again and again, so its steps only read the app's own data ({DB_READ}, {KV_READ}, {DB_TOUCH}), and \"{unit}\" declares \"{effect}\"."
                );
                problems.push(
                    Problem::in_field(Code::UnfitNode, id, "trigger.http.live", line)
                        .at_call(wf, &unit),
                );
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::checker::check_workflows;

    fn found(live: &Value, more: Value, effect: &str) -> String {
        let mut wf = json!({
            "name": "runs/watch",
            "trigger": { "http": { "method": "GET", "path": "/runs/:id", "live": live } },
            "steps": [{ "name": "n", "node": "test/n@1" }],
            "result": { "events": [], "cursor": "${request.live.cursor}" }
        });
        if let (Value::Object(wf), Value::Object(more)) = (&mut wf, more) {
            wf.extend(more);
        }
        let set = vec![(
            "workflows/runs/watch@1".to_owned(),
            serde_json::from_value(wf).unwrap(),
        )];
        let contract = json!({ "id": "test/n@1", "input": { "type": "object" },
            "output": { "type": "object" }, "effects": [effect] });
        let contracts = [(
            "test/n@1".to_owned(),
            serde_json::from_value(contract).unwrap(),
        )];
        check_workflows(&set, &contracts.into()).0.join(" | ")
    }

    fn on(more: Value) -> Value {
        let mut live = json!({ "on": ["run:${request.params.id}"] });
        if let (Value::Object(live), Value::Object(more)) = (&mut live, more) {
            live.extend(more);
        }
        live
    }

    #[test]
    fn a_route_that_only_reads_may_stream() {
        assert_eq!(found(&on(json!({})), json!({}), "db.read"), "");
        assert_eq!(found(&on(json!({})), json!({}), "db.touch"), "");
        for effect in ["db", "kv", "http.read"] {
            let said = found(&on(json!({})), json!({}), effect);
            assert!(
                said.contains(&format!("declares \"{effect}\"")),
                "{effect}: {said}"
            );
        }
        let waits = json!({ "steps": [{ "name": "w", "wait": { "for": "1m" } }, { "name": "n", "node": "test/n@1" }] });
        assert!(found(&on(json!({})), waits, "db.read").contains("has a wait"));
    }

    #[test]
    fn channels_read_the_request_only() {
        let said = found(&json!({ "on": ["x:${n.id}"] }), json!({}), "db.read");
        assert!(said.contains("reads ${n.id}"), "{said}");
        let bare = json!({ "on": ["${request.params.id}"] });
        assert!(found(&bare, json!({}), "db.read").contains("begins with a value"));
        assert!(found(&json!({ "on": [] }), json!({}), "db.read").contains("is empty"));
        let param = found(
            &json!({ "on": ["x:${request.params.nope}"] }),
            json!({}),
            "db.read",
        );
        assert!(param.contains("no \":nope\""), "{param}");
    }

    #[test]
    fn channels_read_what_the_access_rule_returned() {
        let live = json!({ "on": ["env:${access.id}"], "cursor": "${access.seen}" });
        let ruled = json!({ "steps": [
            { "name": "access", "node": "test/n@1", "inputs": {} }, { "name": "n", "node": "test/n@1" }
        ] });
        assert_eq!(found(&live, ruled, "db.read"), "");
        let said = found(&live, json!({}), "db.read");
        assert!(said.contains("reads ${access.id}"), "{said}");
        let later = json!({ "steps": [
            { "name": "n", "node": "test/n@1" }, { "name": "access", "node": "test/n@1" }
        ] });
        assert!(found(&live, later, "db.read").contains("reads ${access.id}"));
    }

    #[test]
    fn a_long_poll_says_when_it_has_nothing() {
        let answer = on(json!({ "as": "answer" }));
        let said = found(&answer, json!({}), "db.read");
        assert!(said.contains("\"wait\""), "{said}");
        let waits = json!({ "response": { "wait": "${request.live.cursor} == null" } });
        assert_eq!(found(&answer, waits.clone(), "db.read"), "");
        assert!(found(&on(json!({})), waits, "db.read").contains("is for live.as \"answer\""));
    }

    #[test]
    fn a_stream_answers_with_events_and_has_bounds() {
        let result = json!({ "result": { "rows": [] } });
        assert!(found(&on(json!({})), result, "db.read").contains("no \"events\""));
        let page = json!({ "response": { "page": "Runs/Show" } });
        assert!(found(&on(json!({})), page, "db.read").contains("answers with data"));
        for (field, raw) in [("every", "1ms"), ("timeout", "2h"), ("every", "soon")] {
            let said = found(&on(json!({ field: raw })), json!({}), "db.read");
            assert!(said.contains(&format!("live.{field}")), "{raw}: {said}");
        }
        let live: HttpLive = serde_json::from_value(on(json!({ "timeout": "1m" }))).unwrap();
        assert_eq!((live.timeout_ms(), live.every_ms()), (60_000, 15_000));
    }

    #[test]
    fn only_a_live_route_reads_request_live() {
        let mut wf = json!({
            "name": "a/b", "trigger": { "http": { "method": "GET", "path": "/a" } },
            "steps": [{ "name": "n", "node": "test/n@1" }], "result": "${request.live.cursor}"
        });
        let check = |wf: &Value| {
            let shape = |_: &str| Some(NodeShape::default());
            crate::check_workflow(&serde_json::from_value(wf.clone()).unwrap(), &shape)
                .problems
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" | ")
        };
        assert!(
            check(&wf).contains("which only a route with \"live\" has"),
            "{}",
            check(&wf)
        );
        wf["response"] = json!({ "wait": "${n} == null" });
        assert!(check(&wf).contains("has no \"live\""), "{}", check(&wf));
    }
}
