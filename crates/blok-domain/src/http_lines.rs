//! `trigger.http.lines`: a route that reads its body line by line while it arrives (ADR 0062).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::checker::WorkflowShape;
use crate::contract::AuthMode;
use crate::ir::{Entry, HttpMethod, HttpTrigger, Workflow, parse_duration_ms};

/// The largest body an ordinary route takes: it is held in memory and in the run's input.
pub const MAX_BODY_BYTES: u64 = 10 * 1024 * 1024;

/// The longest line when the trigger names none.
const LINE_BYTES: u64 = 1024 * 1024;

/// The longest line a trigger may allow: a batch still fits the 16 MiB line of a worker.
const MAX_LINE_BYTES: u64 = 8 * 1024 * 1024;

const LINGER_MS: u64 = 1_000;
const IDLE_MS: u64 = 60_000;

const LINES_PER_RUN: u32 = 100;
const MAX_LINES_PER_RUN: u32 = 1_000;

/// `"lines": { "run": "workflows/batches/items@1", "batch": 100 }`: the body is NDJSON of any
/// length. `run` gets its lines, at most `batch` at a time and one batch after the other, and the
/// route's own workflow runs once the whole body was taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HttpLines {
    /// The workflow that takes each batch as `${request.body.lines}`.
    pub run: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<u32>,
    /// A longer line is not kept: `run` gets its number, size and first bytes instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_line_bytes: Option<u64>,
    /// Content types taken besides NDJSON's own, for a client that names its body otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content_types: Vec<String>,
    /// A batch runs this long after its first line came, full or not (1 second when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linger: Option<String>,
    /// A sender that sends nothing for this long is given up on (1 minute when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle: Option<String>,
}

impl HttpLines {
    /// Lines handed to one run.
    #[must_use]
    pub fn batch(&self) -> usize {
        self.batch.unwrap_or(LINES_PER_RUN) as usize
    }

    #[must_use]
    pub fn linger_ms(&self) -> u64 {
        millis(self.linger.as_deref()).unwrap_or(LINGER_MS)
    }

    #[must_use]
    pub fn idle_ms(&self) -> u64 {
        millis(self.idle.as_deref()).unwrap_or(IDLE_MS)
    }

    #[must_use]
    pub fn max_line_bytes(&self) -> usize {
        usize::try_from(self.max_line_bytes.unwrap_or(LINE_BYTES)).unwrap_or(usize::MAX)
    }
}

fn millis(raw: Option<&str>) -> Option<u64> {
    raw.and_then(|raw| parse_duration_ms(raw).ok())
}

/// What is wrong with a duration of `lines`.
fn duration_problem(field: &str, raw: Option<&str>, least: u64, most: u64) -> Option<String> {
    match parse_duration_ms(raw?) {
        Err(why) => Some(format!("The trigger's lines.{field}: {why}")),
        Ok(ms) => (!(least..=most).contains(&ms)).then(|| {
            format!("The trigger's lines.{field} must be from {least} to {most} milliseconds.")
        }),
    }
}

/// What is wrong with a trigger's `lines` and `maxBodyBytes`, taken alone.
pub(crate) fn problems(http: &HttpTrigger) -> Vec<String> {
    let mut out = Vec::new();
    if http.max_body_bytes == Some(0) {
        out.push("The trigger's maxBodyBytes must be at least 1.".to_owned());
    }
    let Some(lines) = &http.lines else {
        if http.max_body_bytes.is_some_and(|max| max > MAX_BODY_BYTES) {
            out.push(format!(
                "The trigger's maxBodyBytes is over {MAX_BODY_BYTES}, the most a route holds in memory. Read a longer body with \"lines\"."
            ));
        }
        return out;
    };
    if !(1..=MAX_LINES_PER_RUN).contains(&lines.batch.unwrap_or(1)) {
        out.push(format!(
            "The trigger's lines.batch must be from 1 to {MAX_LINES_PER_RUN}."
        ));
    }
    if !(1..=MAX_LINE_BYTES).contains(&lines.max_line_bytes.unwrap_or(1)) {
        out.push(format!(
            "The trigger's lines.maxLineBytes must be from 1 to {MAX_LINE_BYTES}."
        ));
    }
    if http
        .routes()
        .any(|(method, _)| matches!(method, HttpMethod::Get | HttpMethod::Delete))
    {
        out.push(
            "The trigger reads its body line by line, and a GET or DELETE has none. Make it a POST, PUT or PATCH."
                .to_owned(),
        );
    }
    out.extend(duration_problem(
        "linger",
        lines.linger.as_deref(),
        10,
        60_000,
    ));
    out.extend(duration_problem(
        "idle",
        lines.idle.as_deref(),
        1_000,
        3_600_000,
    ));
    for kind in &lines.content_types {
        if kind.split('/').filter(|part| !part.is_empty()).count() != 2 || kind.contains([';', '*'])
        {
            out.push(format!(
                "The trigger's lines.contentTypes has \"{kind}\". Name a content type alone, like application/json."
            ));
        }
    }
    // Each of these needs the whole body before the first run.
    for (field, set) in [
        ("signature", http.signature.is_some()),
        ("idempotency", http.idempotency.is_some()),
        ("body", http.body.is_some()),
    ] {
        if set {
            out.push(format!(
                "The trigger has \"{field}\", which needs the whole body, and \"lines\", which never holds it. Keep one."
            ));
        }
    }
    out
}

/// Whether each trigger's `lines.run` names a workflow that can take the lines: it exists, does
/// not wait, and fails only with codes the route gives a status.
pub(crate) fn check_targets(
    workflows: &[(String, Workflow)],
    shapes: &BTreeMap<String, WorkflowShape>,
    problems: &mut Vec<String>,
) {
    let by_id: BTreeMap<&str, &Workflow> =
        workflows.iter().map(|(id, wf)| (id.as_str(), wf)).collect();
    for (id, wf) in workflows {
        let http = wf.trigger.as_ref().and_then(|t| t.http.as_ref());
        let Some((http, lines)) = http.and_then(|h| Some((h, h.lines.as_ref()?))) else {
            continue;
        };
        let run = &lines.run;
        let Some(target) = by_id.get(run.as_str()).filter(|_| run != id) else {
            problems.push(format!(
                "{id}: the trigger's lines.run is \"{run}\", which is not another workflow of this app."
            ));
            continue;
        };
        if waits(&target.steps) {
            problems.push(format!(
                "{id}: the trigger's lines.run is {run}, which has a wait. The sender holds the request open meanwhile; take the lines without waiting."
            ));
        }
        for code in shapes.get(run).iter().flat_map(|shape| &shape.errors) {
            if !http.errors.contains_key(code) {
                problems.push(format!(
                    "{id}: {run} takes its lines and can fail with \"{code}\", and the trigger gives that no status, so a caller would get a 500. Give \"{code}\" a status in the trigger's errors."
                ));
            }
        }
    }
}

/// The workflow that takes the lines of this one's route.
pub(crate) fn taker_of(workflow: &Workflow) -> Option<&String> {
    let http = workflow.trigger.as_ref()?.http.as_ref()?;
    http.lines.as_ref().map(|lines| &lines.run)
}

/// What a workflow that takes lines may read of `${auth}`: the loosest sign-in among the routes
/// that hand them over, since it runs with the caller of any of them (BLOK-304), and the workflow
/// of the route that has it.
pub(crate) fn caller_of(
    workflows: &[(String, Workflow)],
    taker: &str,
) -> (AuthMode, Option<String>) {
    let route = |(id, wf): &(String, Workflow)| {
        taker_of(wf).filter(|run| *run == taker)?;
        let auth = wf.trigger.as_ref()?.http.as_ref()?.auth.as_ref();
        Some((auth.map_or(AuthMode::Public, |a| a.mode), Some(id.clone())))
    };
    let looseness = |mode: AuthMode| match mode {
        AuthMode::Public => 0,
        AuthMode::Optional => 1,
        AuthMode::Required => 2,
    };
    let routes = workflows.iter().filter_map(route);
    routes
        .min_by_key(|(mode, _)| looseness(*mode))
        .unwrap_or_default()
}

pub(crate) fn waits(entries: &[Entry]) -> bool {
    entries.iter().any(|entry| match entry {
        Entry::Wait(_) => true,
        Entry::Conditions { conditions } => conditions.iter().any(|branch| match branch {
            crate::ir::Branch::If { steps, .. } | crate::ir::Branch::Else { steps } => waits(steps),
        }),
        Entry::Parallel { parallel } => waits(parallel),
        Entry::Transaction(tx) => waits(&tx.steps),
        Entry::Fail(_) | Entry::Step(_) => false,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::checker::check_workflows;

    fn found(trigger: Value, items: Value) -> String {
        let mut route = json!({
            "name": "items", "trigger": {}, "steps": [step()], "result": "${request.body.lines}"
        });
        route["trigger"]["http"] = trigger;
        let mut set = vec![(
            "workflows/items@1".to_owned(),
            serde_json::from_value(route).unwrap(),
        )];
        if let Value::Array(mut items) = items {
            items.push(step());
            let taker = json!({ "name": "take", "steps": items });
            set.push((
                "workflows/take@1".to_owned(),
                serde_json::from_value(taker).unwrap(),
            ));
        }
        let contract = json!({ "id": "test/n@1", "input": { "type": "object" }, "output": { "type": "object" } });
        let contracts = [(
            "test/n@1".to_owned(),
            serde_json::from_value(contract).unwrap(),
        )];
        check_workflows(&set, &contracts.into()).0.join(" | ")
    }

    fn step() -> Value {
        json!({ "name": "n", "node": "test/n@1" })
    }

    fn route(more: Value) -> Value {
        let mut http =
            json!({ "method": "POST", "path": "/items", "lines": { "run": "workflows/take@1" } });
        if let (Value::Object(http), Value::Object(more)) = (&mut http, more) {
            http.extend(more);
        }
        http
    }

    #[test]
    fn a_route_may_read_lines_with_a_workflow_that_exists() {
        assert_eq!(found(route(json!({})), json!([])), "");
        let missing = found(route(json!({})), Value::Null);
        assert!(missing.contains("not another workflow"), "{missing}");
        let itself = json!({ "lines": { "run": "workflows/items@1" } });
        assert!(found(route(itself), json!([])).contains("not another workflow"));
    }

    #[test]
    fn what_needs_the_whole_body_is_refused_beside_lines() {
        for field in [
            json!({ "idempotency": {} }),
            json!({ "body": { "type": "object" } }),
            json!({ "signature": { "scheme": "github", "secret": "S" } }),
        ] {
            let said = found(route(field.clone()), json!([]));
            assert!(said.contains("which never holds it"), "{field}: {said}");
        }
        assert!(found(route(json!({ "method": "GET" })), json!([])).contains("GET or DELETE"));
    }

    #[test]
    fn the_taker_neither_waits_nor_fails_with_a_code_of_no_status() {
        let waits = json!([{ "name": "w", "wait": { "for": "1m" } }]);
        assert!(found(route(json!({})), waits).contains("has a wait"));
        let fails = json!([{ "fail": "sealed", "message": "Sealed." }]);
        let said = found(route(json!({})), fails.clone());
        assert!(said.contains("\"sealed\""), "{said}");
        assert_eq!(
            found(route(json!({ "errors": { "sealed": 422 } })), fails),
            ""
        );
    }

    #[test]
    fn the_taker_reads_the_caller_when_every_route_signs_in() {
        let step =
            json!({ "name": "who", "node": "test/n@1", "inputs": { "by": "${auth.subject}" } });
        let signed = json!({ "auth": { "mode": "required" } });
        assert_eq!(found(route(signed), json!([step])), "");
        let said = found(route(json!({})), json!([step]));
        assert!(
            said.contains("the route of workflows/items@1, whose lines it takes, does not require"),
            "{said}"
        );
    }

    #[test]
    fn limits_have_bounds() {
        let wide = json!({ "lines": { "run": "workflows/take@1", "batch": 5000, "maxLineBytes": 99_999_999 } });
        let said = found(route(wide), json!([]));
        assert!(
            said.contains("lines.batch") && said.contains("lines.maxLineBytes"),
            "{said}"
        );
        let plain = |max: u64| json!({ "method": "POST", "path": "/x", "maxBodyBytes": max });
        assert_eq!(found(plain(131_072), Value::Null), "");
        assert!(found(plain(MAX_BODY_BYTES + 1), Value::Null).contains("\"lines\""));
        assert!(found(plain(0), Value::Null).contains("at least 1"));
    }
}
