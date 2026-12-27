//! The triggers of a chat app that calls the workflow and wants its answer in seconds: a small
//! route checks who called and starts the workflow as a run of its own, as n8n did.
use serde_json::{Value, json};

use super::export::{Node, Workflow};
use super::js::literal;
use super::made::ITEMS;
use super::triggers::{Start, start};

/// A route that stands before a workflow.
#[derive(Debug, Clone)]
pub(super) struct Door {
    /// What comes after the workflow's own name.
    pub suffix: &'static str,
    pub about: &'static str,
    pub trigger: Value,
    /// Its steps; `SELF` stands for the workflow's id.
    pub steps: Value,
    pub result: Value,
}

/// `/slack/<workflow>`, with the step's name too when the workflow has several of them.
pub(super) fn address(wf: &Workflow, node: &Node, app: &str) -> String {
    let alike = |n: &&Node| n.kind == node.kind && !n.disabled;
    if wf.nodes.iter().filter(alike).count() > 1 {
        format!("/{app}/{}/{}", wf.slug, node.slug)
    } else {
        format!("/{app}/{}", wf.slug)
    }
}

pub(super) fn door(method: &str, path: &str, errors: &Value) -> Value {
    json!({ "http": { "method": method, "path": path, "errors": errors } })
}

fn run(input: &str) -> Value {
    json!({ "name": "run", "node": "run/start@1",
        "inputs": { "workflow": "SELF", "wait": false, "input": input } })
}

pub(super) const LATER: &str = "its route answers at once and the work is a run of its own, so the app needs `blokctl serve --workers`";

pub(super) fn whatsapp(wf: &Workflow, node: &Node) -> Start {
    // Every change has an item; one that only says a message was read, when it was asked for.
    let wanted = match node.param("options.messageStatusUpdates") {
        Value::Array(all) if !all.contains(&json!("all")) => format!(
            ".filter(({{ value }}) => !value.statuses || value.statuses.some((s) => {}.includes(s.status)))",
            json!(all)
        ),
        _ => String::new(),
    };
    let body = format!(
        "(input.body?.entry ?? []).flatMap((e) => e.changes ?? []){wanted}.map(({{ value, field }}) => ({{ ...value, field }}))"
    );
    let mut made = start(None, &body, json!({ "body": "${request.body}" }));
    let path = address(wf, node, "whatsapp");
    let connect = json!({ "whatsapp": "whatsapp" });
    made.doors = vec![
        Door {
            suffix: "called",
            about: "Meta's call when a message comes: checks its signature and starts the workflow, so that Meta has its answer in time.",
            trigger: door(
                "POST",
                &path,
                &json!({ "invalid_signature": 401, "invalid_input": 400 }),
            ),
            steps: json!([
                { "name": "from-meta", "node": "whatsapp-cloud/verify-webhook@1", "connect": connect,
                    "inputs": { "signature": "${request.headers.x-hub-signature-256}", "body": "${request.rawBody}" } },
                run("${request.body}")
            ]),
            result: json!({ "received": true }),
        },
        Door {
            suffix: "confirm",
            about: "Meta's question before it sends anything to this address: gives the challenge back when the verify token is the connection's.",
            trigger: door(
                "GET",
                &path,
                &json!({ "forbidden": 403, "invalid_input": 400 }),
            ),
            steps: json!([
                { "name": "confirmed", "node": "whatsapp-cloud/confirm-webhook@1", "connect": connect,
                    "inputs": { "query": "${request.query}" } }
            ]),
            result: json!("${confirmed}"),
        },
    ];
    made.nodes = ["verify-webhook", "confirm-webhook"]
        .map(|n| format!("whatsapp-cloud/{n}@1"))
        .to_vec();
    made.connections
        .push(("whatsapp".to_owned(), "whatsapp".to_owned()));
    made.review = vec![
        format!(
            "give Meta the address {path} and the connection's verifyToken; n8n did it by itself"
        ),
        LATER.to_owned(),
    ];
    made
}

/// Which events start the workflow, in JavaScript about the event `e`.
fn slack_filter(node: &Node, made: &mut Start) -> String {
    let kinds = node.param("trigger").as_array().cloned();
    let kinds = kinds.unwrap_or_default();
    let mut tests = Vec::new();
    if kinds.is_empty() {
        made.review
            .push("it named no event, so every one starts it".to_owned());
    } else if !kinds.contains(&json!("any_event")) {
        tests.push(format!(
            "{}.some((kind) => kind === e.type || kind === e.subtype)",
            json!(kinds)
        ));
    }
    let picked = node.param("channelId");
    let channel = match &picked["value"] {
        Value::Null => picked,
        inner => inner,
    };
    let named = channel.as_str().is_some_and(|c| !c.is_empty());
    if !node.is_on("watchWorkspace") && named {
        let channel = made.code.js.value(channel);
        tests.push(format!(
            "[e.channel?.id ?? e.channel, e.item?.channel].includes({channel})"
        ));
    }
    let ignored = node.param("options.userIds");
    if !ignored.is_null() && *ignored != json!("") {
        // A list, or a text with their ids: n8n takes both.
        let ignored = made.code.js.value(ignored);
        tests.push(format!("!String({ignored}).includes(e.user ?? \"-\")"));
    }
    if tests.is_empty() {
        return String::new();
    }
    format!(".filter((e) => {})", tests.join(" && "))
}

pub(super) fn slack(wf: &Workflow, node: &Node) -> Start {
    let mut made = start(None, "[]", json!({ "body": "${request.body}" }));
    let filter = slack_filter(node, &mut made);
    for (option, why) in [
        ("options.resolveIds", "the names of its people and channels"),
        ("options.downloadFiles", "the files of a message"),
    ] {
        if node.is_on(option) || (option.ends_with("downloadFiles") && node.is_on("downloadFiles"))
        {
            made.missing.push(format!(
                "{why}, which n8n brought with the event: ask for them in a step after it"
            ));
        }
    }
    let body = format!("[input.body?.event ?? input.body ?? {{}}]{filter}");
    made.code.js.ours(&body, ITEMS);
    made.code.args = vec![super::made::Arg::Plain(format!("(input) => {body}"))];
    let path = address(wf, node, "slack");
    made.doors = vec![Door {
        suffix: "called",
        about: "Slack's call when something happens: checks its signature and starts the workflow, so that Slack has its answer in three seconds.",
        trigger: door(
            "POST",
            &path,
            &json!({ "invalid_signature": 401, "invalid_input": 400 }),
        ),
        steps: json!([
            { "name": "heard", "node": "slack/verify-webhook@1", "connect": { "slack": "slack" },
                "inputs": { "signature": "${request.headers.x-slack-signature}",
                    "timestamp": "${request.headers.x-slack-request-timestamp}", "body": "${request.rawBody}" } },
            { "name": "run", "node": "run/start@1", "if": "${heard.challenge} == null",
                "inputs": { "workflow": "SELF", "wait": false, "input": "${heard.event}" } }
        ]),
        result: json!({ "challenge": "${heard.challenge}" }),
    }];
    made.nodes = vec!["slack/verify-webhook@1".to_owned()];
    made.connections
        .push(("slack".to_owned(), "slack".to_owned()));
    made.review.push(format!(
        "give Slack the address {path} in the app's Event Subscriptions, and its signing secret to the connection {}",
        literal("slack")
    ));
    made.review.push(LATER.to_owned());
    made
}
