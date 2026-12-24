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
        "body": user_schema("The request body's schema, or { \"$ref\": \"../../../schemas/<name>.json\" }: a form's text becomes the integer, number or boolean its property declares (an empty input for a field that is not text counts as left out), its defaults fill what the body left out, and a body it refuses answers 422 invalid_request with an error per field (a page app's form goes back with them as errors.<field>)."),
        "accept": string("Reserved: the content type the route expects. BLOK parses it and does not act on it yet."),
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
        "lines": closed(
            "Reads an NDJSON body (application/x-ndjson, one JSON value per line) while it arrives, never holding it whole (ADR 0062). Each batch of lines is one run of the workflow in run, one after the other; once the body ended, this workflow runs with ${request.body} = { lines, tooLarge, batches, totals }. A sender that breaks off, or sends again, leaves batches already taken: run must take the same line twice without harm.",
            json!({
                "run": string("The workflow that takes the lines (workflows/batches/items@1). It gets this request (params, query, headers, auth) with ${request.body.lines}: [{ index, value }], or { index, value: null, error: line_too_large, bytes, head } for a line over maxLineBytes. The whole numbers it answers with add up in ${request.body.totals} of this workflow; if it fails, the request ends with that error."),
                "batch": { "type": "integer", "minimum": 1, "maximum": 1000, "description": "Lines per run at most (100 when absent). A run also starts at 4 MiB, or when the sender is quiet for a second." },
                "maxLineBytes": { "type": "integer", "minimum": 1, "maximum": 8_388_608, "description": "The longest line kept (1 MiB when absent)." }
            }),
            &["run"],
        ),
        "maxBodyBytes": { "type": "integer", "minimum": 1, "description": "A longer body answers 413 payload_too_large (10 MiB when absent, which is also the most a route without lines may take; no limit with lines)." },
        "errorBody": closed(
            "The shape of this route's errors on the wire, for an app that keeps another server's API (over blok.json defaults.errorBody). It covers every error BLOK writes: a step's, the body schema's, auth's, the rate limit's. An answer the workflow itself gives keeps its own.",
            error_body_props(),
            &[],
        )
    })
}

/// The properties of an `errorBody`, on a route or under a prefix in blok.json.
pub(crate) fn error_body_props() -> Value {
    let body = "Any JSON, with ${code}, ${message}, ${status}, ${fields} (the body schema's problems by field) and ${retryAfter} (seconds); a field whose name has no value is left out. { \"error\": \"${message}\" }";
    json!({
        "body": { "description": body },
        "codes": map_of(
            closed("What is different for this error code.", json!({
                "body": { "description": body },
                "status": { "type": "integer", "minimum": 400, "maximum": 599, "description": "The status it answers with." }
            }), &[]),
            "An error code (invalid_request, unauthenticated, rate_limited, one of your own) to its own body or status. Two more precise ones come first: invalid_json (a body that is not JSON, else invalid_request) and the code of the error your auth.verify node refused the credential with (else unauthenticated), whose message ${message} then is.",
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
            "verify": { "anyOf": [{ "type": "string" }, closed("The node and the connections it reads its secrets from.", json!({
                "node": string("The node's id."),
                "connect": map_of(json!({ "type": "string" }), "The node's connection handles to the project's connections, as a step's connect.")
            }), &["node"])], "description": "A node that checks the app's own credentials (API keys): called with { credential }, the request's Bearer token, when the host's sign-in does not know it. Its output { subject, tenantId?, roles?, scopes?, claims? } is ${auth}, and rateLimit and idempotency count by that subject; an error it declares answers 401 before any run. Its effects may only read (db.read, db.touch, kv.read, http.read, network.read). One that reads a secret is { \"node\": \"keys/verify@1\", \"connect\": { \"key\": \"signing\" } }." },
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
        "Serves the workflow as a tool for agents on POST /mcp; the tool's arguments are ${request.body.*}.",
        json!({
            "tool": string("The tool's name (the workflow file's name with _ for - when absent)."),
            "description": string("What the tool does, for the agent (the workflow's description when absent)."),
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
        "flash": map_of(templates.clone(), "One-shot messages for the next page (${} templates), in its page object's flash."),
        "redirect": string("A path on this site to send the browser to instead (/orders/${order.id}): 302, or 303 after PUT, PATCH or DELETE."),
        "location": string("A URL to load as a full page, off this site too (a payment page, an OAuth provider): an Inertia visit gets 409 with X-Inertia-Location, anything else 302 (303 after PUT, PATCH or DELETE). Never fill it from the request."),
        "encryptHistory": boolean("Inertia encrypts this page in the browser's history (over blok.json inertia.encryptHistory)."),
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
            "maxAge": { "type": "integer", "description": "Seconds; 0 deletes the cookie, none makes it last the browser session." },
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
