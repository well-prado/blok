//! What waits for somebody: the later pages of a form and n8n's Wait for a call or a form. The run
//! says what it asks in the table `n8n_pages` and waits for an event; three routes of the app, the
//! same for every workflow, show it and send the answer to the run.
use std::collections::BTreeSet;
use std::path::Path;

use blok_domain::BlokError;
use serde_json::{Value, json};

use super::export::{Node, Workflow};
use super::forms::{closing_words, ending, plain};
use super::js::{Js, literal, wrap};
use super::made::{Arg, Code, Made, Shape};
use super::messages::{Door, LATER, door};
use super::triggers::{Answer, Start};
use super::{Files, Translated};
use crate::commands::migrate::next_migration;

const TABLE: &str = "n8n_pages";

/// Whether a node asks something in the middle of a run: a page of a form.
pub(super) fn is_page(node: &Node) -> bool {
    let kind = node.kind.as_str();
    !node.disabled
        && (kind == "form" && node.word("operation") != "completion"
            || kind == "wait" && node.word("resume") == "form")
}

/// Whether the form that starts a workflow has more pages after its own.
pub(super) fn goes_on(wf: &Workflow, trigger: &Node) -> bool {
    let from = wf.find(&trigger.name).into_iter().collect::<Vec<_>>();
    let after = wf.reach(&from, &BTreeSet::new());
    after.iter().any(|at| is_page(&wf.nodes[*at]))
}

/// The workflow of such a form is a run of its own; its route starts it and shows the next page.
pub(super) fn behind_a_door(node: &Node, start: &mut Start) {
    let Some(mut trigger) = start.trigger.take() else {
        return;
    };
    let http = &mut trigger["http"];
    if http.get("form").is_some() {
        http["form"]["done"] = json!({ "goTo": "/form-waiting/{{page}}" });
    }
    http["errors"] = json!({ "invalid_input": 400 });
    start.doors.push(Door {
        suffix: "opened",
        about: "The first page of the form: starts the run, which shows the next ones at /form-waiting/<page>.",
        trigger,
        steps: json!([
            // What nobody can guess: who has it can answer for the person.
            { "name": "address", "node": "id/uuid@1", "inputs": {} },
            { "name": "run", "node": "run/start@1", "inputs": { "workflow": "SELF", "wait": false,
                "input": { "form": "${request.body}", "address": "${address.id}" } } }
        ]),
        result: json!({ "page": "${address.id}" }),
    });
    start.inputs = json!({ "body": "${request.body.form}" });
    start.answer = Answer::Page(ending(node));
    start.review.push(LATER.to_owned());
}

/// Says what a webhook's caller gets once the run waits: its answer cannot wait with it.
pub(super) fn who_waits(wf: &Workflow, made: &[Made], at: usize, start: &mut Start) {
    let sleeps = |n: &usize| matches!(made[*n].shape, Shape::Wait(_) | Shape::Page { .. });
    let after = wf.reach(&[at], &BTreeSet::new());
    if matches!(start.answer, Answer::Http(_)) && after.iter().any(sleeps) {
        start.review.push(
            "once the run waits, its caller gets 202 with the run's id: an answer that must come before goes in a route of its own that starts this one with run/start@1".to_owned(),
        );
    }
}

/// A page of a form, or a Wait that a form ends.
pub(super) fn page(wf: &Workflow, node: &Node) -> Result<Made, String> {
    if !matches!(node.word("authentication"), "" | "none") {
        return Err("a form in the middle of a run that asks who opens it".to_owned());
    }
    let mut js = Js::default();
    let at = |name: &str| {
        let own = format!("options.{name}");
        let given = node.param(&own);
        if given.is_null() {
            node.param(name).clone()
        } else {
            given.clone()
        }
    };
    let mut parts = Vec::new();
    match at("formTitle") {
        Value::Null => {
            // The page of a form without a title has the first one's.
            let first = wf.nodes.iter().find(|n| n.kind == "formTrigger");
            let title = first.map_or("", |n| n.word("formTitle"));
            parts.push(format!("title: {}", literal(&plain(title))));
        }
        title => parts.push(format!("title: {}", js.value(&title))),
    }
    for (name, field) in [("intro", "formDescription"), ("submit", "buttonLabel")] {
        let given = at(field);
        if !given.is_null() {
            parts.push(format!("{name}: {}", js.value(&given)));
        }
    }
    let fields = if node.word("defineForm") == "json" {
        node.param("jsonOutput")
    } else {
        node.param("formFields.values")
    };
    parts.push(format!("fields: {}", js.value(&with_html(fields))));
    // A Wait has the versions of its own: its fields are those of the newest form.
    let version = if node.kind == "form" {
        node.version
    } else {
        2.5
    };
    parts.push(format!("version: {version}"));
    parts.extend(limit(node, &mut js));
    if node.kind == "wait" {
        parts.push(format!("after: {}", closing_words(node)));
    }
    let mut made = waiting(&parts, js, None);
    if !node.param("options.customCss").is_null() {
        made.review.push(
            "its own CSS stays out: the page takes a color and a logo (blok.json defaults.form)"
                .to_owned(),
        );
    }
    made.review.push(
        "who has the address of the page (/form-waiting/<page>) can answer it, as in n8n"
            .to_owned(),
    );
    Ok(made)
}

/// n8n reads the expressions in a field of HTML also when its text is not marked as one.
fn with_html(fields: &Value) -> Value {
    let mut fields = fields.clone();
    for field in fields.as_array_mut().into_iter().flatten() {
        let html = field["html"].as_str().unwrap_or("");
        if html.contains("{{") && !html.starts_with('=') {
            field["html"] = json!(format!("={html}"));
        }
    }
    fields
}

/// A Wait that ends when somebody calls the address of the run.
pub(super) fn hook(node: &Node) -> Result<Made, String> {
    if !matches!(node.word("incomingAuthentication"), "" | "none") {
        return Err("a call that goes on with the run and has a key of its own".to_owned());
    }
    let mut js = Js::default();
    let method = match node.word("httpMethod") {
        "" => "GET",
        method => method,
    };
    let suffix = node.word("options.webhookSuffix").trim_matches('/');
    if suffix.starts_with('=') || suffix.contains('/') {
        return Err("an address whose end is only known when it runs".to_owned());
    }
    let called = [method, suffix].join(" ");
    let mut parts = vec![format!("hook: {}", literal(called.trim()))];
    parts.extend(limit(node, &mut js));
    let mut made = waiting(&parts, js, Some(called.trim()));
    let end = if suffix.is_empty() {
        String::new()
    } else {
        format!("/{suffix}")
    };
    made.review.push(format!(
        "the run goes on with a {method} of /webhook-waiting/<page>{end}, which $execution.resumeUrl gives: set BLOK_PUBLIC_APP_URL to the app's address"
    ));
    made.review
        .push("the headers of that call stay out, so that no run keeps a secret".to_owned());
    if !matches!(node.word("responseMode"), "" | "onReceived") {
        made.review.push("n8n answers that call with what the workflow gives; here the answer says that it goes on".to_owned());
    }
    Ok(made)
}

/// How long it waits, when the step says it.
fn limit(node: &Node, js: &mut Js) -> Option<String> {
    if !node.is_on("limitWaitTime") {
        return None;
    }
    if node.word("limitType") == "atSpecifiedTime" {
        let until = js.value(node.param("maxDateAndTime"));
        return Some(format!("limit: {{ until: {until} }}"));
    }
    let amount = match node.param("resumeAmount") {
        Value::Null => "1".to_owned(),
        amount => js.value(amount),
    };
    let unit = match node.word("resumeUnit") {
        "" => "hours",
        unit => unit,
    };
    Some(format!(
        "limit: {{ amount: {amount}, unit: {} }}",
        literal(unit)
    ))
}

fn waiting(parts: &[String], js: Js, hook: Option<&str>) -> Made {
    let mut ask = Code::new("asked", vec![Arg::Scoped(wrap("{ ", parts, " }"))], js);
    ask.database = Some("db");
    ask.others = vec![
        ("event", "any"),
        ("timeout", "any"),
        ("read", "array"),
        ("from", "object"),
        ("limited", "boolean"),
    ];
    let mut hear = Code::new("heard", Vec::new(), Js::default());
    hear.input = Some(vec![
        ("asked", "object"),
        ("said", "any"),
        ("items", "array"),
    ]);
    hear.errors.push("stopped");
    if hook.is_some() {
        hear.option("hook", "true");
    }
    Made {
        shape: Shape::Page {
            ask: Box::new(ask),
            hear: Box::new(hear),
        },
        outputs: vec!["items".to_owned()],
        became: "a wait for an answer, and the app's route that takes it".to_owned(),
        ..Made::default()
    }
}

/// The step that leaves the last page of a form.
pub(super) fn closing(options: &str) -> Code {
    let mut code = Code::new("closing", Vec::new(), Js::default());
    code.whole_options = Some(options.to_owned());
    code.input = Some(vec![
        ("answers", "array"),
        ("items", "array"),
        ("address", "string"),
    ]);
    code.database = Some("db");
    code
}

/// The table and the routes of every page, unless an import before this one made them.
pub(super) fn write(files: &Files<'_>, dir: &Path, done: &[Translated]) -> Result<(), BlokError> {
    let needed = done
        .iter()
        .any(|one| one.handlers().values().any(Code::uses_pages));
    let list = std::fs::read_dir(dir.join("migrations"));
    let mut names = list.into_iter().flatten().flatten().map(|f| f.file_name());
    if !needed {
        return Ok(());
    }
    if !names.any(|n| n.to_string_lossy().ends_with(&format!("_{TABLE}.sql"))) {
        let name = next_migration(dir, TABLE)?;
        files.write(&format!("migrations/{name}.sql"), MIGRATION)?;
    }
    if dir.join("workflows/v1/n8n/form-page").exists() {
        return Ok(());
    }
    files.write("queries/n8n/answered.sql", ANSWERED)?;
    for (name, export, about, reads, gives, errors) in NODES {
        let folder = format!("nodes/v1/n8n/{name}/{name}");
        let contract = json!({
            "id": format!("n8n/{name}@1"), "description": about,
            "input": object(reads, false), "output": object(gives, true),
            "errors": errors, "effects": ["db.read"],
            "uses": { "modules": ["n8n/lib@1", "n8n/pages@1"] },
            "reuse": { "checked": ["db/query@1"], "why": "It reads what a run brought from n8n waits for, and says it as the route needs it." }
        });
        files.json(&format!("{folder}.contract.json"), &contract)?;
        files.write(
            &format!("{folder}.mjs"),
            &format!("// {about}\nexport {{ {export} as default }} from \"../pages/pages.mjs\";\n"),
        )?;
    }
    for (name, file) in routes() {
        files.json(&format!("workflows/v1/n8n/{name}/{name}.json"), &file)?;
    }
    Ok(())
}

fn object(fields: &[(&str, &str)], closed: bool) -> Value {
    let of = |(name, kind): &(&str, &str)| ((*name).to_owned(), json!({ "type": kind }));
    let all: serde_json::Map<String, Value> = fields.iter().map(of).collect();
    let mut schema = json!({ "type": "object", "properties": all });
    if closed {
        schema["additionalProperties"] = json!(false);
    }
    schema
}

type Fields = &'static [(&'static str, &'static str)];
type Reader = (
    &'static str,
    &'static str,
    &'static str,
    Fields,
    Fields,
    &'static [&'static str],
);

/// Name, function of files/pages.mjs, what it does, input, output and errors.
const NODES: &[Reader] = &[
    (
        "form-asks",
        "page",
        "What the page of a run asks now.",
        &[("params", "object"), ("query", "object")],
        &[
            ("form", "object"),
            ("body", "object"),
            ("wait", "boolean"),
            ("goTo", "string"),
            ("said", "object"),
        ],
        &["not_found"],
    ),
    (
        "waits-for",
        "waiting",
        "The event a run waits for, when a form or this call is what it waits for.",
        &[("page", "string"), ("method", "string"), ("path", "string")],
        &[("event", "string"), ("run", "string")],
        &["conflict", "not_found"],
    ),
    (
        "form-end",
        "ended",
        "The answer a form of several pages ended with: a page, a file or another address.",
        &[("page", "string")],
        &[("answer", "object")],
        &["not_found"],
    ),
];

const ANSWERED: &str = "-- The run has its answer: its page says so until the next one is known.\nUPDATE n8n_pages SET page = next WHERE address = :page AND event = :event\n";

const MIGRATION: &str = "-- What each run of a workflow brought from n8n asks now: a page of a form, or a call it waits for (`hook`: the\n-- method and the end of the address). `next` is what the page says once it was answered, `answer` how a form ended.\n-- `address` is a random name: who has it can answer.\nCREATE TABLE n8n_pages (\n  address TEXT PRIMARY KEY,\n  run TEXT NOT NULL,\n  event TEXT NOT NULL,\n  page TEXT NOT NULL,\n  hook TEXT,\n  next TEXT NOT NULL,\n  answer TEXT,\n  at BIGINT NOT NULL\n);\n";

/// The three routes, by name.
fn routes() -> [(&'static str, Value); 3] {
    [
        ("form-page", form_page()),
        ("webhook-call", webhook_call()),
        ("form-ended", form_ended()),
    ]
}

fn file(name: &str, about: &str, trigger: &Value, steps: &Value, result: &Value) -> Value {
    json!({
        "$schema": "../../../../.blok/project-workflow.schema.json",
        "name": format!("n8n/{name}"), "version": "1.0.0", "description": about,
        "trigger": trigger, "steps": steps, "result": result
    })
}

/// Finds what the run waits for, sends it the answer and turns its page.
fn hand_on(asked: &Value, payload: &Value) -> Value {
    json!([
        { "name": "waits", "node": "n8n/waits-for@1", "inputs": asked },
        { "name": "told", "node": "run/signal@1", "inputs": {
            "run": "${waits.run}", "name": "${waits.event}", "payload": payload } },
        { "name": "answered", "node": "db/write@1", "inputs": { "query": "n8n/answered",
            "params": { "page": "${request.params.page}", "event": "${waits.event}" } } }
    ])
}

fn errors() -> Value {
    json!({ "not_found": 404, "conflict": 409, "run_not_found": 404 })
}

fn form_page() -> Value {
    let mut trigger = door("POST", "/form-waiting/:page", &errors());
    trigger["http"]["form"] = json!({ "title": "Form", "from": "n8n/form-asks@1",
        "done": { "goTo": "/form-waiting/{{page}}" } });
    file(
        "form-page",
        "Shows what a run of a workflow brought from n8n asks, and sends the answers to it.",
        &trigger,
        &hand_on(
            &json!({ "page": "${request.params.page}" }),
            &json!("${request.body}"),
        ),
        &json!({ "page": "${request.params.page}" }),
    )
}

fn webhook_call() -> Value {
    let mut trigger = door("POST", "/webhook-waiting/:page", &errors());
    let others = ["GET", "PUT", "PATCH", "DELETE"];
    let ends = "/webhook-waiting/:page/:suffix";
    let mut aliases: Vec<Value> = others.iter().map(|m| json!({ "method": m })).collect();
    aliases.push(json!({ "path": ends }));
    aliases.extend(others.iter().map(|m| json!({ "method": m, "path": ends })));
    trigger["http"]["aliases"] = Value::Array(aliases);
    trigger["http"]["body"] = json!({});
    file(
        "webhook-call",
        "The call a run of a workflow brought from n8n waits for: goes on with it.",
        &trigger,
        &hand_on(
            &json!({ "page": "${request.params.page}", "method": "${request.method}", "path": "${request.path}" }),
            &json!({ "headers": {}, "params": {}, "query": "${request.query}", "body": "${request.body}" }),
        ),
        &json!({ "message": "Workflow was started" }),
    )
}

fn form_ended() -> Value {
    file(
        "form-ended",
        "The last page of a form of several pages, when it is a page, a file or an address of its own.",
        &door("GET", "/form-ended/:page", &json!({ "not_found": 404 })),
        &json!([{ "name": "end", "node": "n8n/form-end@1", "inputs": { "page": "${request.params.page}" } }]),
        &json!({ "$http": "${end.answer}" }),
    )
}
