# CLAUDE.md - Blok quick reference

Read `AGENTS.md` (and `.claude/skills/blok-builder/SKILL.md`) for the full repo
and Blok 3 authoring guide. Keep this file and `AGENTS.md` in sync when
authoring rules change.

## Blok 3 Rust Core (Primary)

```bash
# Local CI & workspace checks (no GitHub Actions required)
./scripts/ci-rust-local.sh
cargo fmt --all --check
cargo clippy --offline --workspace --all-targets -- -D warnings
cargo test --offline --workspace

# Building modular apps with native blokctl
blokctl runtime list                                     # Probe host OS runtimes (16 pluggable runtimes)
blokctl runtime add go --endpoint http://127.0.0.1:9001  # Optional: wire a REMOTE gRPC sidecar (local handlers need no sidecar)
blokctl init <app> --runtimes runtime.wasi,runtime.nodejs,runtime.bun,runtime.python3  # Creates ./<app>; omit <app> to initialize the current directory
blokctl blocks list                                      # Inspect 8 official ejectable modular blocks
blokctl add block @blok/auth --db sql                    # Eject modular block (also: billing, notifications, storage, queue, mail, webhooks, teams)
blokctl install @blok/stripe --require-provenance        # Install Layer 1 SRI-verified WASI 0.2 package into blok.lock
blokctl new node <domain/name@1> --runtime <lang>        # Scaffold closed contract + starter handler (13 languages, all on persistent local workers)
blokctl new workflow <name|group/name> --node <domain/name@1>  # Scaffold versioned workflow (workflows/v1/...) wired to .blok/project-workflow.schema.json
blokctl check && blokctl doctor                          # Static type/auth/effect check + SRI & host runtime check
blokctl dev --port 3000                                  # Dev: HTTP + OpenAPI + MCP + Studio (/__blok) + SQLite (.blok/dev.sqlite); hot-reloads nodes/ + workflows/
blokctl dev --vm                                         # Dev with the Node.js/Bun workers in a libkrun microVM built like the production image (ADR 0026)
blokctl serve --port 8080 --db postgres://...            # Production/Serverless: JWT with exp (BLOK_JWT_SECRET + BLOK_JWT_PREVIOUS_SECRETS, or BLOK_JWT_JWKS_URL; ADR 0030), SIGTERM drain, /health + /ready; --workers resumes due and orphaned runs (--max-runs 32), runs each queue (up to its trigger's `concurrency`, 1 when unset) and each cron in its own task and deletes finished runs after 30 days (ADR 0029); `BLOK_DB_POOL_MAX` caps each of its two Postgres pools (default 10)
blokctl migrate new <name> && blokctl migrate up|status  # App tables: migrations/NNNN_<name>.sql, applied in order at serve/dev boot (ADR 0029)
blokctl build [--lang go,java] [--out <dir>]             # Compile polyglot workers into .blok/build/<lang>/ without serving
blokctl deploy init --target keda|cloudrun|fly|aws-lambda # Multi-stage Dockerfile (polyglot workers prebuilt per language) + scale-to-zero manifests
blokctl cloud deploy --tier hibernate|always-on          # BLOK Cloud v0 (`az login` + ~/.blokcloud secrets): ACR build, app database + role, ARM PUT to Azure Container Apps, prints the URL; `blokctl cloud logs -f`
blokctl obs list && blokctl obs add metrics|logging|tracing|alerting|dashboards|stack [--tier lite|full]   # /metrics, OTLP trace per run (OTEL_EXPORTER_OTLP_ENDPOINT), /ready, alerts + Grafana (ADR 0031)
blokctl monitor --host http://127.0.0.1:3000 [--once]     # Live terminal monitor (/health, /__blok/runs, /metrics)
```

### Blok 3 Authoring Rules (Must Follow)

- **Reuse built-in blocks first:** `@blok/auth`, `@blok/billing`, `@blok/notifications`, `@blok/storage`, `@blok/queue`, `@blok/mail`, `@blok/webhooks`, `@blok/teams` (Layer 2 ejectable source) and `@blok/stripe` (Layer 1 WASI 0.2).
- **Canonical `v1/` folder layout (Nodes & JSON Workflows):**
  - **≤ 20 items:** `nodes/v1/<node>/<node>.{contract.json,ext}` and `workflows/v1/<wf>/<wf>.json` (`"$schema": "../../../.blok/project-workflow.schema.json"`).
  - **> 20 items (or official domain blocks):** `nodes/v1/<group>/<node>/<node>.{contract.json,ext}` and `workflows/v1/<group>/<wf>/<wf>.json` (`"$schema": "../../../../.blok/project-workflow.schema.json"`). Nested workflow IDs are collision-free (`workflows/<group>/<wf>@1`).
- **Closed contracts:** every node contract sets `"additionalProperties": false` on `output`, explicit `"errors"` codes, explicit `"effects"`, and `"connections"` for external secrets (never `process.env`/`os.environ`). A node that needs the project database declares `"effects": ["db"]` and uses `ctx.sql(text, params)` (Python `ctx["sql"]`; every language's call is in ADR 0020 and the project `AGENTS.md`), run by the host on `serve --db`/`DATABASE_URL` (`.blok/dev.sqlite` in dev); never open a DB driver or SQLite file in a handler (ADR 0020). A list `ctx.sql([{sql, params, expect: {rows: 1}}])` is one transaction; a statement touching another row count rolls it all back with `sql_expect_failed` (ADR 0027). An app's tables come from `migrations/NNNN_name.sql` (`blokctl migrate new <name>`); never `CREATE TABLE` from a handler, never edit an applied migration (ADR 0029).
- **Local handlers:** `.mjs`/`.ts` export `default async function execute(input, ctx)`, `.py` defines `def execute(input, ctx)`; `.rb`, `.php`, `.ex`, `.go`, `.rs`, `.swift`, `.java`, `.kt`, `.cs` and `.dart` follow the per-language contract in `docs/architecture/adr-0019-polyglot-local-workers.md` (compiled ones build into `.blok/build/<lang>/`). All execute in persistent workers (a small pool per runtime, never a process per step); Node.js, Bun and Rust workers take many requests at once (ADR 0025), so module-level state in those handlers must be safe to share. Throw an error with `.code = "<declared>"` (or the language's `BlokError`/`NodeError`) for business errors. Every handler reads `ctx.stepKey` (`<runId>:<step path>`, the same on every retry and replay of that step; null outside a run) `ctx.attempt` (1, then higher on each retry) and `ctx.stepStarts` (how many times this step has started in its run, this call included): pass `ctx.stepKey` to an outside service as the idempotency key of an effect (a PSP charge), and send an effect whose receiver takes no idempotency key only when `ctx.stepStarts` is 1 (else read its state first). A worker that dies or hangs fails its requests with the retryable `worker_lost` (503 over HTTP) and is replaced at once; a durable run retries the step.
- **Workflows:** always reference the relative `"$schema"` to `.blok/project-workflow.schema.json`; use `${request.body.*}`, `${auth.subject}`, `${stepName.field}`; never use `${auth.*}` without `"auth": { "mode": "required" }`; a `transaction` block is one database transaction: inside it only nodes whose `effects` are `db` or `db.read`, and no `wait` (`blokctl check` refuses anything else, since a rollback cannot undo it; use `undo` or `@blok/queue` for the rest); a route that moves money sets `"idempotency": { "required": true }` and `"rateLimit": { "limit": 10, "per": "1m" }` on its `http` trigger (ADR 0028), and an open durable run answers `202 {"status": "retrying", "runId"}`; an agent tool (`"trigger": { "mcp": { "description": "..", "auth": { "mode": "optional" }, "rateLimit": { "limit": 60, "per": "1m" } } }`, served on `POST /mcp`) reads `${request.body.*}` and `${request.headers.*}` (an API key the app resolves itself), never `query` or `params`, and a tool that moves money sets `"idempotent": true` (the same caller with the same arguments gets the same run; a run that waits or retries answers `{"status", "runId"}`, not an error); `/health` and `/ready` belong to the host (`/ready` answers before any workflow route), so never bind a workflow there; blok.json `"redact": [..]` adds key names (on top of `password`, `token`, `cardNumber`, …) hidden from logs and the Studio run API, while the journal keeps real values for replay (ADR 0030); `${env.NAME}` only sees `BLOK_PUBLIC_*` and names listed in `blok.json` `"env"` (secrets go through `connections`); a run is durable (journaled, resumed after a crash) only when its workflow has a `wait`, an `undo`, or a step whose node declares `effects` other than `db.read`, so declare them honestly; a durable run finishes on the workflow version it started with (ADR 0022), so an edit reaches new runs only; a retryable step error retries the durable run with backoff, up to the contract's `retries` + 1 attempts (else 5); `wait: {event, timeout?}` waits for a signal (sent by the `run/signal@1` node or `POST /__blok/api/runs/:id/signals/:name`), read as `${<waitName>.payload}`. Also: a `.rs` file under `workflows/` holding one `#[workflow] async fn`, or a `.ts` file holding `export default workflow(..)` (ADR 0023), is loaded like a JSON workflow, with nodes named by Rust path (`shop/create-order@1` is `shop::create_order`, `@2` is `shop::create_order_v2`) or TypeScript path (`shop.createOrder`, `shop.createOrderV2`, typed by `.blok/workflow.d.ts`).
- **Rust core boundaries:** `blok-domain` (Ring 1) and `blok-engine` (Ring 2) must stay free of `reqwest`/`axum`/`sqlx`/`wasmtime`/`tonic`; zero `unwrap`/`expect`/`panic` in `src/`; max 65 lines/fn; zero `process::exit()` in CLI commands.
