//! The parts of the workflow schema an http route and an MCP tool share: triggers, auth, rate
//! limits and the response.

use serde_json::{Value, json};

use super::{boolean, closed, duration, map_of, string, strings, user_schema};

/// The properties of `trigger.http`.
pub(crate) fn http_trigger_props() -> Value {
    let status = json!({ "type": "integer", "minimum": 100, "maximum": 599 });
    json!({
        "method": { "enum": ["GET", "POST", "PUT", "PATCH", "DELETE"], "description": "The http method." },
        "path": { "type": "string", "pattern": "^/", "description": "The route's path; :name segments read as ${request.params.name}." },
        "aliases": {
            "type": "array",
            "items": closed(
                "Another route of this workflow; what it leaves out is the trigger's own.",
                json!({
                    "method": { "enum": ["GET", "POST", "PUT", "PATCH", "DELETE"], "description": "The http method (the trigger's when absent)." },
                    "path": { "type": "string", "pattern": "^/", "description": "The path (the trigger's when absent). It names every :param of the trigger's own path." }
                }),
                &[],
            ),
            "description": "Other routes that run this same workflow, instead of a copy of it: [{ \"path\": \"/api/v1/orders\" }, { \"method\": \"PUT\" }]. They share the rest of the trigger, the count of its rateLimit and its idempotency keys included."
        },
        "query": user_schema("The query string's schema, or { \"$ref\": \"../../../schemas/<name>.json\" }: each value becomes the integer, number or boolean its property declares, its defaults fill what the request left out, and a query it refuses answers 400 invalid_request."),
        "body": user_schema("The request body's schema, or { \"$ref\": \"../../../schemas/<name>.json\" }: the text of a form (a form post, an Inertia visit) becomes the integer, number or boolean its property declares, and an empty input for a field that is not text counts as left out (null when the field takes null); JSON from any other client is checked as it came, so \"\" or \"100\" for an integer is refused. Its defaults fill what the body left out, and a body it refuses answers 422 invalid_request with an error per field (a page app's form goes back with them as errors.<field>)."),
        "accept": string("The one content type a body may have, like `application/json` (which `application/*+json` is too). A body of another type, a form included, answers 415 `unsupported_media_type`; JSON is then checked as it came even when a page's form sent it, so an empty number is refused and never counts as not sent. A request with no body passes."),
        "status": { "type": "integer", "minimum": 100, "maximum": 599, "description": "The status of a successful answer (200 when absent)." },
        "errors": map_of(status, "An error code (a node's declared error or a fail entry's) to the http status it answers with, over blok.json defaults.httpErrors."),
        "signature": signature(),
        "auth": auth(),
        "idempotency": closed(
            "Replays the first answer to a retry with the same Idempotency-Key header (ADR 0028). A route that moves money sets required.",
            json!({
                "required": boolean("A request without the Idempotency-Key header is refused with 400."),
                "ttl": duration("How long the answer is kept after the request ends (24h when absent)."),
                "cookie": string("The cookie of a session the app opens itself (sid): an anonymous caller's keys are scoped by its value, so a stored answer goes only to that session. A caller BLOK signed in is scoped by its subject anyway."),
                "retryOn": strings("Error codes, each one in this trigger's errors, whose answer frees the key: a retry with the same key runs again instead of getting the stored error (a 503 the caller should try again). Only for errors that mean nothing was done.")
            }),
            &[],
        ),
        "rateLimit": rate_limit(),
        "lines": lines(),
        "frames": frames(),
        "maxBodyBytes": { "type": "integer", "minimum": 1, "description": "A longer body answers 413 payload_too_large (10 MiB when absent, which is also the most a route without lines may take; no limit with lines; the messages of frames count one by one, by maxFrameBytes)." },
        "requireBody": boolean("A request with no body, or whose body is the JSON null, answers 422 invalid_request (errorBody.codes may name it body_required). Without it both are read as {}, which a body schema with no required field takes."),
        "fromAnySite": boolean("Takes a write that a page of any other site sent, as a SAML provider sends its answer or a payment page its return: such a write is refused with 403 cross_origin_request when a cookie comes along. The run sees none of what a browser sends by itself: request.cookies is empty, and so are the Cookie header and an Authorization that is not Bearer. Anybody can send it anything, so the workflow must check what came (a signature, a state it gave out once). It goes with no auth."),
        "live": live(),
        "stream": closed("Sends the pieces its steps' nodes write while they work, as they come (ADR 0071): each step with a stream says what goes out. Then the result, { events: [{ data, id?, event? }] }, ends it. An error before the first piece is an ordinary answer; after it, an event named error.", json!({
            "as": { "enum": ["sse", "ndjson"], "description": "sse (text/event-stream, when absent) or ndjson (each event's data on a line)." }
        }), &[]),
        "errorBody": closed(
            "The shape of this route's errors on the wire, for an app that keeps another server's API (over blok.json defaults.errorBody). It covers every error BLOK writes: a step's, the body schema's, auth's, the rate limit's. An answer the workflow itself gives keeps its own.",
            error_body_props(),
            &[],
        ),
        "refused": closed(
            "Hands a request BLOK refused before this workflow ran (its body, query or content type, its sign-in, its signature: any 4xx but a rate limit's) to another workflow, for an app that keeps every request it was sent. The caller's answer stays as it was, and goes out once that run ended, failed or not.",
            json!({
                "run": string("The workflow that hears of it (workflows/requests/refused@1). It gets this request (params, query, headers, and auth when the caller had signed in) with ${request.body} = { status, code, answer, body }: the answer the caller gets, with its status and the error's code, and the body as it was sent. Nothing of it was checked.")
            }),
            &["run"],
        ),
        "form": closed(
            "Serves a page on GET at this route's path that asks for the body, made from its schema, and answers the browser that sends it with a page too (ADR 0080). It works without JavaScript. A form sent twice counts once. The JSON clients of the route stay as they are.",
            form_props(),
            &["title"],
        ),
        "cors": closed(
            "Lets pages of other sites call this route from the browser, over blok.json defaults.cors (ADR 0065). BLOK answers the browser's OPTIONS with no run and no sign-in, and every answer of the route, a refusal too, carries the headers that let the page read it. Cookies are never part of it: the page sends a token.",
            cors_props(),
            &["origins"],
        )
    })
}

fn form_props() -> Value {
    let mut props = json!({
        "title": string("The page's title."),
        "from": string("A node that says what to ask each time the page opens or is sent, in place of the trigger's body (forms/page@1). It gets { params, query } and only reads. It returns { form: { title?, intro?, submit?, fields?, done? }, body: the schema }, or { wait: true } while the next form is not known (the page looks again by itself), { goTo: \"/path\" }, or { said: { title?, text? } } when there is nothing to ask."),
        "intro": string("A paragraph under the title."),
        "submit": string("The button's text (\"Send\" when absent, in the page's language)."),
        "done": {
            "description": "What the person sees once the workflow answered: a text, or { title, text, goTo }. {{name}} reads the answer's field (the run's runId when the workflow waits).",
            "anyOf": [
                { "type": "string" },
                closed("The page after the form.", json!({
                    "title": string("Its title."),
                    "text": string("Its text."),
                    "goTo": { "type": "string", "pattern": "^/", "description": "Goes to this path of the app instead, such as the next step's form (/apply/{{runId}}/documents)." }
                }), &[])
            ]
        },
        "fields": {
            "type": "array",
            "minItems": 1,
            "description": "The fields to ask for, in order. Every property of the body when absent: the required ones as \"required\" lists them, then the others by name.",
            "items": { "anyOf": [
                { "type": "string" },
                closed("A field with its words.", json!({
                    "name": string("The body's property."),
                    "label": string("The question (the name in words when absent)."),
                    "help": string("A line under it (the property's description when absent)."),
                    "options": map_of(json!({ "type": "string" }), "What a person reads for each value of an enum.")
                }), &["name"])
            ] }
        },
        "captcha": closed("Shows a captcha, which needs JavaScript. The workflow's first step checks it: captcha/verify@1 with \"token\": \"${request.captcha}\".", json!({
            "provider": { "enum": ["turnstile", "hcaptcha"], "description": "Whose widget." },
            "siteKey": string("The widget's public key.")
        }), &["provider", "siteKey"])
    });
    if let (Value::Object(props), Value::Object(look)) = (&mut props, form_look_props()) {
        props.extend(look);
    }
    props
}

/// The look of a form, on the trigger and in blok.json `defaults.form`.
pub(crate) fn form_look_props() -> Value {
    json!({
        "lang": { "enum": ["en", "pt-BR"], "description": "The language of the page's own texts (en when absent)." },
        "color": { "type": "string", "pattern": "^#[0-9A-Fa-f]{6}$", "description": "The app's color (#0a7d4f), for the button and the focus ring." },
        "logo": string("A picture above the title: a path of the app (/logo.svg) or an https:// address.")
    })
}

fn lines() -> Value {
    closed(
        "Reads an NDJSON body (application/x-ndjson, one JSON value per line) while it arrives, never holding it whole (ADR 0062). Each batch of lines is one run of the workflow in run, one after the other; once the body ended, this workflow runs with ${request.body} = { lines, tooLarge, batches, totals }. A sender that breaks off, or sends again, leaves batches already taken: run must take the same line twice without harm.",
        json!({
            "run": string("The workflow that takes the lines (workflows/batches/items@1). It gets this request (params, query, headers, auth) with ${request.body.lines}: [{ index, value }], or { index, value: null, error: line_too_large, bytes, head } for a line over maxLineBytes. The whole numbers it answers with add up in ${request.body.totals} of this workflow; if it fails, the request ends with that error."),
            "batch": { "type": "integer", "minimum": 1, "maximum": 1000, "description": "Lines per run at most (100 when absent). A run also starts at 4 MiB, or when linger has passed." },
            "maxLineBytes": { "type": "integer", "minimum": 1, "maximum": 8_388_608, "description": "The longest line kept (1 MiB when absent)." },
            "contentTypes": strings("Content types taken besides application/x-ndjson, application/ndjson and application/jsonl, for a client that names its NDJSON otherwise ([\"application/json\"])."),
            "linger": duration("A batch runs this long after its first line came, full or not (1s when absent, 10ms to 1m). A model's answer sent word by word wants 50ms."),
            "idle": duration("A sender that sends nothing for this long gets 408 (1m when absent, 1s to 1h).")
        }),
        &["run"],
    )
}

fn frames() -> Value {
    closed(
        "Talks both ways inside one request (ADR 0067): the client sends messages with their length in front (s2s, gRPC and Connect framing), and each one is answered while the body is still open. Each message is one run of the workflow in run, in order. A request of another content type is an ordinary run of this workflow. Needs HTTP/2 from most clients (blokctl serve and dev take h2c, blokctl edge h2). A client that loses an answer sends the message again: run must take it twice without harm.",
        json!({
            "run": string("The workflow that takes each message (workflows/chats/take@1). It gets this request (params, query, headers, auth) with ${request.body.frame} (the message in base64, without its length) and ${request.body.index} (from 0). Its result is { frame?: the answer in base64, end?: true to close the response after it }. If the first one fails, the answer is that error; a later one cuts the connection."),
            "prefix": closed("Where a message says how long it is.", json!({
                "skip": { "type": "integer", "minimum": 0, "maximum": 16, "description": "Bytes before the length that are part of the message (0 when absent; gRPC and Connect: 1, the flags)." },
                "bytes": { "type": "integer", "minimum": 1, "maximum": 4, "description": "Bytes of the length, big-endian, which counts what comes after it (s2s: 3; gRPC and Connect: 4)." }
            }), &["bytes"]),
            "contentTypes": strings("The content types of a request made of messages ([\"s2s/proto\"])."),
            "contentType": string("The content type of the answer (the request's own when absent)."),
            "maxFrameBytes": { "type": "integer", "minimum": 1, "maximum": 8_388_608, "description": "The largest message taken (1 MiB when absent); a larger one ends the request with 413." },
            "idle": duration("A client that sends nothing for this long is given up on (1m when absent, 1s to 1h).")
        }),
        &["run", "prefix", "contentTypes"],
    )
}

fn live() -> Value {
    closed(
        "Runs this workflow, which only reads (db.read, kv.read, db.touch), again each time a channel speaks, and sends what it finds (ADR 0064). It reads ${request.live}: { cursor (null at first; then the last answer's, or the client's Last-Event-ID), look (from 1), last }.",
        json!({
            "on": strings("The channels that make it look again, templates over request, auth and the output of the route's access rule: [\"run:${request.params.id}\"], [\"env:${access.id}\"]. realtime/publish@1, ctx.kv.publish and the realtime API speak on them; what they send is not passed on, only that something happened."),
            "as": { "enum": ["sse", "ndjson", "answer"], "description": "sse (when absent) and ndjson stream events until done or timeout: result is { events: [{ data, id?, event? }], cursor?, done? }, and no events means nothing new. answer sends one ordinary answer, held back while response.wait is true (a long poll)." },
            "cursor": string("Where a client that sends no Last-Event-ID starts: a template, ${request.query.after}."),
            "every": duration("Looks again after this long with no channel speaking, since a notice can be lost (15s when absent, 1s to 1h)."),
            "timeout": duration("How long one request lasts (5m when absent, 25s for answer, at most 1h). The client then asks again from its cursor."),
            "cutUnlessDone": boolean("Cuts a stream that ends before the result said done (its timeout, a server that stops, an error) instead of closing it, for a client that takes a clean end as the last of it and only comes back after a broken one.")
        }),
        &["on"],
    )
}

/// The properties of a `cors`, on a route or under a prefix in blok.json.
pub(crate) fn cors_props() -> Value {
    json!({
        "origins": { "type": "array", "items": { "type": "string" }, "minItems": 1, "description": "The sites whose pages may call (https://app.example.com: a scheme and a host, no path), or [\"*\"] for any." },
        "headers": strings("The request headers a page may send (authorization, content-type); whatever it asks for when absent."),
        "expose": strings("The answer's headers a page may read (x-total), or [\"*\"] for all; without it, only the few a browser always shows."),
        "maxAge": { "type": "integer", "minimum": 0, "maximum": 86_400, "description": "Seconds a browser remembers the answer to OPTIONS (300 when absent)." }
    })
}

/// The properties of an `errorBody`, on a route or under a prefix in blok.json.
pub(crate) fn error_body_props() -> Value {
    let body = "Any JSON, with ${code}, ${message}, ${status}, ${details} (the error's own data), ${fields} (the body schema's problems by field), ${problems} (the same as a list of sentences), ${path} (as it was asked for, with its query), ${timestamp} (ISO 8601), ${retryAfter} (seconds) and, where a limit of blok.json rateLimits counted, ${limit}, ${remaining} and ${reset} (unix ms); a field whose name has no value is left out. { \"error\": \"${message}\" }";
    let headers = "Header name to a template as body has ({ \"x-should-retry\": \"false\" }); one that renders to nothing sends no header. They go";
    let kind = "The error's content type instead of application/json (application/problem+json). With one that is not JSON (text/html; charset=utf-8) a body that is a text goes out as it is.";
    json!({
        "body": { "description": body },
        "contentType": string(kind),
        "headers": map_of(json!({ "type": "string" }), &format!("{headers} on every error.")),
        "codes": map_of(
            closed("What is different for this error code.", json!({
                "body": { "description": body },
                "contentType": string(kind),
                "headers": map_of(json!({ "type": "string" }), &format!("{headers} on this error, over those of every error.")),
                "status": { "type": "integer", "anyOf": [{ "minimum": 400, "maximum": 599 }, { "enum": [301, 302, 303, 307, 308] }], "description": "The status it answers with; one that sends a browser on (303) needs the header location, where ${path} and the others go percent-encoded: /login?returnTo=${path}." }
            }), &[]),
            "An error code (invalid_request, unauthenticated, rate_limited, one of your own) to its own body, status or headers. More precise ones come first: invalid_json (a body that is not JSON, else invalid_request), body_required (none sent to a route with requireBody, else invalid_request) and the code of the error your auth.verify node refused the credential with (else unauthenticated), whose message ${message} then is.",
        )
    })
}

fn signature() -> Value {
    closed(
        "Checks a webhook's signature before the run; a request that fails it answers 401.",
        json!({
            "scheme": { "enum": ["standard", "stripe", "github", "hmac", "token", "blok"], "description": "How the sender signs: Standard Webhooks, Stripe, GitHub, a plain HMAC of the body, the shared secret itself in a header (token: Asaas and most Brazilian PSPs; it signs nothing, so read the event again at its source), or another BLOK app's @blok/webhooks delivery (x-blok-signature)." },
            "secret": string("The name of the environment variable holding the signing secret (never the secret itself). While <NAME>_PREVIOUS is set too, its value is accepted beside it, for a rotation."),
            "header": string("With the hmac scheme: the header carrying the signature; with token: the header carrying the secret."),
            "encoding": { "enum": ["hex", "base64"], "description": "With the hmac scheme: how the signature is encoded (hex when absent)." },
            "prefix": string("With the hmac or token scheme: what comes before the signature or the secret in its header (sha256=, Bearer ).")
        }),
        &["scheme", "secret"],
    )
}

/// Who may call an http route or an MCP tool.
pub(crate) fn auth() -> Value {
    closed(
        "Who may call: public (anyone, the default), optional (anyone; ${auth} is null for an anonymous caller) or required (a signed-in caller, else 401). Never read ${auth.*} unless mode is required or optional.",
        json!({
            "mode": { "enum": ["required", "optional", "public"], "description": "public when absent." },
            "roles": strings("The caller needs one of these roles, else 403."),
            "scopes": strings("The caller needs all of these scopes, else 403."),
            "verify": { "anyOf": [{ "type": "string" }, closed("The node, the connections it reads its secrets from and the headers it reads.", json!({
                "node": string("The node's id."),
                "connect": map_of(json!({ "type": "string" }), "The node's connection handles to the project's connections, as a step's connect."),
                "headers": { "type": "array", "items": { "type": "string" }, "description": "Request headers the node gets beside the credential, as { credential, headers }, by lowercase name; one the request does not carry is absent." },
                "ip": boolean("The node also gets the caller's address, as { credential, ip }: the one ${request.ip} reads. When the host cannot tell it, the call answers 503 instead of asking the node without it.")
            }), &["node"])], "description": "A node that checks the app's own credentials (API keys): called with { credential }, the request's Bearer token, when the host's sign-in does not know it. Its output { subject, tenantId?, roles?, scopes?, claims? } is ${auth}, and rateLimit and idempotency count by that subject (for blok.json rateLimits it may add rateLimit: { key?, name? }: whose allowance is spent, and which limit); an error it declares answers 401 before any run. Its effects may only read (db.read, db.touch, kv.read, http.read, network.read). One that reads a secret is { \"node\": \"keys/verify@1\", \"connect\": { \"key\": \"signing\" } }. When the caller is known only with more of the request (the project it names in a header), add \"headers\": [\"x-project\"]. errorBody gives an error of the node a status of its own." },
            "header": string("The request header auth.verify's credential comes in (x-api-key), for clients that send no Authorization. A request that carries it signs in by it alone; one without it signs in as usual. \"authorization\" gives the node the whole of it, scheme included, for a client that writes ApiKey <key>. No run, log or Studio page shows its value."),
            "access": string("The rule of blok.json access the caller must pass (ADR 0060). It runs as the workflow's first step, before anything else, and its output reads as ${access.<field>}. In a project with access rules every http route and MCP tool names one.")
        }),
        &[],
    )
}

/// At most so many calls per caller.
pub(crate) fn rate_limit() -> Value {
    closed(
        "At most limit calls per caller in each per window, on each replica unless shared (a burst of limit, refilled evenly); the next call gets 429 (ADR 0028).",
        json!({
            "limit": { "type": "integer", "minimum": 1, "description": "Calls per window." },
            "per": duration("The window (1m, 1h)."),
            "by": { "enum": ["subject", "ip"], "description": "Whose calls count: the signed-in subject, or the caller's IP when anonymous (subject, the default), or always the IP." },
            "shared": boolean("Count in the project database, so every replica shares one limit (a sliding window; one round trip per call). While the database does not answer, each replica counts alone.")
        }),
        &["limit", "per"],
    )
}

/// `trigger.mcp`: the workflow as a tool on `POST /mcp`.
pub(crate) fn mcp_trigger() -> Value {
    closed(
        "Serves the workflow as a tool for agents on POST /mcp; the tool's arguments are ${request.body.*}. It answers the JSON of result, or a text of its own with { \"$http\": { \"rawText\": \"..\", \"status\": 404 } }, where a status of 400 or more marks the answer as an error.",
        json!({
            "server": string("The server that has the tool, by its name in blok.json mcp.servers: only that one lists it and calls it. Absent, POST /mcp has it."),
            "tool": string("The tool's name (the workflow file's name with _ for - when absent)."),
            "title": string("The tool's name for people."),
            "description": string("What the tool does, for the agent (the workflow's description when absent)."),
            "annotations": closed("Hints a client shows the person or uses to decide when to ask them. They guard nothing: auth and access do.", json!({
                "readOnlyHint": boolean("It changes nothing."),
                "destructiveHint": boolean("What it changes may be lost (a delete, an overwrite)."),
                "idempotentHint": boolean("The same call twice does nothing more."),
                "openWorldHint": boolean("It reaches the outside world (the web, another service).")
            }), &[]),
            "body": user_schema("The arguments' schema, which the agent sees as written; without it, one is made of what the steps read. Arguments it refuses are answered as a tool error that names each field, with no run, and its defaults fill what the call left out. A workflow with an http trigger too declares it there."),
            "auth": auth(),
            "rateLimit": rate_limit(),
            "idempotent": boolean("The same caller with the same arguments gets the same run (its answer, never a second charge). A tool that moves money sets it.")
        }),
        &[],
    )
}

/// The properties of a workflow's `response`.
pub(crate) fn response_props() -> Value {
    let templates = json!({ "type": "string" });
    json!({
        "page": { "type": "string", "pattern": "^[A-Za-z0-9_-]+(/[A-Za-z0-9_-]+)*$", "description": "The Inertia page component this route renders (Orders/Show); result is its props." },
        "props": page_props(),
        "share": map_of(templates.clone(), "Props every page shares (${} templates); the result wins. blok.json inertia.share fills them in."),
        "flash": map_of(json!({}), "One-shot values for the next page (${} templates, also inside an object or a list), in its page object's flash."),
        "redirect": string("A path on this site to send the browser to instead (/orders/${order.id}): 302, or 303 after PUT, PATCH or DELETE."),
        "location": string("A URL to load as a full page, off this site too (a payment page, an OAuth provider): an Inertia visit gets 409 with X-Inertia-Location, anything else 302 (303 after PUT, PATCH or DELETE). Never fill it from the request."),
        "encryptHistory": boolean("Inertia encrypts this page in the browser's history (over blok.json inertia.encryptHistory)."),
        "status": string("A template of the answer's status (${found.status}), 200 to 599, over the trigger's status; one that renders to nothing leaves the trigger's."),
        "wait": string("On a route with live.as answer: a condition, as a step's if, that is true while there is nothing to answer yet (${found.rows.0} == null). The workflow then looks again when a channel speaks; once the timeout is up its answer is sent as it is."),
        "absentAsNull": boolean("A key of result that reads nothing (${found.rows.0} of an empty list, a field that is not there, a skipped step) is answered as null instead of left out. Not on a page."),
        "clearHistory": boolean("The client drops its encrypted history (a logout): on this page, or with redirect or location, on the next one."),
        "headers": map_of(templates, "Header name to a ${} template; one that renders to nothing sends no header. blok.json defaults.response.headers adds the names a route does not set."),
        "cookies": map_of(cookie(), "Cookie name to the cookie to set.")
    })
}

fn cookie() -> Value {
    closed(
        "One Set-Cookie, safe by default: HttpOnly, Secure, SameSite=Lax, Path=/.",
        json!({
            "value": string("A ${} template; one that renders to nothing sets no cookie."),
            "maxAge": { "anyOf": [{ "type": "integer" }, { "type": "string", "pattern": "\\$\\{" }], "description": "Seconds, or a ${} template of them (${org.sessionSeconds}); 0 deletes the cookie, none (or a template that renders to nothing) makes it last the browser session." },
            "path": string("The cookie's path (/ when absent)."),
            "domain": string("The cookie's domain."),
            "httpOnly": { "type": "boolean", "default": true, "description": "Scripts cannot read it." },
            "secure": { "type": "boolean", "default": true, "description": "Sent over https only." },
            "sameSite": { "enum": ["Strict", "Lax", "None"], "default": "Lax", "description": "When a cross-site request carries it." }
        }),
        &["value"],
    )
}

fn page_props() -> Value {
    let names = json!({ "type": "array", "items": { "type": "string" } });
    closed(
        "How the page's props load: deferred and optional props skip the first visit (a step reads ${request.wants.<prop>}); once props ship until the client holds them; merge, prepend, deepMerge and matchOn merge on a partial reload; a scroll prop is { data, previousPage, nextPage, currentPage }.",
        json!({
            "deferred": map_of(names.clone(), "Group (default) to the props the client loads after the first visit."),
            "optional": names, "once": names, "merge": names, "prepend": names,
            "deepMerge": names, "matchOn": names, "scroll": names
        }),
        &[],
    )
}

/// A run's `timeout`: one text, or the two counts.
pub(super) fn run_timeout(description: &str) -> Value {
    let limits = closed(
        "The two counts, either or both.",
        json!({
            "total": string("Since the run was made, waits included (\"1d\")."),
            "running": string("Without the time spent in wait entries or in line for the run's key (\"10m\").")
        }),
        &[],
    );
    json!({
        "anyOf": [
            string("\"10m\" counts everything since the run was made, waits included; \"none\" goes without the project's default."),
            limits
        ],
        "description": description
    })
}
