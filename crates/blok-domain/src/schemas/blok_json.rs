//! The v1 schema of `blok.json`, the project manifest `blokctl` reads (`BlokProjectConfig`).

use serde_json::{Value, json};

use super::{boolean, closed, document, map_of, schema_key, string, strings};

/// The v1 `blok.json` schema.
pub fn blok_json_v1() -> Value {
    let mut doc = document(
        "blok",
        "BLOK project manifest (blok.json), schema v1",
        "The project's manifest at its root: its name, the BLOK release it is on, its runtimes \
         and project-wide settings.",
    );
    doc.insert("type".to_owned(), json!("object"));
    doc.insert("required".to_owned(), json!(["name", "version"]));
    doc.insert("additionalProperties".to_owned(), json!(false));
    let mut props = manifest_basics();
    if let (Some(props), Value::Object(more)) = (props.as_object_mut(), manifest_checks()) {
        props.extend(more);
    }
    doc.insert("properties".to_owned(), props);
    Value::Object(doc)
}

fn defaults() -> Value {
    let mut error_body = super::workflow_parts::error_body_props();
    error_body["prefix"] = json!({ "type": "string", "pattern": "^/", "description": "The start of the routes' paths (/api/)." });
    let mut cors = super::workflow_parts::cors_props();
    cors["prefix"] = json!({ "type": "string", "pattern": "^/", "description": "The start of the routes' paths (/api/)." });
    let headers = map_of(
        json!({ "type": "string" }),
        "Header name to a ${} template.",
    );
    closed(
        "Project-wide defaults for the workflows.",
        json!({
            "timeout": super::workflow_parts::run_timeout("How long a whole run of any workflow may take, unless the workflow has its own timeout (\"none\" for no limit). { \"running\": \"10m\" } leaves the waits out."),
            "httpErrors": map_of(json!({ "type": "integer", "minimum": 100, "maximum": 599 }), "An error code to the http status it answers with, unless the workflow's trigger.http.errors maps it."),
            "response": closed("What every http route answers with.", json!({ "headers": headers }), &[]),
            "cors": { "type": "array", "items": closed("Which other sites' pages may call every route under a prefix.", cors, &["prefix", "origins"]), "description": "cors by route prefix; the longest prefix wins, and a route's own cors wins over it." },
            "form": closed("The look of every page an http trigger's form serves; the form's own wins.", super::workflow_parts::form_look_props(), &[]),
            "errorBody": { "type": "array", "items": closed("The shape of the errors of every route under a prefix.", error_body, &["prefix", "body"]), "description": "The shape of errors on the wire by route prefix; the longest prefix wins, and a route's own errorBody wins over it. A path under the prefix that no route has answers its 404 (not_found) in that shape too." }
        }),
        &[],
    )
}

fn manifest_basics() -> Value {
    json!({
        "$schema": schema_key(),
        "name": string("The app's name (BLOK Cloud names the app after it)."),
        "version": string("The app's own version."),
        "blok": { "type": "string", "pattern": "^3\\.[0-9]+\\.[0-9]+(-[0-9A-Za-z.]+)?$", "description": "The BLOK release the project was created or last upgraded with (3.x.y); blokctl upgrade reads it to show the notes of every release since, and writes it." },
        "runtimes": runtimes(),
        "observability": closed(
            "Opt-in observability modules (blokctl obs add).",
            json!({
                "modules": strings("The modules added: metrics, logging, tracing, alerting, dashboards."),
                "stackTier": { "enum": ["lite", "full"], "description": "The tier of the stack module." },
                "keepValues": { "enum": ["all", "failures", "none"], "description": "Which runs keep the input, output and error text of each step for Studio, as long as their trace: all (what blokctl dev does when absent), failures (the executions that failed) or none (what serve does when absent). Secrets are hidden first, by key and by value, and a value over 64 KiB is left out. BLOK_KEEP_VALUES wins." },
                "otlpEndpoint": string("Where traces go (OTEL_EXPORTER_OTLP_ENDPOINT wins)."),
                "dashboardsBackend": { "enum": ["grafana", "blok"], "description": "Where the dashboards module writes the BLOK overview: grafana (observability/grafana/, the default) or blok (dashboards/blok-overview.json, drawn by Studio)." },
                "metricsBackend": { "enum": ["prometheus", "blok"], "description": "Who keeps the metrics module's series: prometheus (a scraper of /metrics, the default) or blok (the app scrapes itself into .blok/observability/metrics, for Studio's dashboards and BLOK's alert rules)." },
                "loggingBackend": { "enum": ["stderr", "blok"], "description": "Where the logging module's lines go: stderr (the default) or blok (also kept and indexed in .blok/observability/logs, searched in Studio)." },
                "alerts": closed("How this app's alert rules differ from BLOK's (blokctl obs add alerting).", json!({
                    "ignoreCodes": strings("Error codes that are answers of the business (card_declined), left out of the error rate."),
                    "severity": map_of(string("The severity it alerts with."), "Another severity for a rule, by its name (BlokStepRetries).")
                }), &[]),
                "metrics": { "type": "array", "description": "The app's own gauges on GET /metrics (with the metrics module), read at each scrape.", "items": closed(
                    "One gauge: the query runs read-only, its column value is the gauge, every other column a label (at most 100 rows, 1.5 s).",
                    json!({
                        "name": { "type": "string", "pattern": "^[a-z_][a-z0-9_]*$", "description": "The metric's name (payments_unknown), never starting with blok_." },
                        "query": string("The file in queries/ without .sql (ops/unknown-payments); it takes no :parameter."),
                        "help": string("What the metric counts.")
                    }),
                    &["name", "query"],
                ) }
            }),
            &[],
        ),
        "defaults": defaults(),
        "inertia": closed(
            "The page app's settings (blokctl add spa).",
            json!({
                "share": map_of(json!({ "type": "string" }), "Props every page shares (${} templates); a page's own result wins."),
                "errorPage": string("The component that renders a failed page or a 404, with { status, error, message } as props."),
                "login": string("Where a page route sends a visitor who is not signed in (/login), instead of a 401."),
                "encryptHistory": boolean("Every page is encrypted in the browser's history (a route's encryptHistory wins).")
            }),
            &[],
        ),
        "env": strings("Process environment variables workflows may read as ${env.NAME}, besides every BLOK_PUBLIC_* variable. Secrets belong in node connections, never here."),
        "retention": closed(
            "How long serve --workers keeps finished runs, their traces and unused plans (ADR 0029); BLOK_RETENTION_AGE wins.",
            json!({ "age": { "type": "string", "pattern": "^\\s*([0-9]+[dh]|off)\\s*$", "description": "<n>d or <n>h, at least 1h (30d when absent), or off to keep everything." }, "traces": { "type": "string", "pattern": "^\\s*([0-9]+[dh]|off)\\s*$", "description": "Deletes the traces of ended runs after this age, before the runs themselves (<n>d or <n>h); they go with their run when off or longer than age. Absent, only those of runs that kept no journal and succeeded go early, after 7d. BLOK_TRACE_RETENTION_AGE wins." } }),
            &["age"],
        ),
        "redact": strings("Key names the logs and the Studio run API hide, besides password, token, cardNumber and the other defaults (ADR 0030); matched at any depth, ignoring case, _ and -."),
        "neverStore": strings("Request headers no run ever stores, not even while it is open (x-card-secret): the first attempt reads them, a retry or a resume reads \"[REDACTED]\" (ADR 0030). Whole names, ignoring case; the logs and the Studio hide them too.")
    })
}

fn manifest_checks() -> Value {
    let mode = |what: &str| json!({ "enum": ["warn", "strict", "off"], "description": format!("What blokctl check does with {what}: warn (the default), strict (fails the check) or off.") });
    json!({
        "isolation": mode("an import that leaves its node's folder without being declared in uses"),
        "verify": mode("the workflow verifier's findings (ADR 0041)"),
        "standard": mode("a node with a service connection whose errors stray from the common codes (ADR 0045)"),
        "providers": map_of(json!({ "type": "string" }), "Which node runs each family interface a step names (ADR 0045): { \"email/send@1\": \"resend/send-email@1\" }."),
        "verifyAllow": map_of(
            json!({ "type": "array", "items": { "enum": ["no-undo", "money-guard", "wait-forever", "blocked-stream", "unreachable", "kept-writes"] } }),
            "Verifier rules a workflow accepts on purpose, by workflow id: { \"workflows/notify@1\": [\"no-undo\"] }.",
        ),
        "services": map_of(service(), "The project's services (ADR 0038): at a project's root, each one a BLOK app in its own folder that blokctl check, dev and cloud deploy take in turn; in any app, the services its http/request@1 steps call by name."),
        "budgets": map_of(closed(
            "One connection's budget, counted in a sliding window in the project database.",
            json!({
                "limit": { "type": "integer", "minimum": 1, "maximum": 1_000_000_000, "description": "Calls allowed per window." },
                "per": string("The window: 1m, 12h, at most 31d.")
            }),
            &["limit", "per"],
        ), "Calls all replicas together may make with a connection, by the name steps bind it with: { \"asaas\": { \"limit\": 25000, \"per\": \"12h\" } }. A call over it is not made: the step fails with the retryable rate_limited (503 over http)."),
        "ai": ai(),
        "rateLimits": map_of(rate_limit(), "Limits by name, each spent by every route under its paths (ADR 0070): { \"api\": { \"paths\": [\"/api/*\"], \"limit\": 750, \"refill\": 250, \"per\": \"10s\", \"headers\": \"x-ratelimit\" } }. Where several take a path, the one that names it most closely counts; a route with a rateLimit of its own keeps only that one. A caller counts by its subject, by the key its auth.verify node gives (rateLimit: { key?, name? } beside subject; name picks another limit), by its hash when the credential is refused, or by address when it is anonymous."),
        "access": map_of(access_rule(), "Who may use a route, by name (ADR 0060): { \"project\": { \"node\": \"teams/access@1\", \"inputs\": { \"userId\": \"${auth.subject}\" } }, \"own\": { \"open\": \"Reads only the caller's own rows.\" } }. A route picks one in auth.access; with any rule here, a route that names none does not load."),
        "mcp": mcp(),
        "realtime": realtime(),
        "connections": connections(),
        "edge": super::edge::project_edge(),
        "studio": closed(
            "The Studio of the published app.",
            json!({ "git": studio_git() }),
            &[],
        )
    })
}

fn studio_git() -> Value {
    closed(
        "Where blokctl studio serve writes the workflows somebody edits (docs/guides/studio.md): never in the app, but on the branch blok-studio/<branch> of the project's repository, published from there. Without it that Studio only shows them.",
        json!({
            "repository": { "type": "string", "pattern": "^[^/\\s]+(/[^/\\s]+)+$", "description": "owner/name; on GitLab every group it is in too (shop/web/site); on Bitbucket Data Center KEY/name." },
            "server": { "enum": ["github", "gitlab", "bitbucket", "bitbucket_server"], "description": "Where the repository is: github when absent, gitlab, bitbucket (bitbucket.org) or bitbucket_server (Bitbucket Data Center)." },
            "url": string("The address of a GitLab or a Bitbucket Data Center of your own: https://git.example.com. For gitlab.com and bitbucket.org leave it out."),
            "branch": string("The branch that is deployed: main when absent."),
            "folder": string("The project's folder in the repository (services/api); its top when absent."),
            "publish": { "enum": ["pull_request", "merge"], "description": "pull_request: only by a pull request. merge: joined at once, unless the person asks for a pull request. Absent: a pull request, unless the person asks to join it at once. A protected branch always takes a pull request." },
            "connection": string("The connection whose token writes there, with the repository's contents and pull requests (and, on Bitbucket with an account's API token, its email in user): studio-git when absent."),
            "api": string("GitHub Enterprise's API: https://git.example.com/api/v3.")
        }),
        &["repository"],
    )
}

fn ai() -> Value {
    let price = |what: &str| json!({ "type": "number", "minimum": 0, "description": format!("Money for a million {what}.") });
    let of_a_day = closed(
        "What a model costs from a day on, for a million tokens, in the currency of your limits.",
        json!({
            "since": { "type": "string", "format": "date", "description": "The first day (UTC) it holds: 2026-12-01. The latest one that began counts." },
            "input": price("tokens it reads"),
            "output": price("tokens it writes (0 when absent: a model that only embeds)"),
            "cacheRead": price("tokens it read from its cache (the price of input when absent)"),
            "cacheWrite": price("tokens it kept in its cache (the price of input when absent)")
        }),
        &["since", "input"],
    );
    let limit = closed(
        "What the runs of some workflows may spend on models.",
        json!({
            "workflows": { "type": "array", "items": { "type": "string" }, "minItems": 1, "description": "The workflows whose runs count, by name (support/answer) or by how the name begins (support/*); every one when absent." },
            "perMonth": { "type": "number", "exclusiveMinimum": 0, "description": "The most they spend in a calendar month (UTC)." },
            "warnAt": { "type": "number", "exclusiveMinimum": 0, "maximum": 1, "description": "The share of perMonth from which the log says so (0.8 when absent)." }
        }),
        &["perMonth"],
    );
    closed(
        "What AI models cost and may cost (BLOK-424): BLOK adds up the tokens each model node reports, by run, workflow and day.",
        json!({
            "prices": map_of(json!({ "type": "array", "items": of_a_day, "minItems": 1 }), "Prices by model, or by how its name begins (claude-haiku-*): { \"gpt-x\": [{ \"since\": \"2026-12-01\", \"input\": 1.25, \"output\": 10 }] }. A model without one shows its tokens and no cost."),
            "limits": map_of(limit, "Limits by name: { \"support\": { \"workflows\": [\"support/*\"], \"perMonth\": 50 } }. Once one is spent the next call to a model is not made: the step fails with budget_exceeded, which is not retried.")
        }),
        &[],
    )
}

fn mcp() -> Value {
    let mut named = mcp_server();
    named["path"] = json!({ "type": "string", "pattern": "^/[^{}*:$?#\\s]*[^/{}*:$?#\\s]$", "description": "Where the server answers (/admin/mcp)." });
    let mut first = mcp_server();
    first["servers"] = json!({
        "type": "object",
        "additionalProperties": closed("A server with a path, auth and tools of its own.", named, &["path"]),
        "description": "More servers, by the name a tool gives in its mcp trigger's \"server\". A tool is listed and called on its own server only, so an operator's tools never show to a customer's agent."
    });
    closed(
        "The server of the workflows with an mcp trigger, on POST /mcp. Its texts may read ${env.NAME}.",
        first,
        &[],
    )
}

/// What each MCP server says of itself and asks of its callers.
fn mcp_server() -> Value {
    json!({
        "enabled": { "anyOf": [{ "type": "boolean" }, { "type": "string", "pattern": "^\\$\\{env\\.[A-Za-z0-9_]+\\}$" }], "description": "false answers 404 on its path, true serves it even without a tool, \"${env.NAME}\" reads the choice at start (true or 1 is on). When absent, it answers when it has a tool." },
        "name": string("The server's name for clients (the project's when absent)."),
        "title": string("Its name for people."),
        "version": string("Its version (the project's when absent)."),
        "instructions": string("What an agent should know before it uses any tool: the client puts it in the model's context."),
        "auth": super::workflow_parts::auth(),
        "resourceMetadata": string("Where a client learns how to sign in by OAuth (RFC 9728): a path of this app (/.well-known/oauth-protected-resource/mcp, a route you write) or a URL. A refused caller gets HTTP 401 with WWW-Authenticate: Bearer resource_metadata=\"..\". A path is completed with the host the request asked for, so give the whole URL behind a proxy that changes it.")
    })
}

fn rate_limit() -> Value {
    let path = "/api/v1/me, /api/v1/runs/:id (one segment) or /api/* (all under it)";
    closed(
        "One limit.",
        json!({
            "paths": strings(&format!("Whose requests spend it: {path}. Without any, only an auth.verify node picks it.")),
            "except": strings(&format!("Paths among them that do not: {path}.")),
            "limit": { "type": "integer", "minimum": 1, "maximum": 1_000_000_000, "description": "The most requests a caller may send at once." },
            "refill": { "type": "integer", "minimum": 1, "maximum": 1_000_000_000, "description": "How many come back every per, all together (at most limit). Without it the whole limit is back at each per of the clock: 60 per 1m, at the start of each minute." },
            "per": string("How often requests come back: 10s, 1m, 12h."),
            "headers": string("The start of three header names: x-ratelimit gives x-ratelimit-limit, x-ratelimit-remaining and x-ratelimit-reset (unix ms) on every counted answer, errors too. No headers when absent."),
            "shared": { "type": "boolean", "description": "Count in the project database, for all replicas together (one round trip, shared by the requests of a caller that arrive together). Without it each replica counts alone." }
        }),
        &["limit", "per"],
    )
}

fn access_rule() -> Value {
    closed(
        "One access rule: a node that decides, or open.",
        json!({
            "node": string("The node that decides: it only reads (db.read, db.touch, kv.read, http.read, network.read) and fails with one of its errors when the caller may not go on, unless allow reads its answer."),
            "inputs": { "type": "object", "description": "The node's input, as in a step: ${} templates over the request and auth." },
            "allow": string("The condition over the node's answer that lets the caller in (${access.rows.0.admin} == true); otherwise the run fails with forbidden (403 unless mapped). Without it, a node that answers lets the caller in and one that fails refuses."),
            "open": string("Instead of node: the reason the routes that name this rule need no check here (they read only the caller's own rows, they are public).")
        }),
        &[],
    )
}

fn connections() -> Value {
    closed(
        "Where serve and dev read the app's connections (CLOUD-21, ADR 0055).",
        json!({
            "store": {
                "enum": ["env", "db", "cloud"],
                "description": "env (default): BLOK_CONNECTIONS_JSON, BLOK_CONN_* and .blok/connections.secret.json, read once at boot; db: versioned connections in the app's own database, sealed under BLOK_SECRETS_KEY, resolved per step through a cache and logged (blokctl connection rotate|versions|destroy|audit); cloud: fetched from BLOK Cloud (BLOK_CONNECTIONS_URL, BLOK_CONNECTIONS_TOKEN), the rest still from env."
            },
            "cacheSeconds": { "type": "integer", "minimum": 0, "description": "How long a resolved connection is reused before the store is asked again (default 60; 0 asks on every step). A rotation reaches running replicas within it." },
            "readLogDays": { "type": "integer", "minimum": 1, "description": "How many days the db store keeps its read log (default 90)." },
            "accounts": map_of(account(), "Connections whose access token BLOK gets and renews by OAuth 2.0 (BLOK-414), by name: a node reads them like any other. Kept sealed in the project database under BLOK_SECRETS_KEY, with any store. blokctl connection connect <name> --connector <catalog connector> writes one.")
        }),
        &[],
    )
}

/// An account of `connections.accounts`.
fn account() -> Value {
    let texts = |about: &str| map_of(json!({ "type": "string" }), about);
    closed(
        "One account. Nothing here is secret: the OAuth client's id and secret are in the connection client names.",
        json!({
            "client": string("The connection with the OAuth client: clientId and clientSecret, or, for jwt_bearer, serviceAccount (the text of Google's JSON key file) or clientEmail and privateKey, and subject for the user it acts for."),
            "grant": { "enum": ["authorization_code", "client_credentials", "jwt_bearer"], "description": "How the first token is obtained: authorization_code (default), a person signs in and consents; client_credentials, the app's own id and secret; jwt_bearer, a signed assertion (a Google service account)." },
            "authorizeUrl": string("Where the person signs in, for authorization_code. {field} or {field:default} reads the client connection (https://login.microsoftonline.com/{tenant:common}/oauth2/v2.0/authorize)."),
            "tokenUrl": string("Where tokens are asked for; takes {field} as authorizeUrl does."),
            "scopes": { "type": "array", "items": { "type": "string" }, "description": "What the account lets the app do." },
            "scopeSeparator": string("Between scopes: a space when unset, a comma for Slack and Shopify."),
            "pkce": boolean("Whether the sign-in uses PKCE S256 (default true)."),
            "clientAuth": { "enum": ["body", "basic"], "description": "Where the client's id and secret go in a token request: the form (default) or Authorization: Basic." },
            "callbackHost": { "enum": ["localhost", "127.0.0.1"], "description": "This machine's name in the address a person comes back to while you develop: localhost (default), or 127.0.0.1 for a provider that refuses localhost, such as Spotify. A published app's address stays as it is." },
            "authorizeParams": texts("More parameters of the sign-in address, such as access_type: offline."),
            "tokenParams": texts("More parameters of every token request, such as audience."),
            "expiresIn": { "type": "integer", "minimum": 1, "description": "Seconds a token lasts, when the provider's answer does not say." },
            "fields": texts("The connection's fields, each a path in the token answer (access_token, instance_url, authed_user.access_token) or, as callback.<name>, a parameter the provider sent back with the person (callback.realmId). chosen.<path> reads what the person picked (choose). { \"accessToken\": \"access_token\" } when unset."),
            "values": texts("Fields every token goes with, not secret, such as apiBase. The token's fields and an ordinary connection with the account's name come first."),
            "exchange": token_trade("Asked right after the sign-in, for a token that lasts in place of the first one (Meta's fb_exchange_token, ig_exchange_token)."),
            "renew": token_trade("How a token renews itself, where the service gives no refresh token (Meta's ig_refresh_token). BLOK asks at half its life."),
            "choose": closed(
                "What the person picks once signed in (a Facebook Page, one of several organizations), on a page BLOK shows when there is more than one. At least one of fields reads it, as chosen.<path>.",
                json!({
                    "url": string("The list, asked with GET and the token as Authorization: Bearer; takes {field} as authorizeUrl does."),
                    "items": string("Where the answer keeps the list (data); the answer itself when unset."),
                    "label": string("The path, in one of them, of the name the person knows it by."),
                    "only": texts("The ones to show, by a path and the value it must have: { \"product\": \"harvest\" } leaves out the accounts of another product.")
                }),
                &["url", "label"],
            )
        }),
        &["client", "tokenUrl"],
    )
}

fn token_trade(about: &str) -> Value {
    closed(
        about,
        json!({
            "url": string("Asked with GET; takes {field} as authorizeUrl does."),
            "params": map_of(json!({ "type": "string" }), "Its parameters: {accessToken} is the token at hand, {clientSecret} and the like read the client connection.")
        }),
        &["url", "params"],
    )
}

fn realtime() -> Value {
    closed(
        "The realtime rooms (/__blok/realtime/*).",
        json!({
            "backplane": {
                "enum": ["local", "postgres"],
                "description": "How rooms reach other replicas: local (default) keeps each replica's events to itself; postgres sends them through the project database's LISTEN/NOTIFY (an event of 8000 bytes or more stays local), so a message published on one replica reaches every replica's subscribers (BLOK-137)."
            },
            "authorize": map_of(
                string("The id of a node called with { channel, caller } (caller: { subject, tenantId?, roles, scopes }, null when nobody is signed in) that only reads and returns { read, write }: read joins the channel, sees its presence and lists it; write publishes to it."),
                "Who may use a channel, by the prefix of its name (the longest that fits decides): { \"page:\": \"pages/channel@1\" }. A channel no prefix fits is open to every caller; a user: or tenant: channel stays its owner's alone.",
            ),
            "socketio": socketio()
        }),
        &[],
    )
}

/// A node by its id, or with its connections.
fn node_form() -> Value {
    json!([{ "type": "string" }, closed("The node and the connections it reads its secrets from.", json!({ "node": string("The node's id."), "connect": map_of(json!({ "type": "string" }), "The node's connection handles to the project's connections, as a step's connect.") }), &["node"])])
}

fn socketio() -> Value {
    let namespace = closed(
        "One namespace.",
        json!({
            "connect": { "anyOf": node_form(), "description": "The id of a node that lets a client in: called with { namespace, headers, auth } (auth: what the client gave in its auth option), it only reads, refuses with one of its errors and returns { session?, join?, expiresAt? }: session is what the event nodes get, join the channels to listen to from the start, expiresAt (unix ms) when the client is disconnected. One that reads a secret is { \"node\": \"dev/connect@1\", \"connect\": { \"key\": \"signing\" } }." },
            "query": { "type": "array", "items": { "type": "string" }, "description": "The parameters of the client's query option the node gets, as query: [\"token\"] for io(url, { query: { token } }); one the client leaves out is absent." },
            "headers": { "type": "array", "items": { "type": "string" }, "description": "The request headers the node gets, by name in lower case; default [\"authorization\"]." },
            "ip": boolean("The connect node also gets ip, the caller's address, as auth.verify's node does. When the host cannot tell it, the connection is closed instead of asking the node without it."),
            "channels": { "type": "array", "items": { "type": "string" }, "minItems": 1, "description": "How the channels its clients may listen to begin ([\"run:\"]). /__blok/realtime closes them, as a live route's, unless realtime.authorize opens them." },
            "maxChannels": { "type": "integer", "minimum": 1, "maximum": 100_000, "description": "How many of them one connection may listen to; default 1000." },
            "on": map_of(
                string("The id of a node called with { namespace, event, args, session } that only reads and returns { join?, leave?, ack? }: the channels to listen to and to leave, and the answer to a client that waits for one."),
                "The events its clients send, by name: { \"run:subscribe\": \"runs/subscribe@1\" }.",
            ),
            "disconnect": { "anyOf": node_form(), "description": "The id of a node told that a client left, however it left (its server dying included, within about 40 s): called with { namespace, session, others }, others being how many connections with the same session are still open. It may write what may be repeated (effects db.touch, kv), since it can be told twice, and its answer is not read." }
        }),
        &["connect", "channels"],
    );
    closed(
        "A Socket.IO endpoint for clients that speak nothing else (ADR 0066), over WebSocket only. A message { \"event\": \"run:notify\", \"args\": [..] } that realtime/publish@1 or ctx.kv.publish sends to a channel reaches its listeners as that event; any other as message.",
        json!({
            "path": string("Where the client connects, its path option; default /socket.io/."),
            "namespaces": map_of(namespace, "The namespaces by name: { \"/dev-worker\": { .. } }; \"/\" is the one of a client that names none.")
        }),
        &["namespaces"],
    )
}

fn service() -> Value {
    closed(
        "One service of the project.",
        json!({
            "path": string("The service's folder, relative to this blok.json, holding its own blok.json."),
            "url": string("Where the service answers when no BLOK_SERVICE_<NAME>_URL says otherwise."),
            "public": boolean("The service gets a public URL on BLOK Cloud; the others are reachable only by the project's own services."),
            "port": { "type": "integer", "minimum": 0, "maximum": 65535, "description": "The port blokctl dev runs it on (the next free one after the root's when absent)." }
        }),
        &[],
    )
}

fn runtimes() -> Value {
    let enabled = closed(
        "One enabled runtime.",
        json!({
            "endpoint": string("A remote gRPC sidecar's address (blokctl runtime add <lang> --endpoint); local handlers need none."),
            "port": { "type": "integer", "minimum": 0, "maximum": 65535, "description": "The sidecar's port." },
            "options": { "type": "object", "description": "Runtime-specific options." }
        }),
        &[],
    );
    closed(
        "The runtimes the project's nodes run on.",
        json!({
            "enabled": map_of(enabled, "Runtime id (runtime.nodejs, runtime.python3, runtime.go, ...) to its settings; blokctl doctor checks each one's toolchain."),
            "customPlugins": { "type": "array", "items": custom_plugin(), "description": "Runtimes beyond the built-in catalog." }
        }),
        &[],
    )
}

fn custom_plugin() -> Value {
    json!({
        "type": "object",
        "required": ["id", "displayName", "description", "transport"],
        "description": "A runtime plugin: its id, how BLOK reaches it, and the host binaries it needs.",
        "properties": {
            "id": string("The runtime id (runtime.<name>)."),
            "displayName": string("Its name for people."),
            "description": string("What it runs."),
            "transport": { "type": "object", "required": ["kind"], "description": "{ \"kind\": \"inProcess\" | \"wasiComponent\" } or { \"kind\": \"grpcSidecar\", \"defaultPort\", \"command\" }.", "properties": { "kind": { "enum": ["inProcess", "wasiComponent", "grpcSidecar"] } } },
            "hostRequirements": { "type": "array", "items": { "type": "object" }, "description": "Host binaries it needs: { binary, versionArgs, minVersion?, installHints: { macos, linux, windows, url } }." },
            "aliases": strings("Other names for the runtime."),
            "defaultEnabled": boolean("Enabled in new projects.")
        }
    })
}
