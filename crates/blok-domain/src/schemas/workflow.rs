//! The v1 schema of a JSON workflow (`workflows/v1/<name>/<name>.json`), built from the same
//! shapes `crate::ir::Workflow` parses.

use serde_json::{Map, Value, json};

use super::workflow_parts::{http_trigger_props, mcp_trigger, response_props};
use super::{closed, document, duration, map_of, schema_key, string, user_schema};

/// A step's name, as the checker accepts it.
const STEP_NAME: &str = "^[A-Za-z0-9_-]+$";

/// The v1 workflow schema.
pub fn workflow_v1() -> Value {
    let mut doc = document(
        "workflow",
        "BLOK workflow, schema v1",
        "A workflow: a trigger that starts it, the steps that run, and what it answers. Every \
         string value may hold ${} templates over the request, auth, env and earlier steps; a name with \
         other characters than letters, digits, - and _ goes in brackets: ${request.query['page[size]']}.",
    );
    doc.insert("type".to_owned(), json!("object"));
    doc.insert("required".to_owned(), json!(["name"]));
    doc.insert("additionalProperties".to_owned(), json!(false));
    doc.insert("properties".to_owned(), workflow_properties());
    doc.insert("$defs".to_owned(), Value::Object(workflow_defs()));
    Value::Object(doc)
}

fn workflow_properties() -> Value {
    json!({
        "$schema": schema_key(),
        "name": string("The workflow's name, shown in Studio, OpenAPI and run lists."),
        "description": string("What the workflow does: the OpenAPI description of an http route and the description of an MCP tool without its own."),
        "version": string("Its version (\"1.0.0\"); the major is the @<major> of its id (workflows/<file>@1) and defaults to 1."),
        "trigger": { "$ref": "#/$defs/trigger" },
        "tags": tags(),
        "steps": { "$ref": "#/$defs/entries", "description": "What runs, in order: steps, conditions, parallel groups, fails, waits and transactions." },
        "result": { "description": "What the run answers (the http body, the MCP result, a sub-workflow step's output): any JSON, its strings ${} templates. An http route may answer { \"$http\": { \"status\": 204 } } for no body, or { \"$http\": { \"rawText\": \"..\", \"headers\": { \"Content-Type\": \"text/plain\" } } } for a text (rawBase64 for bytes, body for JSON). Without a result the run answers the last step's output." },
        "response": { "$ref": "#/$defs/response" },
        "input": user_schema("What a workflow without a trigger takes as its request.body, as a JSON Schema: the step that runs it is checked against it, and an agent that has the workflow as a tool shows it to the model."),
        "timeout": super::workflow_parts::run_timeout("How long a whole run may take. Past it the run starts no more steps, undoes the finished ones, stops the runs it started and fails with run_timeout (504 on an http route). Wins over blok.json defaults.timeout. A workflow called as a step runs in its caller's time, so its own is not read there."),
        "neverStore": { "type": "boolean", "default": false, "description": "Stores no value of a run (ADR 0083): not its request, its answer, what its steps return, an error's text nor what its nodes log. State, times, sizes and error codes stay. A run a crash cuts short is not resumed: it ends failed with input_not_kept. So no wait, no undo, and no queue, stream, runs or release trigger; an Idempotency-Key sent again gets 409 answer_not_stored. The caller always gets the real answer." },
        "continuous": { "type": "boolean", "default": false, "description": "For a route read over and over, or a cron that mostly finds nothing (ADR 0083): its runs keep no journal, and the passes that change nothing, or fail as an earlier one did, are in the history once a minute. blokctl check refuses it on a workflow that does more than read, ask outside and make one commit on the project database. /metrics counts every pass." }
    })
}

fn tags() -> Value {
    let mut tags = map_of(
        json!({ "type": "string" }),
        "What a run is about, so a person finds it by a value of the business: { \"order\": \"${request.body.orderId}\", \"customer\": \"${auth.subject}\" }. One that reads request, auth and env is kept when the run starts, and one that reads a step or a wait (\"${order.id}\") once that ended; a run that skips the step goes without it. Kept as written for as long as the run, at most 200 characters each. One whose name or path blok.json \"redact\" hides is not kept.",
    );
    tags["maxProperties"] = json!(crate::run_tags::MAX_TAGS);
    tags
}

fn workflow_defs() -> Map<String, Value> {
    let mut defs = Map::new();
    defs.insert("entries".to_owned(), json!({ "type": "array", "items": { "$ref": "#/$defs/entry" }, "description": "Entries that run in order." }));
    defs.insert("entry".to_owned(), json!({
        "description": "One entry of a list of steps: a step, conditions, a parallel group, a fail, a wait or a transaction.",
        "anyOf": [
            { "$ref": "#/$defs/step" }, { "$ref": "#/$defs/conditions" },
            { "$ref": "#/$defs/parallel" }, { "$ref": "#/$defs/fail" },
            { "$ref": "#/$defs/wait" }, { "$ref": "#/$defs/transaction" }
        ]
    }));
    defs.insert("step".to_owned(), step());
    defs.insert("conditions".to_owned(), conditions());
    defs.insert("branch".to_owned(), branch());
    defs.insert(
        "parallel".to_owned(),
        closed(
            "Entries that run at the same time; the run goes on when all of them end.",
            json!({ "parallel": { "$ref": "#/$defs/entries" } }),
            &["parallel"],
        ),
    );
    defs.insert("fail".to_owned(), fail());
    defs.insert("wait".to_owned(), wait());
    defs.insert("transaction".to_owned(), closed(
        "Steps that run in one database transaction: only nodes whose effects are db or db.read, and no wait (a rollback cannot undo anything else).",
        json!({
            "transaction": string("The transaction's name, the key of its steps in the run."),
            "steps": { "$ref": "#/$defs/entries" }
        }),
        &["transaction", "steps"],
    ));
    defs.insert("trigger".to_owned(), trigger());
    defs.insert("response".to_owned(), http_response_schema());
    defs
}

fn step() -> Value {
    closed(
        "A step: one call of a node, or of a workflow of the project.",
        json!({
            "name": { "type": "string", "pattern": STEP_NAME, "description": "The step's name, unique in the workflow: later steps read its output as ${<name>.<field>}." },
            "node": string("The node to call (domain/name@1), or a workflow of this project (workflows/<name>@1): its steps run in this run, keyed under this step, and its result is the step's output."),
            "inputs": { "type": "object", "description": "The node's input, field by field; values are JSON whose strings are ${} templates." },
            "connect": map_of(json!({ "type": "string" }), "The node's connection handle to the name of a managed connection (blokctl connection add), when the two differ."),
            "sealed": map_of(closed("Fields of one connection that a row holds encrypted.", json!({
                "value": string("The encrypted text, a crypto/encrypt@1 ciphertext the run read (${team.rows.0.slack_token})."),
                "key": string("The connection that holds the key, the one crypto/encrypt@1 used (fields secret, kid and previous)."),
                "field": string("The connection's field the text is (botToken; for http/request@1's auth, the header). Without it the text is a JSON object of fields."),
                "aad": string("The aad the text was encrypted with: the id of the row it belongs to, so one customer's text never opens for another.")
            }), &["value", "key"]), "The node's connection handle to a secret kept in a row, one per customer (ADR 0068). The host opens it right before the call, over the fields connect binds, and the run never holds it."),
            "if": string("Runs the step only when this condition holds (${a.b} == 1, &&, ||, !); otherwise it is skipped."),
            "each": string("Runs the step once for every item of this list (${request.body.items}), each reading ${item}; the output is the list of outputs."),
            "concurrency": { "type": "integer", "minimum": 0, "description": "With each: how many items run at once." },
            "until": string("With each: a loop that stops once this holds (${turn.done} == true). It is read after each item, with ${item} and, under the step's own name, what that item answered. The step's inputs read under that name what the item before answered, null for the first (a page's cursor). Items run one at a time, and the next starts only when the one before it ended, whatever it waited for."),
            "deadline": string("How long after the run reaches this step it should have finished (\"15m\", \"2h\", \"1d\"). A durable run past it records deadline_missed once (a log line and a run event), and the step's late end deadline_resolved."),
            "retries": { "type": "integer", "minimum": 0, "description": "How many times a durable run, a queue's job or a stream's record retries this step's retryable error, with a wait that grows each time. It takes the place of its node's contract retries (4 when it has none) and of the trigger's maxAttempts. 0 fails the run on the first error: an http route answers it at once instead of 202 retrying." },
            "onError": { "$ref": "#/$defs/entries", "description": "Entries that run once the step failed for good (after its last retry), before the run fails with the same error, or with the error of a fail entry among them. They read ${error.code}, ${error.message}, ${error.node}, ${error.retryAfterMs} (how long the service asked to wait, else null) and ${error.details} (what the node said besides, else null: http/request@1 gives the { status, body } it was answered)." },
            "catch": closed("Takes the step's failure as data, once it failed for good (after its last retry and its onError), and goes on with the run instead of failing it (a provider that refused a message). The step then reads as one its if skipped.", json!({
                "as": string("The name the error has for the steps after it: ${refused.code}, ${refused.message}, ${refused.node}, ${refused.retryAfterMs} and ${refused.details}. It is null when the step succeeded, so the step's own output is read under \"if\": \"${refused} == null\"."),
                "codes": { "type": "array", "items": { "type": "string" }, "description": "The error codes taken so; any other one fails the run. Every error of the step when absent." },
                "items": { "type": "boolean", "description": "With each: takes the failure of each item and goes on with the others. The step's output keeps the items' order, with null where one failed, and the name is the list of their errors (${refused.0.index}, .code, .message, .node, .retryAfterMs, .details), empty when every item worked. onError then runs only when the step fails the run." }
            }), &["as"]),
            "off": { "type": "boolean", "default": false, "description": "Turns the step off: every run goes past it, as past a step its if leaves out, and what it holds is not checked. blokctl check refuses anything that still reads its output." },
            "neverStore": { "type": "boolean", "default": false, "description": "Stores no value of this step (ADR 0083): not what it returns, its error's text nor what its node logs. After a crash a step that only reads runs again; one with effects never does, and what still needs its output fails the run with output_not_kept. The request a run stores is not covered: put neverStore on the workflow, or pass a reference." },
            "undo": { "$ref": "#/$defs/entries", "description": "Entries that undo the step's effect when a later step fails the run for good, last done first undone." },
            "stream": closed("Sends each piece the step's node writes (ctx.write; its contract has writes) to the caller of a route with stream, as it comes (ADR 0071). On a step that runs a workflow, the pieces are the events its own steps send. Templates read what the step reads, and ${chunk}.", json!({
                "data": { "description": "The event's data, any JSON with ${} templates (${chunk.text}); the piece itself when absent." },
                "event": string("The event's name (delta)."),
                "id": string("The event's id."),
                "if": string("Sends only the pieces this holds for (${chunk.text} != null).")
            }), &[]),
            "output": user_schema("What the node returns at this step, narrower than its contract (a query's rows): later steps are checked against it, and the output is validated against it.")
        }),
        &["name", "node"],
    )
}

fn conditions() -> Value {
    closed(
        "Branches tried in order: the first whose if holds runs, else the else branch, if any.",
        json!({ "conditions": { "type": "array", "items": { "$ref": "#/$defs/branch" } } }),
        &["conditions"],
    )
}

fn branch() -> Value {
    let if_branch = closed(
        "A branch that runs when its condition holds.",
        json!({ "if": string("The condition."), "steps": { "$ref": "#/$defs/entries" } }),
        &["if", "steps"],
    );
    let else_branch = closed(
        "The branch that runs when no condition holds; its value is its entries.",
        json!({ "else": { "$ref": "#/$defs/entries" } }),
        &["else"],
    );
    json!({ "description": "One branch of conditions.", "anyOf": [if_branch, else_branch] })
}

fn fail() -> Value {
    closed(
        "Ends the run with an error.",
        json!({
            "fail": { "type": "string", "pattern": "^[a-z][a-z0-9_]*$", "description": "The error code (snake_case); trigger.http.errors maps it to a status." },
            "message": string("The error's message, a ${} template."),
            "field": string("The form field the error belongs to: a page app's failed form shows the message under it (errors.<field>)."),
            "if": string("Fails only when this condition holds.")
        }),
        &["fail"],
    )
}

fn wait() -> Value {
    let spec = closed(
        "What the run waits for: a duration (for), a time (until) or a signal (event).",
        json!({
            "for": duration("How long to wait (500ms, 30s, 5m, 2h, 1d)."),
            "until": string("An RFC 3339 time (a ${} template) to wait until."),
            "event": string("A signal's name: the run waits until run/signal@1 or POST /__blok/api/runs/:id/signals/:name sends it, and reads it as ${<wait name>.payload}. A ${} template."),
            "timeout": string("How long an event wait waits (3d, 15m; a ${} template) before onTimeout says what happens."),
            "onTimeout": { "enum": ["fail", "continue"], "default": "fail", "description": "When the timeout passes with no signal: fail ends the run with wait_timeout; continue goes on, with ${<wait name>.timedOut} true and a null payload." }
        }),
        &[],
    );
    closed(
        "Pauses a durable run.",
        json!({
            "name": { "type": "string", "pattern": STEP_NAME, "description": "The wait's key in the run's journal (unnamed waits use their position); an event wait's payload reads as ${<name>.payload}." },
            "wait": spec
        }),
        &["wait"],
    )
}

fn trigger() -> Value {
    closed(
        "What starts the workflow. A workflow without one runs only as a step of another or with blokctl run.",
        json!({
            "http": http_trigger_schema(),
            "cron": closed(
                "Runs on a schedule.",
                json!({
                    "schedule": string("A cron expression: five fields (minute hour day-of-month month day-of-week), or six with the second first (\"*/15 * * * * *\" runs every 15 seconds); @hourly, @daily, @weekly, @monthly and @yearly too."),
                    "timezone": string("An IANA time zone (America/Sao_Paulo) the schedule reads in; UTC when absent."),
                    "body": { "description": "The request.body every scheduled run gets." }
                }),
                &["schedule"],
            ),
            "queue": closed(
                "Runs once for every job queued on this queue (queue/enqueue@1 or @blok/queue).",
                json!({
                    "name": string("The queue's name."),
                    "concurrency": { "type": "integer", "minimum": 0, "description": "Jobs run at once per replica (1 when unset)." },
                    "maxAttempts": { "type": "integer", "minimum": 1, "description": "Runs a job gets before it fails for good (3 when unset); a job's own maxAttempts wins." },
                    "deadLetter": { "type": "boolean", "description": "Queue model 2 (ADR 0051, preview): jobs are claimed by priority and dropped past their ttl, a retryable failure waits for a backoff, and a job that fails for good moves to the dead letters (blokctl queue dead, retry) instead of counting as done." },
                    "fair": { "type": "boolean", "description": "Fair queue (ADR 0063): jobs are claimed in turns between their group, lane and key (inputs of queue/enqueue@1), under limits queue/limit@1 changes while the app runs and that hold over every replica. It implies deadLetter; a job's place in the order is orderAt, not priority." }
                }),
                &["name"],
            ),
            "stream": stream_trigger(),
            "channel": closed(
                "Runs in the background when one of these channels speaks (realtime/publish@1, ctx.kv.publish), under serve --workers: one run at a time over every replica. What is said during a run starts one more run after it.",
                json!({
                    "on": { "type": "array", "minItems": 1, "items": { "type": "string", "minLength": 1, "maxLength": 512 }, "description": "The channels that start the workflow: plain names, no ${}." },
                    "every": duration("Also runs after this long with no channel speaking (15s when unset; 1s to 1h): a notice may be lost."),
                    "body": { "description": "The request.body of every run." }
                }),
                &["on"],
            ),
            "runs": closed(
                "Runs when a run of another workflow fails for good, under serve --workers (ADR 0075). It reads ${request.body}: { runId, workflow, kind, step (null when none is known), error: { code, message, node }, startedAt, at, attempt, count (how many like it, of one minute, it speaks for) }. An answer below 500 to a caller who waits for it is no failure, and a run of a workflow with this trigger starts no other.",
                json!({
                    "on": { "type": "array", "minItems": 1, "items": { "enum": ["failed", "stuck", "deadline_missed"] }, "description": "What starts it: failed (no try is left), stuck (an undo failed: a person has to look), deadline_missed (a step was not done by its deadline). failed and stuck when unset." },
                    "workflows": { "type": "array", "minItems": 1, "items": { "type": "string", "minLength": 1 }, "description": "The workflows it hears about: names (billing/charge) or how they begin (billing/*). Every one when unset." }
                }),
                &[],
            ),
            "release": closed(
                "Runs once for each version of the app that is published, under serve --workers (ADR 0082): on one replica, as a durable run, while the app already answers. A version is what the project's files say, so publishing the same files again, a restart and a rollback run nothing. It reads ${request.body}: { version, previous (null the first time) }.",
                json!({}),
                &[],
            ),
            "mcp": mcp_trigger()
        }),
        &[],
    )
}

/// `trigger.stream` (CLOUD-8).
fn stream_trigger() -> Value {
    let retention = closed(
        "How much the stream keeps; serve --workers deletes the rest every minute.",
        json!({
            "maxAge": duration("Records older than this are deleted (7d, 12h)."),
            "maxBytes": { "type": "integer", "minimum": 1, "description": "The oldest records of a partition are deleted while its values hold more bytes than this." }
        }),
        &[],
    );
    let source = closed(
        "Where the records come from when a message broker holds them (ADR 0061): serve --workers keeps this node listening, one per stream over every replica, and stores each message in the stream before the broker hears that it arrived. The trigger then runs as for any stream.",
        json!({
            "node": string("A node whose contract declares the effect stream.source (rabbitmq/listen@1, kafka/listen@1, mqtt/listen@1 in the catalog)."),
            "inputs": { "type": "object", "description": "The node's input: plain values, no ${}." },
            "connect": { "type": "object", "additionalProperties": { "type": "string" }, "description": "The node's connection handles, each bound to a saved connection." }
        }),
        &["node"],
    );
    closed(
        "Runs once for every record appended to this stream (stream/append@1), in order per partition, for one consumer group; the group's offset moves past a record only once its run succeeded, so a failing record is retried (with backoff) before the next one, up to maxAttempts.",
        json!({
            "name": string("The stream's name."),
            "group": string("The consumer group: each group reads every record once, at its own offsets (blokctl stream ls, reset)."),
            "partitions": { "type": "integer", "minimum": 1, "maximum": 256, "description": "Partitions of the stream (1 when unset): records of one key keep their order; partitions run in parallel. A stream only ever gains partitions." },
            "from": { "enum": ["earliest", "latest"], "description": "Where a new group starts: every record kept (earliest, default), or only those appended after it starts (latest)." },
            "retention": retention,
            "source": source,
            "maxAttempts": { "type": "integer", "minimum": 1, "description": "Runs a failing record gets before it moves to the stream <name>.dead, with its error, and the group goes on; an error that is not retryable moves it at once. Unset: the record is retried ever more slowly (up to 5 minutes apart) and holds every record after it in its partition." },
            "compact": { "type": "boolean", "description": "Keep only the newest record of each key (records without a key stay until retention removes them)." }
        }),
        &["name", "group"],
    )
}

/// The JSON Schema of `trigger.http` in a workflow file.
pub fn http_trigger_schema() -> Value {
    closed(
        "Serves the workflow as an http route.",
        http_trigger_props(),
        &["method", "path"],
    )
}

/// The JSON Schema of a workflow's `response`.
pub fn http_response_schema() -> Value {
    closed(
        "What an http route answers besides result: headers and cookies, an Inertia page, or where to send the browser. Values are ${} templates.",
        response_props(),
        &[],
    )
}
