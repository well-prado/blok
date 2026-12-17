# Blok Framework

Blok is a modular, multi-runtime workflow orchestration framework built around a
**native Rust core (`Blok 3`, `crates/`)** with Clean Architecture, WASI 0.2
sandboxing, persistent local workers (13 languages, ADR 0019), gRPC sidecars
for 16 pluggable runtimes, a two-layer Marketplace (SRI-verified WASI packages +
ejectable modular blocks), and thin native bindings for Node.js/Bun (`@blokjs/kernel`)
and Python 3 (`blok-kernel`).

Keep this file, `CLAUDE.md` and `.agents/skills/blok-builder/SKILL.md` in sync
when authoring rules change.

## Blok 3 Rust Core (Primary Architecture)

### Clean Architecture — 4 Rings (Strict Dependency Rule)

```txt
crates/
├── Ring 1 (Pure Domain — zero I/O, zero async, zero infra deps)
│   └── blok-domain/         # Canonical IR, BlokError, JsonSchema, ${path}/expr, Cron+DST, static checker, 16-runtime catalog
├── Ring 2 (Application / Engine — depends ONLY on blok-domain)
│   └── blok-engine/         # StepLayer pipeline, 6 segregated ISP store traits, durable wait/resume/undo, TraceStore capture, RuntimeManager
├── Ring 3 (Adapters & Ports)
│   ├── blok-http/           # 4-scheme HMAC, AuthPolicy, answer(), OpenAPI 3.1
│   ├── blok-proto/          # Canonical protobuf/gRPC definitions (blok.runtime.v1)
│   ├── blok-runtime-wasm/   # Wasmtime 29 WASI 0.2 sandbox (fuel/epoch/memory caps, SRI + capability allowlist)
│   ├── blok-runtime-grpc/   # Tonic gRPC sidecar client + ADR 0014 blob-v1 Claim-Check
│   ├── blok-store-memory/   # In-memory implementation of all 6 ISP traits + shared LSP conformance suite
│   ├── blok-store-sql/      # Unified ANSI SQLite + PostgreSQL store (sqlx::AnyPool)
│   ├── blok-triggers/       # Axum HTTP, Cron, Queue worker, MCP JSON-RPC 2.0, SystemBinaryProbe, PersistentLocalWorker (node/bun/python3)
│   ├── blok-registry/       # Two-layer Marketplace: Layer 1 HTTP/SRI/provenance + Layer 2 8 ejectable modular blocks + 3-way merge
│   └── blok-ffi/            # Shared foreign kernel bridge (snake_case <-> camelCase)
└── Ring 4 (Composition Roots & Distribution)
    ├── blok-server/         # Axum Composition Root (HTTP + OpenAPI + MCP + Studio /__blok/* + static UI)
    ├── blok-cli/            # Native `blokctl` binary (init, new, runtime, blocks, add/upgrade/remove, install, publish, obs, monitor, check, doctor, dev, serve, build, deploy, run, openapi, migrate)
    ├── blok-napi/           # Thin N-API binding (`@blokjs/kernel` for Node.js & Bun)
    └── blok-pyo3/           # Thin PyO3 binding (`blok-kernel` for Python 3 & FastAPI)
```

### Rust Core Hard Rules

- **Ring purity:** `blok-domain` and `blok-engine` must NEVER depend on `reqwest`, `axum`, `sqlx`, `wasmtime`, or `tonic`.
- **Clean Code & Safety:** `#![forbid(unsafe_code)]` in Rings 1–3; zero `unwrap()`, `expect()`, `panic!()`, `todo!()`, `unimplemented!()`, or `dbg!()` in library `src/`; max 65 lines per function (`clippy.toml`); zero `process::exit()` inside CLI commands.
- **No process-per-step:** local runtimes run inside `PersistentLocalWorker`, a pool of long-lived child processes per runtime. Node.js, Bun and Rust workers take many requests at once, so a request waiting on `ctx.sql` holds no process (ADR 0025): keep module-level state in those handlers safe to share between requests. The other languages take one request per process.
- **Local CI Gate (mirrors GitHub Actions):** run `./scripts/ci-rust-local.sh` (fmt, strict clippy `-D warnings`, Ring 1–2 purity, workspace tests, live TCP gRPC, live HTTP Registry, ephemeral PostgreSQL, and 312-case conformance across Node, Bun, and Python 3).

### Blok 3 Authoring Surface (Projects Created with `blokctl`)

Every Blok 3 project uses language-neutral JSON contracts + canonical JSON workflows + modular runtimes:

1. **Canonical Version-First Folder Layout (Nodes & Workflows):**
   - **Nodes (`nodes/v<major>/`):**
     - **≤ 20 nodes in project:** `nodes/v1/<node-name>/<node-name>.contract.json` + `<node-name>.<ext>` (+ any sibling helpers belonging to that node).
     - **> 20 nodes in project (or official domain blocks):** `nodes/v1/<group>/<node-name>/<node-name>.contract.json` + `<node-name>.<ext>` (+ sibling files).
     - Closed JSON Schema output (`"additionalProperties": false`).
     - Declare all business error codes in `"errors": [...]` and external side effects in `"effects": [...]`. List in `"retryable": [...]` the declared errors that mean nothing was done (an outage, a rate limit: `pay_unreachable`, `pay_rate_limited`): a durable run retries the step on them with backoff, and fails at once on every other; a code there that `errors` lacks stops the load. A node with `"effects": []` may run again when a crashed run is replayed, so it changes nothing outside its output.
     - Declare external credentials in `"connections": { "<handle>": { "provider": "..." } }` — never read secrets from `process.env` or `os.environ`.
     - A node that needs the project database declares `"effects": ["db"]` (`["db.read"]` when it only reads: its writes fail and its runs need no journal) and calls `ctx.sql(text, params)` (Node/Bun; `ctx["sql"](...)` in Python; the other eleven languages' call is in the ADR 0020 table; an array of `{ sql, params }` runs as one transaction; an uncaught failure is an unexpected 500). The host runs it on the server's own database (`serve --db` / `DATABASE_URL`, `.blok/dev.sqlite` in `dev`), so every replica shares the rows. Never open a database driver or a SQLite file from a handler (ADR 0020). A statement in the list may carry `expect: { rows: n }`: when it touches another row count the whole list rolls back and fails with `sql_expect_failed`, a business error never retried, in every language (ADR 0027).
     - An app's tables are created and changed by `migrations/NNNN_name.sql` files (`blokctl migrate new <name>`), applied in order, each in one transaction, at `serve`/`dev` boot under the schema lock (and by `dev` as you add one); `blokctl migrate up|status` applies or lists them. Never `CREATE TABLE` from a handler, and never edit an applied file: a changed applied file stops the boot, so put the change in a new one (ADR 0029).
2. **Node Handler (sibling inside the node's own folder):**
   - **Node.js ESM (`<node-name>.mjs`) / Bun TS (`<node-name>.ts`):** `export default async function execute(input, ctx) { ... }`
   - **Python 3 (`<node-name>.py`):** `def execute(input, ctx): ...`
   - **WASI 0.2 (`blok.lock`):** installed via `blokctl install @scope/pkg` (runs inside Wasmtime sandbox, zero host runtime required).
   - **Ruby (`.rb`), PHP (`.php`), Elixir (`.ex`), Go (`.go`), Rust (`.rs`), Swift (`.swift`), Java (`.java`), Kotlin (`.kt`), C# (`.cs`), Dart (`.dart`):** same persistent-worker model; entry points and error types per language are in `docs/architecture/adr-0019-polyglot-local-workers.md`. Compiled languages build into `.blok/build/<lang>/` on first use (warmed in the background at `dev` boot) and rebuild only when a handler changes; `blokctl build` compiles them ahead of time. `blokctl serve` starts every polyglot worker before it accepts traffic and refuses to boot, naming the language, if one cannot run; it does not need the compilers when the workers are prebuilt. The `blokctl deploy init` Dockerfile compiles each language in its own build stage and ships only the workers plus their run-time (JRE, .NET runtime, Ruby, PHP, Elixir, Swift libraries). Standard library only (plus `serde` and `serde_json` for Rust: a Rust handler may take and return its own serde types, and `sql_rows::<Row>(text, params)` decodes rows straight into a struct, ADR 0024).
   - **gRPC sidecar:** optional, for remote services, configured via `blok.json` (`blokctl runtime add <lang> --endpoint ...`).
   - To emit a declared business error, throw an error carrying `.code = "<declared_code>"` (JS/Python) or the language's `BlokError`/`NodeError`; the engine maps it to the workflow's HTTP `errors` status table.
   - Every handler reads `ctx.stepKey` (`<runId>:<step path>`, the same on every retry and replay of that step in its run; null outside a run's step) `ctx.attempt` (1 on the first try, higher on each retry) and `ctx.stepStarts` (how many times this step has started in its run, this call included; a step first reached on a retried run sees 1): pass `ctx.stepKey` to an outside service as the idempotency key of an effect (a PSP charge), and send an effect whose receiver takes no idempotency key only when `ctx.stepStarts` is 1 (else read its state first). A worker that dies, hangs past the step timeout or throws outside the handler fails every request in flight on it with the retryable `worker_lost` (503 with `Retry-After: 1` over HTTP) and is replaced at once; an idempotent node retries it in-process like `timeout`, and a durable run retries the step (ADR 0019).
3. **JSON Workflows (`workflows/v<major>/` — same folder convention as Nodes):**
   - **≤ 20 workflows:** `workflows/v1/<workflow-name>/<workflow-name>.json` (`"$schema": "../../../.blok/project-workflow.schema.json"`, ID `workflows/<workflow-name>@1`).
   - **> 20 workflows (grouped by domain):** `workflows/v1/<group>/<workflow-name>/<workflow-name>.json` (`"$schema": "../../../../.blok/project-workflow.schema.json"`, ID `workflows/<group>/<workflow-name>@1`).
   - Canonical IDs are derived from the nested path (stripping leading `v<N>` and deduplicating `<name>/<name>.json`), so `workflows/v1/issues/create/create.json` (`workflows/issues/create@1`) and `workflows/v1/cycles/create/create.json` (`workflows/cycles/create@1`) never collide.
   - A workflow can also be written in Rust or TypeScript (ADR 0023): a `.rs` file under `workflows/` holding one `#[workflow] async fn`, or a `.ts` file holding `export default workflow(..)`, is loaded like a JSON workflow, with nodes named by Rust path (`shop/create-order@1` is `shop::create_order`, `@2` is `shop::create_order_v2`) or TypeScript path (`shop.createOrder`, `shop.createOrderV2`); the id comes from the path, as for JSON. A `.ts` workflow imports its API and typed nodes from `.blok/workflow.d.ts`, which blokctl writes.
   - Always include the relative `"$schema"` pointing to `.blok/project-workflow.schema.json` (auto-regenerated by `blokctl init`, `new`, `add`, `install`, `check`).
   - Use `${request.body.*}`, `${request.params.*}`, `${request.query.*}`, `${auth.subject}`, `${<stepName>.<field>}`.
   - Never reference `${auth.*}` on a public route — always set `"auth": { "mode": "required" }` (enforced statically by `blokctl check`).
   - `${env.NAME}` only sees `BLOK_PUBLIC_*` variables and the names listed in `blok.json` `"env": [...]`; the rest of the process environment never reaches a workflow. Secrets go through node `connections`, never `env`.
   - A `transaction` block is one database transaction (ADR 0027): inside it, only nodes whose `effects` are `db` or `db.read`, and no `wait`. `blokctl check` refuses anything else (a rollback cannot undo it); use `undo` or `@blok/queue` for the rest. A `db` node that also calls a provider holds its row locks across the call: call the provider first, write last.
   - A route that moves money guards its `http` trigger (ADR 0028): `"idempotency": { "required": true, "ttl": "24h" }` replays the stored answer for a repeated `Idempotency-Key` (400 without one, 409 while the first is running, 422 for another body under the same key) and `"rateLimit": { "limit": 10, "per": "1m", "by": "subject" | "ip" }` answers 429 with `Retry-After`. A durable run still open (released for a retry, or its lease lost) answers `202 {"status": "retrying", "runId"}`.
   - An agent tool (`"trigger": { "mcp": { "description": "..", "auth": { "mode": "optional" }, "rateLimit": { "limit": 60, "per": "1m" } } }`, served on `POST /mcp`) reads `${request.body.*}` and `${request.headers.*}` (an API key the app resolves itself), never `query` or `params`, and a tool that moves money sets `"idempotent": true` (the same caller with the same arguments gets the same run; a run that waits or retries answers `{"status", "runId"}`, not an error); a call over `rateLimit` gets JSON-RPC error `-32029` with `data.retryAfter`.
   - A route sets headers and cookies in `"response"` next to `"result"` (the body): `"response": { "headers": { "Location": "/orders/${order.id}" }, "cookies": { "sid": { "value": "${login.token}", "maxAge": 604800 } } }`; cookies are `HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/` unless set otherwise, and a value that renders to nothing is not sent.
   - Pages are Inertia components fed by a workflow, never HTML or `.mjs` pages: `"response": { "page": "Orders/Show" }` renders that component with `"result"` as its props (the HTML shell is `templates/app.html`, holding `<!--blok:assets-->` and `<!--blok:app-->`, or the default; the client build goes in `public/` with the BLOK Vite plugin), and `"response": { "redirect": "/orders/${order.id}" }` sends the browser on (302, 303 after PUT, PATCH or DELETE; a path on this site only). Props load as Inertia names them, in `"props"` next to `"page"`: `{ "deferred": { "default": ["stats"] }, "optional": ["audit"], "once": ["plans"], "merge": ["feed"], "matchOn": ["feed.id"], "scroll": ["posts"] }` (a `scroll` prop is `{ data, previousPage, nextPage, currentPage }`); give the step that computes a deferred, optional or once prop `"if": "${request.wants.stats}"` and read it from an object `"result"`, whose key is left out when the step was skipped. In a page app, `"flash": { "success": "Pedido ${order.id} salvo." }` next to a `redirect` shows on the next page (the page object's `flash`, in a signed cookie); a form an Inertia visit sent that fails with 400, 409 or 422 goes back to the page that sent it with the message as `errors.<field>` (a `fail` entry's `"field"`, else its code; under `X-Inertia-Error-Bag` when sent); blok.json `"inertia": { "share": { "app": "${env.BLOK_PUBLIC_APP_NAME}" }, "errorPage": "Errors/Show" }` adds props to every page (the result wins; a shared `${auth.*}` needs every page's auth mode optional or required) and renders a failed page with `{ status, error, message }`; a write another site's page sent (`Sec-Fetch-Site` or `Origin`) is refused with 403 `cross_origin_request`. `blokctl add spa` writes the React client (`client/`: Vite with the `@blokjs/inertia-client/vite` plugin, building into `public/`) and a home page at `/`; after `bun install` in `client/`, `blokctl dev` runs its Vite too (hot reload through the server's own pages), `bun run build` there writes `public/` for `blokctl serve`, and the `deploy init` Dockerfile builds it in a stage of its own.
   - A step can declare `"output": { ..schema.. }`, narrower than its node's contract (a generic node's rows): later steps are checked against it, and the node's output is validated against it.
   - `queue/enqueue@1` (built in) queues a job through the project database, so inside a `transaction` block it commits or rolls back with the block: `{ "queue": "reminders", "payload": {..}, "delay": "3d" }` (or `"runAt"`); its id defaults to the step, and an id already queued is not queued again.
   - Built-in generic nodes come before a node of your own: `db/query@1` runs `queries/<name>.sql` read-only (`{ "query": "portal/sales", "params": { "merchant": "${auth.subject}" } }`, `:name` parameters, never `$1`; type its `rows` with the step's `output`, which may `$ref` a `schemas/*.json` file as a contract does) and `db/write@1` runs one that writes (`"expect": 1` rolls it back with `sql_expect_failed` when another number of rows changes; on `db/query@1` it reads one row or fails the same way, a route's 404; a statement that breaks a constraint, NOT NULL or UNIQUE, fails with `sql_constraint_failed`, never retried: map it to 400 or 409; a value it cannot take, a day the calendar has not, fails with `sql_invalid_value`: map it to 400), and `blokctl check` refuses a missing query or a wrong parameter; either runs on another Postgres database when its step binds `"connect": { "db": "<name>" }` to a connection holding `url` (`blokctl connection add sql --name warehouse --field url=postgres://...`), which never gets BLOK's tables and cannot sit in a `transaction` block (ADR 0032); `data/map@1` reshapes values with `${}`; `render/template@1` renders `templates/<name>` (`{{x}}`, `{{{raw}}}`, `{{#list}}..{{/list}}`, `{{^x}}..{{/x}}`, escaped in `.html`); `http/request@1` calls a URL (`method`, `headers`, `query`, `body`, `timeoutMs`) and fails with `http_refused` (4xx), `http_busy` (408, 429), `http_unreachable` (never left) or `http_lost` (may have acted), takes secrets only from its connection `auth` (`"connect": { "auth": "stripe" }`, each field sent as a header), and sends a POST or PATCH only on its step's first start unless `"idempotencyHeader": "Idempotency-Key"` (which carries `ctx.stepKey`). To claim due rows and queue a job for each, put both in one `transaction` block: a `db/write@1` claim with `RETURNING id`, then `queue/enqueue@1` with `"each": "${due.rows}"` and `"id": "charge:${item.id}"`. A list route checks its filters with a `"query"` JSON schema on its `http` trigger (values arrive as strings): a query string it refuses answers 400 `invalid_request` before the run.
   - A contract can `$ref` a shared schema in `schemas/<name>.json`; `blokctl check` also writes `.blok/node.d.ts`, so a TypeScript handler is typed as `const execute: Handler<"<domain>/<name>@1"> = async (input, ctx) => {..}`.
   - `/health` (liveness) and `/ready` (readiness) are reserved for the host: `/ready` is answered before any workflow route, so do not bind a workflow there. `blokctl obs add metrics|tracing|logging|alerting|dashboards` adds Prometheus `/metrics` per run, step and node, one OTLP trace per run in the caller's `traceparent`, and alerts with a Grafana dashboard (ADR 0031).
   - Logs and the Studio run API hide values under key names such as `password`, `secret`, `token`, `apiKey`, `authorization`, `cardNumber`, `cvv`, plus blok.json `"redact": ["iban", "taxId"]` (any depth, ignoring case, `_` and `-`). The run journal keeps the real values, since a replay needs them (ADR 0030).
   - Use `blokctl check` and `blokctl doctor` after every edit, and run with `blokctl dev` (durable SQLite at `.blok/dev.sqlite` by default, or `--db postgres://...`; edits to `nodes/` and `workflows/` reload without a restart; `blokctl dev --vm` runs the Node.js and Bun workers in a libkrun microVM built from the production image's steps, with the project's packages installed for Linux in `.blok/vm/`, ADR 0026). A durable run finishes on the workflow version it started with, sub-workflows included (ADR 0022): an edit reaches new runs only, and `blokctl check` notes dev runs still on an older version. Removing a node that such a run needs fails it with `plan_node_missing`. A run is durable only when it needs to be: its workflow (or a sub-workflow it calls) has a `wait`, an `undo`, or a step whose node declares `effects` other than `db.read`, or its caller holds it by key or retries it (a queue job). A run of effect-free steps writes no journal and is not resumed after a crash (a new call redoes it); its trace still shows in Studio. Each durable run holds a 30 s lease its process renews; `blokctl serve --workers` claims due wake-ups and runs whose process died, up to `--max-runs` (32) at once; `blokctl dev --workers` runs queued jobs, crons and those retries too (restart it after editing a queue or cron workflow). Every journal write is fenced by the run's generation: a process that lost its run gets `lease_lost` and stops without undoing, and a step's first stored output wins. A run that cannot renew its lease is stopped 5 s before the lease expires, and a long queue job renews its claim while it runs; each queue runs up to its trigger's `"concurrency"` jobs at once per replica (1 when unset), and each queue and each cron runs on its own, so a slow job or cron holds only itself. A retryable step error (timeout, dependency, rate limit, or a business error its node's contract lists in `"retryable"`, such as `asaas_unreachable`: one that means nothing was done) does not fail a durable run: the run is retried with backoff (2^n s), up to the failing node's contract `retries` + 1 attempts, else 5, and the caller still gets the error. A queue job is one run (`job:<id>`), so its retries skip the steps it finished; its tries are its run's attempts, so waiting for a claim another replica holds costs none. A `wait` records its target once and re-checks it on every replay, so a resume never cuts it short; name a wait (`{ "name": "cooldown", "wait": { "for": "1h" } }`) to keep its key when steps move. Parallel waits wake at their own time, and an `each` item that waits does not stop its siblings. A run waits for a signal with `{ "name": "paid", "wait": { "event": "paid", "timeout": "1h" } }` and reads it as `${paid.payload}`; the timeout fails it with `wait_timeout`. Send a signal with the `run/signal@1` node (`{ "key" | "run", "name", "payload" }`, replay-safe) or `POST /__blok/api/runs/:id/signals/:name` (or `/__blok/api/keys/:key/signals/:name`, body = payload, `Idempotency-Key` dedupes). `blokctl serve --workers` deletes finished runs, their traces, replaced plans and expired idempotency rows after 30 days, in batches, one replica at a time (`"retention": { "age": "30d" }` in blok.json, `BLOK_RETENTION_AGE`, `off` keeps everything; ADR 0029).

### Built-In Ready-to-Use Blocks & Packages (Reuse Before Building!)

Before authoring custom nodes from scratch, check the built-in catalog (`blokctl blocks list`):

| App Need / Use Case | Ready-to-Use Module | Command | Included Nodes & Routes | Adapters |
|---|---|---|---|---|
| Login, sessions, current user, auth guard | `@blok/auth` | `blokctl add block @blok/auth --db sql` | `auth/verify-credentials@1`, `auth/profile@1` · `POST /auth/login`, `GET /auth/me` | `memory`, `sql`, `drizzle` |
| Checkout, invoices, billing records | `@blok/billing` | `blokctl add block @blok/billing --db sql` | `billing/record-invoice@1` · `POST /billing/checkout` | `memory`, `sql` |
| Multi-channel user alerts (email/webhook/in-app) | `@blok/notifications` | `blokctl add block @blok/notifications --db sql` | `notifications/dispatch@1` · `POST /notifications/send` | `memory`, `sql` |
| File uploads, presigned URLs (S3/R2/local) | `@blok/storage` | `blokctl add block @blok/storage --db s3` | `storage/presign-upload@1` · `POST /storage/presign` | `s3`, `r2`, `local` |
| Background jobs, async queues | `@blok/queue` | `blokctl add block @blok/queue --db sql` | `queue/enqueue-job@1` · `POST /queues/:queue/jobs` | `memory`, `sql`, `nats` |
| Transactional emails & templates | `@blok/mail` | `blokctl add block @blok/mail --db resend` | `mail/send-template@1` · `POST /mail/send` | `resend`, `smtp` |
| Outbound signed webhooks with retries | `@blok/webhooks` | `blokctl add block @blok/webhooks --db sql` | `webhooks/deliver@1` · `POST /webhooks/deliver` | `memory`, `sql` |
| Multi-tenant workspaces/teams + RBAC | `@blok/teams` | `blokctl add block @blok/teams --db sql` | `teams/create@1` · `POST /teams` (`auth: required`) | `memory`, `sql`, `drizzle` |
| Sandboxed Stripe charge (WASI 0.2 Layer 1) | `@blok/stripe` | `blokctl install @blok/stripe --require-provenance` | `stripe/charge@1` (runs in Wasmtime, zero host deps) | `runtime.wasi` |

> **Outside services come from the connector catalog** (`well-prado/blok-catalog`): `blokctl catalog search <words>` lists ready connectors (Slack, Stripe, MongoDB, OpenAI, Google Sheets, ...) with their nodes; `blokctl add connector <name>[@version]` ejects their tested nodes into `nodes/` as app code (tracked in `blocks/<name>.block.json`, pinned in `blok.lock`, packages added to `package.json`) and prints the connection to bind; `blokctl upgrade connector <name>` merges a new version over local edits; `--from <folder|git URL>` or `BLOK_CATALOG` picks another catalog. Write a node for a service only when the catalog has none. Whole features come as recipes: `blokctl add recipe <name>` (`crud-api`, `webhook-to-slack`, `signup-with-team`, `recurring-billing`) ejects their workflows, queries and migrations (numbered after the app's) once the connectors and `@blok` blocks they name are added, pins them in `blok.lock` and prints their setup steps; `blokctl catalog search` finds them too.

> **Modular pluggable runtimes:** Always run `blokctl runtime list` first. Projects opt into runtimes in `blok.json`; if a required host runtime is missing or outdated, `blokctl` fails closed with OS-specific install commands.

---

## Development Commands

```bash
# Blok 3 Rust Core (primary)
./scripts/ci-rust-local.sh                       # Full 7-stage local CI (fmt, clippy, ring purity, tests, TCP gRPC, HTTP Registry, Postgres, Node/Bun/Python conformance)
cargo fmt --all --check
cargo clippy --offline --workspace --all-targets -- -D warnings
cargo test --offline --workspace
cargo build --release -p blok-cli --bin blokctl  # Build native blokctl binary
```

Use `rg` / `rg --files` for repo searches.

## Blok Studio

Studio lives in `apps/studio` and is served at `/__blok` by `blokctl dev`. It
shows runs, step inputs/outputs, errors, logs and metrics.
