//! What starts a workflow: each trigger of the original becomes a workflow file of its own.
use super::messages::Door;
use serde_json::{Value, json};

use super::export::{Node, Workflow, slug};
use super::js::{Js, literal};
use super::made::{Arg, Code};

/// What the route answers.
#[derive(Debug, Clone)]
pub(super) enum Answer {
    /// Nobody waits: a schedule, a stream.
    None,
    /// The items of the last step, for the workflow that called this one.
    Items,
    /// The `answer` step's options.
    Http(String),
    /// The last page of a form of several pages: the same options, kept for the page's route.
    Page(String),
}

/// A handler that is written whole.
#[derive(Debug, Clone)]
pub(super) struct Extra {
    pub slug: String,
    pub contract: Value,
    pub handler: String,
}

#[derive(Debug, Clone)]
pub(super) struct Start {
    /// The workflow file's `trigger`; none when another workflow or a person runs it.
    pub trigger: Option<Value>,
    /// More schedules, each a small workflow that runs this one.
    pub also: Vec<Value>,
    /// Steps before the first one.
    pub before: Vec<Value>,
    pub code: Code,
    pub inputs: Value,
    pub answer: Answer,
    /// Routes that stand before it, in workflows of their own.
    pub doors: Vec<Door>,
    /// An MCP server, by its name in blok.json `mcp.servers`: its tools are the workflows.
    pub server: Option<(String, Value)>,
    pub extra: Vec<Extra>,
    /// Ready Nodes it needs, and the connections: provider and name.
    pub nodes: Vec<String>,
    pub connections: Vec<(String, String)>,
    pub missing: Vec<String>,
    pub review: Vec<String>,
}

pub(super) fn start(trigger: Option<Value>, body: &str, inputs: Value) -> Start {
    let mut js = Js::default();
    js.ours(body, &super::service::helpers());
    let mut code = Code::new("start", vec![Arg::Plain(format!("(input) => {body}"))], js);
    let of = |v: &Value| v.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>());
    let names = of(&inputs).unwrap_or_default();
    let known = |n: &String| {
        ["body", "query", "params", "headers", "items", "questions"]
            .into_iter()
            .find(|k| k == n)
            .map(|k| (k, "any"))
    };
    code.input = Some(names.iter().filter_map(known).collect());
    code.outputs = vec!["items".to_owned()];
    Start {
        trigger,
        also: Vec::new(),
        before: Vec::new(),
        code,
        inputs,
        answer: Answer::None,
        doors: Vec::new(),
        server: None,
        extra: Vec::new(),
        nodes: Vec::new(),
        connections: Vec::new(),
        missing: Vec::new(),
        review: Vec::new(),
    }
}

impl Start {
    /// Puts the workflow's folder where a route names a Node of its own.
    pub(super) fn fit(&mut self, group: &str) {
        for extra in &mut self.extra {
            extra.contract["id"] = json!(format!("{group}/{}@1", extra.slug));
        }
        let route = self.trigger.as_mut();
        let route = route.and_then(|t| t.pointer_mut("/http/auth/verify/node"));
        let server = self.server.as_mut();
        let server = server.and_then(|(_, s)| s.pointer_mut("/auth/verify/node"));
        for node in [route, server].into_iter().flatten() {
            let named = node.as_str().unwrap_or("");
            *node = json!(named.replace("GROUP/", &format!("{group}/")));
        }
    }
}

/// `reads_headers`: some step reads what the webhook's headers said.
pub(super) fn translate(wf: &Workflow, at: usize, reads_headers: bool) -> Start {
    let node = &wf.nodes[at];
    match node.kind.as_str() {
        "webhook" => webhook(wf, node, reads_headers),
        "scheduleTrigger" | "cron" | "interval" => schedule(wf, node),
        "manualTrigger" | "start" => Start {
            answer: Answer::Items,
            ..start(None, "({})", json!({}))
        },
        "executeWorkflowTrigger" => Start {
            answer: Answer::Items,
            ..start(
                None,
                "(input.items?.length ? input.items : [{}])",
                json!({ "items": "${request.body.items}" }),
            )
        },
        "formTrigger" => super::forms::trigger(wf, node),
        "chatTrigger" | "manualChatTrigger" => chat(wf),
        "telegramTrigger" => telegram(wf, node),
        "whatsAppTrigger" => super::messages::whatsapp(wf, node),
        "slackTrigger" => super::messages::slack(wf, node),
        "mcpTrigger" => mcp(wf, node),
        "errorTrigger" => failed(wf),
        _ => super::hooks::translate(wf, node)
            .unwrap_or_else(|| stream(wf, node).unwrap_or_else(|why| other(node, why))),
    }
}

fn other(node: &Node, why: Option<String>) -> Start {
    let why = why.unwrap_or_else(|| {
        format!("nothing starts it: \"{}\" has no translation, so give the workflow a trigger that sends its items in the body", node.kind)
    });
    Start {
        missing: vec![why],
        answer: Answer::Items,
        ..start(
            None,
            "(input.body?.items ?? input.body ?? {})",
            json!({ "body": "${request.body}" }),
        )
    }
}

// ------------------------------------------------------------------ routes

pub(super) fn route(method: &str, path: &str) -> Value {
    json!({ "http": { "method": method, "path": path, "body": {} } })
}

fn webhook(wf: &Workflow, node: &Node, reads_headers: bool) -> Start {
    let given = node.param("httpMethod");
    let list: Vec<&str> = match given {
        Value::Array(all) => all.iter().filter_map(Value::as_str).collect(),
        given => vec![given.as_str().unwrap_or("GET")],
    };
    let mut path = node.word("path").trim_matches('/').to_owned();
    if path.is_empty() || path.starts_with('=') {
        path = format!("{}/{}", wf.slug, node.slug);
    }
    let first = list.first().copied().unwrap_or("GET");
    let mut trigger = route(first, &format!("/webhook/{path}"));
    if list.len() > 1 {
        let more = |m: &&str| json!({ "method": m });
        trigger["http"]["aliases"] = list.iter().skip(1).map(more).collect();
    }
    if matches!(first, "GET" | "HEAD")
        && list.len() == 1
        && let Some(http) = trigger["http"].as_object_mut()
    {
        http.remove("body");
    }
    let mut inputs = json!({
        "params": "${request.params}", "query": "${request.query}", "body": "${request.body}"
    });
    let mut body = "{ headers: {}, params: input.params ?? {}, query: input.query ?? {}, body: input.body ?? {} }".to_owned();
    if reads_headers {
        inputs["headers"] = json!("${request.headers}");
        body = body.replace("headers: {}", "headers: withoutKeys(input.headers)");
    }
    let mut made = start(Some(trigger), &format!("({body})"), inputs);
    if reads_headers {
        made.code.js.helpers.insert("withoutKeys".to_owned());
        made.review.push(
            "the headers reach the steps without authorization and cookie, so that no run keeps a secret"
                .to_owned(),
        );
    }
    made.answer = webhook_answer(node, &mut made.review);
    let auth = auth(node, &mut made);
    if let (Some(auth), Some(trigger)) = (auth, &mut made.trigger) {
        trigger["http"]["auth"] = auth;
    }
    made
}

/// A server of the app, whose tools are the workflows of what hangs from it (see `tools.rs`).
fn mcp(wf: &Workflow, node: &Node) -> Start {
    let given = node.word("path").trim_matches('/');
    let path = if given.is_empty() || given.starts_with('=') {
        format!("{}/{}", wf.slug, node.slug)
    } else {
        given.to_owned()
    };
    let mut made = start(None, "({})", json!({}));
    let mut server = json!({ "path": format!("/mcp/{path}"), "title": node.name });
    if node.version < 2.0 {
        made.review.push(format!(
            "n8n answered at /mcp/{path}/sse: BLOK speaks the newer Streamable HTTP, so give the clients /mcp/{path}"
        ));
    }
    match auth(node, &mut made) {
        Some(auth) => server["auth"] = auth,
        None => made.review.push(format!(
            "anyone who knows the address may use its tools, as in n8n: write an `auth` in blok.json mcp.servers, by the name {}",
            server_name(wf, node)
        )),
    }
    made.server = Some((server_name(wf, node), server));
    made
}

pub(super) fn server_name(wf: &Workflow, node: &Node) -> String {
    format!("{}-{}", wf.slug, node.slug)
}

fn webhook_answer(node: &Node, review: &mut Vec<String>) -> Answer {
    let mut js = Js::default();
    let mut parts = Vec::new();
    let code = [
        node.param("responseCode"),
        node.param("options.responseCode.values.responseCode"),
    ];
    if let Some(code) = code.iter().find_map(|v| v.as_u64()) {
        parts.push(format!("status: {code}"));
    }
    let headers: Vec<String> = node
        .param("options.responseHeaders.entries")
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| {
            let name = super::js::key(h["name"].as_str()?);
            Some(format!("{name}: {}", js.value(&h["value"])))
        })
        .collect();
    if !headers.is_empty() {
        parts.push(format!(
            "headers: {}",
            super::js::wrap("{ ", &headers, " }")
        ));
    }
    match node.word("responseMode") {
        "lastNode" => {
            parts.push("mode: \"last\"".to_owned());
            for (from, to) in [
                ("responseData", "data"),
                ("options.responsePropertyName", "property"),
            ] {
                if !node.word(from).is_empty() {
                    parts.push(format!("{to}: {}", literal(node.word(from))));
                }
            }
        }
        "responseNode" => parts.push("mode: \"node\"".to_owned()),
        _ => {
            review.push(
                "n8n answers this webhook before it works; here the answer comes at the end. For long work, queue it with queue/enqueue@1"
                    .to_owned(),
            );
            if !node.word("options.responseData").is_empty() {
                parts.push(format!(
                    "text: {}",
                    literal(node.word("options.responseData"))
                ));
            }
        }
    }
    Answer::Http(super::js::wrap("{ ", &parts, " }"))
}

const KEY: &str = r#"import { createHash, timingSafeEqual } from "node:crypto";

const digest = (value) => createHash("sha256").update(String(value ?? "")).digest();

export default async function execute(input, ctx) {
  const key = ctx.connections.key;
  const expected = EXPECTED;
  if (!expected || !timingSafeEqual(digest(input.credential), digest(expected))) {
    throw Object.assign(new Error("The key is not the one this route expects."), { code: "invalid_key" });
  }
  return { subject: "webhook" };
}
"#;

/// The node that checks the caller's key, and its connection.
fn auth(node: &Node, made: &mut Start) -> Option<Value> {
    let kind = node.word("authentication");
    let (header, expected, about) = match kind {
        "" | "none" => return None,
        "jwtAuth" => {
            made.review.push(
                "its callers sign in with a JWT: set BLOK_JWT_SECRET (or BLOK_JWT_JWKS_URL) to the key n8n used"
                    .to_owned(),
            );
            return Some(json!({ "mode": "required" }));
        }
        "bearerAuth" => ("", "key.value", "a Bearer token"),
        "basicAuth" => (
            "authorization",
            "key.user && `Basic ${Buffer.from(`${key.user}:${key.password}`).toString(\"base64\")}`",
            "a user and a password",
        ),
        _ => ("x-api-key", "key.value", "a key in a header"),
    };
    let own = format!("{}-key", node.slug);
    let label = node.credentials.first().map_or(own.as_str(), |(_, n)| n);
    let connection = slug(label, "webhook-key");
    if header == "x-api-key" {
        made.review.push(format!(
            "write in its auth.header the header n8n looked at: the file does not say it, so \"{header}\" was written"
        ));
    }
    let contract = json!({
        "id": "ID",
        "description": "Checks the credential a caller sends.",
        "input": { "type": "object", "properties": { "credential": { "type": "string" } }, "required": ["credential"] },
        "output": { "type": "object", "properties": { "subject": { "type": "string" } }, "required": ["subject"], "additionalProperties": false },
        "errors": ["invalid_key"],
        "effects": [],
        "connections": { "key": { "provider": "custom" } },
        "reuse": { "checked": ["crypto/hmac-verify@1"], "why": format!("What n8n listened to took {about}, kept in a connection.") }
    });
    made.extra.push(Extra {
        slug: own.clone(),
        contract,
        handler: KEY.replace("EXPECTED", expected),
    });
    let mut auth = json!({
        "mode": "required",
        "verify": { "node": format!("GROUP/{own}@1"), "connect": { "key": connection } }
    });
    if !header.is_empty() {
        auth["header"] = json!(header);
    }
    let kind = if kind == "basicAuth" {
        "basic"
    } else {
        "custom"
    };
    made.connections.push((kind.to_owned(), connection));
    Some(auth)
}

fn chat(wf: &Workflow) -> Start {
    let body = "({ sessionId: input.body?.sessionId, action: \"sendMessage\", chatInput: input.body?.chatInput ?? \"\" })";
    let mut made = start(
        Some(route("POST", &format!("/chat/{}", wf.slug))),
        body,
        json!({ "body": "${request.body}" }),
    );
    made.answer = Answer::Http("{ mode: \"last\" }".to_owned());
    made.review.push(
        "n8n draws the chat; here the route takes { chatInput, sessionId } from a page of yours and answers the last step's item. Anyone can call it until its trigger has an auth"
            .to_owned(),
    );
    made
}

fn telegram(wf: &Workflow, node: &Node) -> Start {
    let path = super::messages::address(wf, node, "telegram");
    let mut made = start(
        Some(route("POST", &path)),
        "(input.body ?? {})",
        json!({ "body": "${request.body}" }),
    );
    made.before.push(json!({
        "name": "from-telegram", "node": "telegram/verify-webhook@1",
        "connect": { "telegram": "telegram" },
        "inputs": {
            "secretToken": "${request.headers.x-telegram-bot-api-secret-token}",
            "body": "${request.rawBody}"
        }
    }));
    made.nodes.push("telegram/verify-webhook@1".to_owned());
    made.connections
        .push(("telegram".to_owned(), "telegram".to_owned()));
    made.answer = Answer::Http("{ text: \"\" }".to_owned());
    made.review.push(
        "tell Telegram the new address with telegram/set-webhook@1, with the secret of the connection"
            .to_owned(),
    );
    made
}

// ------------------------------------------------------------------ schedules

/// A run of another workflow failed: the item says what n8n's said, as its documentation shows it.
fn failed(wf: &Workflow) -> Start {
    let body = "[{ execution: { id: input.body.runId, url: `/__blok/api/v1/runs/${input.body.runId}`, \
        error: { message: input.body.error.message, name: input.body.error.code }, \
        lastNodeExecuted: input.body.step, mode: 'trigger' }, \
        workflow: { id: input.body.workflow, name: input.body.workflow } }]";
    let mut runs = json!({ "on": ["failed", "stuck"] });
    if !wf.hears.is_empty() {
        let groups: Vec<String> = wf.hears.iter().map(|g| format!("{g}/*")).collect();
        runs["workflows"] = json!(groups);
    }
    let mut made = start(
        Some(json!({ "runs": runs })),
        body,
        json!({ "body": "${request.body}" }),
    );
    if wf.hears.is_empty() {
        made.review.push(
            "no workflow of this import named it for its errors, so it hears of every one: name them in `runs.workflows`"
                .to_owned(),
        );
    }
    made.review.push(
        "it runs under `--workers`, failures alike within a minute start it once (`count` says how many), and the workflow and step it names are the ones here"
            .to_owned(),
    );
    made
}

fn schedule(wf: &Workflow, node: &Node) -> Start {
    let zone = wf.zone.clone();
    let body = format!(
        "moment(Date.now(), {})",
        literal(zone.as_deref().unwrap_or("UTC"))
    );
    let (mut crons, mut review) = (Vec::new(), Vec::new());
    let rules = match node.kind.as_str() {
        "cron" => node.param("triggerTimes.item"),
        _ => node.param("rule.interval"),
    };
    let every_day = vec![json!({})];
    let single = vec![node.params.clone()];
    let rules = match node.kind.as_str() {
        "interval" => &single,
        _ => rules
            .as_array()
            .filter(|r| !r.is_empty())
            .unwrap_or(&every_day),
    };
    for rule in rules {
        let cron = if node.kind == "scheduleTrigger" {
            interval(rule, &mut review)
        } else {
            old_interval(rule)
        };
        match cron {
            Some(cron) => crons.push(cron),
            None => {
                review.push("one of its schedules could not be read: write its cron".to_owned());
            }
        }
    }
    let of = |cron: &String| {
        let mut trigger = json!({ "cron": { "schedule": cron } });
        if let Some(zone) = &zone {
            trigger["cron"]["timezone"] = json!(zone);
        }
        trigger
    };
    let mut made = start(crons.first().map(of), &body, json!({}));
    made.also = crons.iter().skip(1).map(of).collect();
    made.code.js.helpers.insert("moment".to_owned());
    if zone.is_none() {
        review
            .push("the workflow had no time zone of its own: its schedule reads in UTC".to_owned());
    }
    if crons.is_empty() {
        made.missing
            .push("its schedule could not be read: write the trigger's cron".to_owned());
    }
    made.review = review;
    made
}

fn step(every: u64) -> String {
    if every <= 1 {
        "*".to_owned()
    } else {
        format!("*/{every}")
    }
}

/// One rule of the Schedule Trigger as a cron expression.
fn interval(rule: &Value, review: &mut Vec<String>) -> Option<String> {
    let n = |name: &str, or: u64| match &rule[name] {
        Value::Null => Some(or),
        given => given
            .as_u64()
            .or_else(|| constant(given.as_str()?)?.parse().ok()),
    };
    let (minute, hour) = (n("triggerAtMinute", 0)?, n("triggerAtHour", 0)?);
    let uneven = |every: u64, of: u64| every > 1 && !of.is_multiple_of(every);
    let mut check = |every: u64, of: u64| {
        if uneven(every, of) {
            review.push(format!(
                "\"every {every}\" does not fit evenly: the count starts again each hour, day or month"
            ));
        }
    };
    Some(match rule["field"].as_str().unwrap_or("days") {
        "seconds" => {
            let every = n("secondsInterval", 30)?;
            check(every, 60);
            format!("{} * * * * *", step(every))
        }
        "minutes" => {
            let every = n("minutesInterval", 5)?;
            check(every, 60);
            format!("{} * * * *", step(every))
        }
        "hours" => {
            let every = n("hoursInterval", 1)?;
            check(every, 24);
            format!("{minute} {} * * *", step(every))
        }
        "days" => {
            let every = n("daysInterval", 1)?;
            check(every, 1);
            format!("{minute} {hour} {} * *", step(every))
        }
        "weeks" => {
            if n("weeksInterval", 1)? > 1 {
                review.push("it ran every few weeks: here it runs every week".to_owned());
            }
            let days: Vec<String> = match rule["triggerAtDay"].as_array() {
                Some(days) => days
                    .iter()
                    .filter_map(Value::as_u64)
                    .map(|d| d.to_string())
                    .collect(),
                None => vec!["0".to_owned()],
            };
            format!("{minute} {hour} * * {}", days.join(","))
        }
        "months" => {
            let every = n("monthsInterval", 1)?;
            check(every, 12);
            let day = n("triggerAtDayOfMonth", 1)?;
            format!("{minute} {hour} {day} {} *", step(every))
        }
        "cronExpression" => cron_text(rule["expression"].as_str()?)?,
        _ => return None,
    })
}

/// `={{ 12 }}` says no more than `12`: the text of an expression that reads nothing.
fn constant(text: &str) -> Option<&str> {
    let text = text.trim_start_matches('=').trim();
    let Some(inside) = text.strip_prefix("{{") else {
        return Some(text);
    };
    let inside = inside.strip_suffix("}}")?.trim();
    let bare = inside.trim_matches(['"', '\'', '`']);
    Some(bare).filter(|text| !text.contains(['$', '(', '"', '\'', '`']))
}

fn cron_text(text: &str) -> Option<String> {
    let text = constant(text)?;
    let fields = text.split_whitespace().count();
    (text.starts_with('@') || fields == 5 || fields == 6).then(|| text.to_owned())
}

/// The old Cron and Interval nodes.
fn old_interval(rule: &Value) -> Option<String> {
    let n = |name: &str, or: u64| rule[name].as_u64().unwrap_or(or);
    let (minute, hour) = (n("minute", 0), n("hour", 14));
    if let Some(unit) = rule["unit"].as_str() {
        let every = step(n("value", n("interval", 1)));
        return Some(match unit {
            "seconds" => format!("{every} * * * * *"),
            "minutes" => format!("{every} * * * *"),
            _ => format!("0 {every} * * *"),
        });
    }
    Some(match rule["mode"].as_str().unwrap_or("everyDay") {
        "everyMinute" => "* * * * *".to_owned(),
        "everyHour" => format!("{minute} * * * *"),
        "everyDay" => format!("{minute} {hour} * * *"),
        "everyWeek" => {
            let day = rule["weekday"].as_str().unwrap_or("1");
            format!("{minute} {hour} * * {day}")
        }
        "everyMonth" => format!("{minute} {hour} {} * *", n("dayOfMonth", 1)),
        "everyX" => format!("0 {} * * *", step(n("value", 2))),
        "custom" => cron_text(rule["cronExpression"].as_str()?)?,
        _ => return None,
    })
}

// ------------------------------------------------------------------ services that are watched

/// A service looked at every so often: a stream fed by the catalog's `listen` Node.
fn stream(wf: &Workflow, node: &Node) -> Result<Start, Option<String>> {
    let (source, handle, inputs, body) = watched(node)?;
    let name = format!("{}-{}", wf.slug, node.slug);
    let mut trigger = json!({ "stream": {
        "name": name, "group": name, "maxAttempts": 5,
        "source": { "node": source, "inputs": inputs }
    } });
    if !handle.is_empty() {
        trigger["stream"]["source"]["connect"] = json!({ handle: handle });
    }
    let mut made = start(Some(trigger), body, json!({ "body": "${request.body}" }));
    made.nodes.push(source.to_owned());
    if !handle.is_empty() {
        made.connections
            .push((handle.to_owned(), handle.to_owned()));
    }
    made.review.push(
        "one run for each new thing, not one run for all that came together; compare its filters with the original's"
            .to_owned(),
    );
    Ok(made)
}

/// The Node that listens, its connection, its inputs and the item each record gives.
type Watched = (&'static str, &'static str, Value, &'static str);

/// A choice of the node, by its id; nothing when it is made while the workflow runs.
fn picked(node: &Node, path: &str) -> Option<String> {
    let given = node.param(path);
    let value = if given["__rl"] == Value::Bool(true) {
        &given["value"]
    } else {
        given
    };
    let text = value.as_str().unwrap_or_default();
    (!text.is_empty() && !text.starts_with('=')).then(|| text.to_owned())
}

fn need(node: &Node, path: &str) -> Result<String, Option<String>> {
    picked(node, path).ok_or_else(|| Some(format!("the workflow does not say its \"{path}\"")))
}

/// Whether the node watches for new things or for changed ones.
fn on(node: &Node, created: &str) -> Value {
    let event = node.word("event");
    json!(if event.is_empty() || event == created {
        "created"
    } else {
        "changed"
    })
}

fn watched(node: &Node) -> Result<Watched, Option<String>> {
    Ok(match node.kind.as_str() {
        "gmailTrigger" => ("gmail/listen@1", "gmail", json!({}), GMAIL),
        "emailReadImap" => ("imap/listen@1", "imap", json!({}), PLAIN),
        "rssFeedReadTrigger" => (
            "rss/listen@1",
            "",
            json!({ "url": need(node, "feedUrl")? }),
            RSS,
        ),
        "microsoftOutlookTrigger" => {
            let mut inputs = json!({});
            if let Some(folder) = node.param("filters.foldersToInclude")[0].as_str() {
                inputs["folder"] = json!(folder);
            }
            ("msgraph/listen-mail@1", "msgraph", inputs, OUTLOOK)
        }
        "airtableTrigger" => {
            let inputs = json!({
                "baseId": need(node, "baseId")?, "table": need(node, "tableId")?,
                "modifiedField": need(node, "triggerField")?
            });
            ("airtable/listen@1", "airtable", inputs, PLAIN)
        }
        "notionTrigger" => {
            let inputs = json!({ "databaseId": need(node, "databaseId")?, "on": on(node, "pageAddedToDatabase") });
            ("notion/listen@1", "notion", inputs, PLAIN)
        }
        _ => return watched_google(node),
    })
}

fn watched_google(node: &Node) -> Result<Watched, Option<String>> {
    Ok(match node.kind.as_str() {
        "googleDriveTrigger" => {
            let mut inputs = json!({ "on": on(node, "fileCreated") });
            if let Some(folder) = picked(node, "folderToWatch") {
                inputs["folderId"] = json!(folder);
            }
            ("google-drive/listen@1", "drive", inputs, PLAIN)
        }
        "googleSheetsTrigger" if matches!(node.word("event"), "" | "rowAdded") => {
            let tab = node.param("sheetName")["cachedResultName"].as_str();
            let tab = match tab {
                Some(tab) => tab.to_owned(),
                None => need(node, "sheetName")?,
            };
            let inputs = json!({ "spreadsheetId": need(node, "documentId")?, "sheet": tab });
            ("google-sheets/listen@1", "sheets", inputs, SHEET)
        }
        "googleCalendarTrigger"
            if matches!(node.word("triggerOn"), "" | "eventCreated" | "eventUpdated") =>
        {
            let changed = node.word("triggerOn") == "eventUpdated";
            let inputs = json!({
                "calendarId": need(node, "calendarId")?,
                "on": if changed { "changed" } else { "created" }
            });
            ("google-calendar/listen@1", "calendar", inputs, EVENT)
        }
        _ => return Err(None),
    })
}

const PLAIN: &str = "(input.body ?? {})";
const EVENT: &str = "appointment(input.body)";
const OUTLOOK: &str = "({ ...input.body, bodyPreview: input.body?.preview, receivedDateTime: input.body?.receivedAt })";
const GMAIL: &str =
    "({ ...input.body, From: input.body?.from, To: input.body?.to, Subject: input.body?.subject })";
const RSS: &str = "({ ...input.body, pubDate: input.body?.published, isoDate: input.body?.published, content: input.body?.summary, contentSnippet: input.body?.summary, guid: input.body?.id })";
const SHEET: &str = "({ row_number: input.body?.row, ...input.body?.values })";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_schedule_becomes_a_cron() {
        let mut notes = Vec::new();
        let mut of = |rule: Value| interval(&rule, &mut notes).unwrap_or_default();
        assert_eq!(of(json!({})), "0 0 * * *");
        assert_eq!(
            of(json!({ "triggerAtHour": 8, "triggerAtMinute": 30 })),
            "30 8 * * *"
        );
        assert_eq!(
            of(json!({ "field": "minutes", "minutesInterval": 15 })),
            "*/15 * * * *"
        );
        assert_eq!(
            of(json!({ "field": "weeks", "triggerAtDay": [1, 5], "triggerAtHour": 9 })),
            "0 9 * * 1,5"
        );
        assert_eq!(
            of(json!({ "field": "cronExpression", "expression": "=0 7 * * 1-5" })),
            "0 7 * * 1-5"
        );
        assert_eq!(
            of(json!({ "triggerAtHour": "={{ 7 }}", "triggerAtMinute": "=15" })),
            "15 7 * * *"
        );
        assert_eq!(
            of(json!({ "field": "cronExpression", "expression": "={{ '0 6 * * *' }}" })),
            "0 6 * * *"
        );
        let read = json!({ "field": "cronExpression", "expression": "={{ $json.when }}" });
        assert_eq!(of(read), "");
        assert_eq!(notes, Vec::<String>::new());
        assert_eq!(
            interval(
                &json!({ "field": "minutes", "minutesInterval": 7 }),
                &mut notes
            ),
            Some("*/7 * * * *".to_owned())
        );
        assert_eq!(notes.len(), 1);
    }
}
