# AGENTS.md — Blok 3 Project Guide

This project runs on the **Blok 3 native Rust core** (`blokctl`). Follow this guide
before creating or editing nodes, workflows, or runtimes.

## 1. Check Project Runtimes & Built-In Blocks First

1. Read `blok.json` to see which pluggable runtimes are enabled (`runtime.wasi`, `runtime.nodejs`, `runtime.bun`, `runtime.python3`, etc.).
2. Run `blokctl runtime list` to verify what is installed on this machine. Add a runtime with `blokctl runtime add <runtime>` (fails closed with OS install instructions if missing). `blokctl new node --runtime <lang>` also records it. Every language (nodejs, bun, python3, ruby, php, elixir, go, rust, swift, java, kotlin, csharp, dart) runs handlers locally; `--endpoint http://127.0.0.1:<port>` is only for a remote gRPC sidecar.
3. **Reuse ready-made modules before coding from scratch** (`blokctl blocks list`):

| If the app needs… | Use this ready-made module | Command | Nodes & HTTP routes included |
|---|---|---|---|
| Login, sessions, `/auth/me`, RBAC guard | `@blok/auth` | `blokctl add block @blok/auth --db sql` | `auth/verify-credentials@1`, `auth/profile@1` · `POST /auth/login`, `GET /auth/me` |
| Checkout & invoices | `@blok/billing` | `blokctl add block @blok/billing --db sql` | `billing/record-invoice@1` · `POST /billing/checkout` |
| User alerts (email/webhook/in-app) | `@blok/notifications` | `blokctl add block @blok/notifications --db sql` | `notifications/dispatch@1` · `POST /notifications/send` |
| File uploads / presigned URLs | `@blok/storage` | `blokctl add block @blok/storage --db s3` | `storage/presign-upload@1` · `POST /storage/presign` |
| Background jobs / async queues | `@blok/queue` | `blokctl add block @blok/queue --db sql` | `queue/enqueue-job@1` · `POST /queues/:queue/jobs` |
| Transactional emails | `@blok/mail` | `blokctl add block @blok/mail --db resend` | `mail/send-template@1` · `POST /mail/send` |
| Outbound signed webhooks | `@blok/webhooks` | `blokctl add block @blok/webhooks --db sql` | `webhooks/deliver@1` · `POST /webhooks/deliver` |
| Multi-tenant teams / workspaces | `@blok/teams` | `blokctl add block @blok/teams --db sql` | `teams/create@1` · `POST /teams` (`auth: required`) |
| Sandboxed Stripe charge (WASI 0.2) | `@blok/stripe` | `blokctl install @blok/stripe --require-provenance` | `stripe/charge@1` (runs in Wasmtime, zero host deps) |

## 2. Authoring Custom Nodes (Canonical Version-First Folder Layout)

Scaffold a node with `blokctl new node <domain/name@1> --runtime <nodejs|bun|python3|go|rust|java|kotlin|csharp|php|ruby|elixir|swift|dart>`.
Every node lives in its own dedicated folder under `nodes/v<major>/`:

- **≤ 20 nodes in the project:** `nodes/v1/<node-name>/<node-name>.contract.json` + `<node-name>.<ext>` (+ any helper files belonging to that node).
- **> 20 nodes in the project (or official domain blocks):** `nodes/v1/<group>/<node-name>/<node-name>.contract.json` + `<node-name>.<ext>` (+ sibling files).

Each node folder holds:

- **`<node-name>.contract.json`** — language-neutral contract:
  - Always set `"additionalProperties": false` on `output` (closed schema).
  - Declare every business error code in `"errors": [...]`.
  - Declare external side effects in `"effects": ["db" | "network" | "email"]`; a node with `"effects": []` may run again when a crashed run is replayed, so it changes nothing outside its output. `"db"` gives the handler the project database, shared by every replica (`"db.read"` gives it read-only: writes fail, and a run whose nodes only read needs no journal); never open a database driver or a SQLite file in a handler. The call returns `{ rows, rowsAffected }` (`$1, $2, …` placeholders); a list of `{ sql, params }` runs as one transaction and returns one result each; an uncaught failure (code `sql_error`) is an unexpected 500 with the database's message in the server log, so catch it only to answer a declared business code:
    - JS/TS `await ctx.sql(text, params)` · Python `ctx["sql"](text, params)` · Ruby `ctx["sql"].call(text, params)` · PHP `$ctx['sql']($text, $params)` · Elixir `ctx["sql"].(text, params)` · Dart `await ctx['sql'](text, [p])`
    - Go `ctx["sql"].(func(any, ...any) (any, error))(text, p1, p2)` · Swift `(ctx["sql"] as! (Any, [Any]) throws -> Any)(text, [p])` · Java/Kotlin `((BiFunction<Object, Object, Object>) ctx.get("sql")).apply(text, List.of(p))` · Rust `sql(text, json!([p]))` (or `sql_rows::<Row>(text, json!([p]))` into a serde struct) · C# `Blok.Sql(text, p1, p2)`
  - Declare external secrets in `"connections": { "<handle>": { "provider": "..." } }` — never read secrets from `process.env` or `os.environ`; read `ctx.connections.<handle>.<field>` instead (`blokctl connection add`).
- **Handler (`<node-name>.mjs`, `<node-name>.ts`, or `<node-name>.py`):**
  - JS/TS: `export default async function execute(input, ctx) { return { ... }; }`
  - Python: `def execute(input, ctx): return { ... }`
  - Business errors: throw an error with `.code = "<declared_error_code>"`.
  - Handlers run inside persistent per-runtime workers (a small pool per runtime, never a process per step). Compiled languages (go, rust, swift, java, kotlin, csharp, dart) build into `.blok/build/<lang>/` on first use and rebuild only when a handler changes (`blokctl build` compiles them ahead of time; `blokctl serve` refuses to boot if a worker cannot run); use the starter `blokctl new node` writes for each language's entry point and business-error type.

## 3. Authoring Workflows (Canonical Version-First Folder Layout)

JSON workflows follow the **same** version-first folder convention as nodes, with collision-free canonical IDs derived from their folder path:

- **≤ 20 workflows in the project:** `workflows/v1/<workflow-name>/<workflow-name>.json` (`"$schema": "../../../.blok/project-workflow.schema.json"`, ID `workflows/<workflow-name>@1`).
- **> 20 workflows in the project (grouped by domain):** `workflows/v1/<group>/<workflow-name>/<workflow-name>.json` (`"$schema": "../../../../.blok/project-workflow.schema.json"`, ID `workflows/<group>/<workflow-name>@1`).

Scaffold with `blokctl new workflow <name|group/name> --method POST --path /<route> --node <domain/name@1>`.

- Always include the relative `"$schema"` pointing to `.blok/project-workflow.schema.json`.
- Reference values with `${request.body.*}`, `${request.params.*}`, `${request.query.*}`, `${auth.subject}`, `${<stepName>.<field>}`.
- **Auth rule:** any workflow reading `${auth.*}` MUST set `"auth": { "mode": "required" }` (enforced statically by `blokctl check`).
- **Transactions:** a `transaction` block is one database transaction: inside it, only nodes whose `effects` are `db` or `db.read`, and no `wait`; `blokctl check` refuses anything else (a rollback cannot undo it). Use `undo` compensation or `@blok/queue` for the rest.
- **Money routes:** set `"idempotency": { "required": true }` and `"rateLimit": { "limit": 10, "per": "1m" }` on the `http` trigger, and pass `ctx.stepKey` (stable across retries and replays) to the provider as the idempotency key of each charge; a provider without idempotency keys is called only when `ctx.stepStarts` (how many times this step has started in its run, this call included) is 1, else its state is read first.
- **Agent tools:** an agent tool (`"trigger": { "mcp": { "description": "..", "auth": { "mode": "optional" }, "rateLimit": { "limit": 60, "per": "1m" } } }`, served on `POST /mcp`) reads `${request.body.*}` and `${request.headers.*}` (an API key the app resolves itself), never `query` or `params`, and a tool that moves money sets `"idempotent": true` (the same caller with the same arguments gets the same run; a run that waits or retries answers `{"status", "runId"}`, not an error).
- **Queue workflows:** `"trigger": { "queue": { "name": "payments", "concurrency": 4 } }` runs up to 4 jobs of that queue at once per replica (1 when unset); under `serve --workers` each queue and each cron run on their own, so a slow job or cron holds only itself.
- **App tables:** create and change them with `migrations/NNNN_name.sql` (`blokctl migrate new <name>`), applied at `serve`/`dev` boot; never `CREATE TABLE` from a handler, never edit an applied migration.
- **Map declared errors to HTTP status:** `"errors": { "invalid_credentials": 401 }`.

## 4. Verification Loop (Always Run After Changes)

```bash
blokctl check              # Static contract, path, auth, and transaction check + schema regen
blokctl doctor             # Verify host runtimes, blok.lock SRI digests, and workflows
blokctl openapi            # Preview OpenAPI 3.1 spec
blokctl dev --port 3000    # Local dev: HTTP + OpenAPI + MCP + Studio (/__blok) + SQLite (.blok/dev.sqlite); hot-reloads nodes/ + workflows/
blokctl dev --vm           # Same, with the Node.js/Bun workers in a microVM built like the production image (macOS on Apple Silicon or Linux; fetches libkrun once)
blokctl serve --port 8080  # Production/Serverless: JWT with exp (BLOK_JWT_SECRET or BLOK_JWT_JWKS_URL), DATABASE_URL, SIGTERM drain, /ready
blokctl migrate new <name> # Write migrations/NNNN_<name>.sql; `blokctl migrate up|status` applies or lists them
blokctl build              # Compile polyglot workers into .blok/build/<lang>/ without serving
blokctl deploy init --target keda|cloudrun|fly|aws-lambda  # Multi-stage Dockerfile (workers prebuilt per language) + scale-to-zero manifests
blokctl obs list && blokctl obs add metrics|logging|tracing|alerting|dashboards|stack [--tier lite|full]
blokctl monitor --host http://127.0.0.1:3000 [--once]      # Live terminal monitor (runs, latency, Prometheus /metrics)
```
