# Blok Framework

Blok is a modular, multi-runtime workflow orchestration framework built around a
**native Rust core (`Blok 3`, `crates/`)** with Clean Architecture, WASI 0.2
sandboxing, persistent local workers (13 languages, ADR 0019), gRPC sidecars
for 16 pluggable runtimes, a two-layer Marketplace (SRI-verified WASI packages +
ejectable modular blocks), and thin native bindings for Node.js/Bun (`@blokjs/kernel`)
and Python 3 (`blok-kernel`). Legacy TypeScript packages (`core/`, `packages/`)
remain in the repo for backward compatibility.

Keep this file, `CLAUDE.md`, `.agents/skills/blok-builder/SKILL.md`, and
`docs/d/fundamentals/context-and-state.mdx` in sync when authoring rules change.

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
- **No process-per-step:** local runtimes (`node`, `bun`, `python3`) run inside `PersistentLocalWorker` (one lazy long-lived child process per runtime).
- **Local CI Gate (mirrors GitHub Actions):** run `./scripts/ci-rust-local.sh` (fmt, strict clippy `-D warnings`, Ring 1–2 purity, workspace tests, live TCP gRPC, live HTTP Registry, ephemeral PostgreSQL, and 312-case conformance across Node, Bun, and Python 3).

### Blok 3 Authoring Surface (Projects Created with `blokctl`)

Every Blok 3 project uses language-neutral JSON contracts + canonical JSON workflows + modular runtimes:

1. **Canonical Version-First Folder Layout (Nodes & Workflows):**
   - **Nodes (`nodes/v<major>/`):**
     - **≤ 20 nodes in project:** `nodes/v1/<node-name>/<node-name>.contract.json` + `<node-name>.<ext>` (+ any sibling helpers belonging to that node).
     - **> 20 nodes in project (or official domain blocks):** `nodes/v1/<group>/<node-name>/<node-name>.contract.json` + `<node-name>.<ext>` (+ sibling files).
     - Closed JSON Schema output (`"additionalProperties": false`).
     - Declare all business error codes in `"errors": [...]` and external side effects in `"effects": [...]`.
     - Declare external credentials in `"connections": { "<handle>": { "provider": "..." } }` — never read secrets from `process.env` or `os.environ`.
     - A node that needs the project database declares `"effects": ["db"]` and calls `ctx.sql(text, params)` (Node/Bun; `ctx["sql"](...)` in Python; an array of `{ sql, params }` runs as one transaction). The host runs it on the server's own database (`serve --db` / `DATABASE_URL`, `.blok/dev.sqlite` in `dev`), so every replica shares the rows. Never open a database driver or a SQLite file from a handler (ADR 0020).
2. **Node Handler (sibling inside the node's own folder):**
   - **Node.js ESM (`<node-name>.mjs`) / Bun TS (`<node-name>.ts`):** `export default async function execute(input, ctx) { ... }`
   - **Python 3 (`<node-name>.py`):** `def execute(input, ctx): ...`
   - **WASI 0.2 (`blok.lock`):** installed via `blokctl install @scope/pkg` (runs inside Wasmtime sandbox, zero host runtime required).
   - **Ruby (`.rb`), PHP (`.php`), Elixir (`.ex`), Go (`.go`), Rust (`.rs`), Swift (`.swift`), Java (`.java`), Kotlin (`.kt`), C# (`.cs`), Dart (`.dart`):** same persistent-worker model; entry points and error types per language are in `docs/architecture/adr-0019-polyglot-local-workers.md`. Compiled languages build into `.blok/build/<lang>/` on first use (warmed in the background at `dev` boot) and rebuild only when a handler changes; `blokctl build` compiles them ahead of time. `blokctl serve` starts every polyglot worker before it accepts traffic and refuses to boot, naming the language, if one cannot run; it does not need the compilers when the workers are prebuilt. The `blokctl deploy init` Dockerfile compiles each language in its own build stage and ships only the workers plus their run-time (JRE, .NET runtime, Ruby, PHP, Elixir, Swift libraries). Standard library only (plus `serde_json` for Rust).
   - **gRPC sidecar:** optional, for remote services, configured via `blok.json` (`blokctl runtime add <lang> --endpoint ...`).
   - To emit a declared business error, throw an error carrying `.code = "<declared_code>"` (JS/Python) or the language's `BlokError`/`NodeError`; the engine maps it to the workflow's HTTP `errors` status table.
3. **JSON Workflows (`workflows/v<major>/` — same folder convention as Nodes):**
   - **≤ 20 workflows:** `workflows/v1/<workflow-name>/<workflow-name>.json` (`"$schema": "../../../.blok/project-workflow.schema.json"`, ID `workflows/<workflow-name>@1`).
   - **> 20 workflows (grouped by domain):** `workflows/v1/<group>/<workflow-name>/<workflow-name>.json` (`"$schema": "../../../../.blok/project-workflow.schema.json"`, ID `workflows/<group>/<workflow-name>@1`).
   - Canonical IDs are derived from the nested path (stripping leading `v<N>` and deduplicating `<name>/<name>.json`), so `workflows/v1/issues/create/create.json` (`workflows/issues/create@1`) and `workflows/v1/cycles/create/create.json` (`workflows/cycles/create@1`) never collide.
   - Always include the relative `"$schema"` pointing to `.blok/project-workflow.schema.json` (auto-regenerated by `blokctl init`, `new`, `add`, `install`, `check`).
   - Use `${request.body.*}`, `${request.params.*}`, `${request.query.*}`, `${auth.subject}`, `${<stepName>.<field>}`.
   - Never reference `${auth.*}` on a public route — always set `"auth": { "mode": "required" }` (enforced statically by `blokctl check`).
   - `${env.NAME}` only sees `BLOK_PUBLIC_*` variables and the names listed in `blok.json` `"env": [...]`; the rest of the process environment never reaches a workflow. Secrets go through node `connections`, never `env`.
   - Never invoke nodes with external effects (`"network"`, `"email"`, etc.) inside a `transaction` block — use durable `undo` or outbox/queue instead.
   - Use `blokctl check` and `blokctl doctor` after every edit, and run with `blokctl dev` (durable SQLite at `.blok/dev.sqlite` by default, or `--db postgres://...`; edits to `nodes/` and `workflows/` reload without a restart).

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

> **Modular pluggable runtimes:** Always run `blokctl runtime list` first. Projects opt into runtimes in `blok.json`; if a required host runtime is missing or outdated, `blokctl` fails closed with OS-specific install commands.

---

## Legacy TypeScript Monorepo Structure (`core/`, `packages/`)

```txt
blok/
├── crates/                  # Blok 3 Rust core (primary)
├── core/
│   ├── core/                # @blokjs/core - TS public authoring surface
│   ├── runner/              # @blokjs/runner - TS execution engine
│   ├── shared/              # @blokjs/shared - shared runtime types
│   └── workflow-helper/     # @blokjs/helper - legacy/object workflow DSL + schemas
├── apps/studio/             # @blokjs/studio - trace visualization UI (served by blok-server at /__blok)
├── packages/
│   ├── cli/                 # legacy TS blokctl
│   ├── client/              # typed client
│   ├── lsp-server/
│   └── vscode-extension/
├── sdks/                    # language SDKs
├── triggers/                # http, mcp, grpc, webhook, websocket, sse, cron, pubsub, worker
├── nodes/                   # legacy built-in TS nodes (@blokjs/api-call, @blokjs/helpers, etc.)
└── runtimes/                # runtime process definitions
```

## Development Commands

```bash
# Blok 3 Rust Core (primary)
./scripts/ci-rust-local.sh                       # Full 7-stage local CI (fmt, clippy, ring purity, tests, TCP gRPC, HTTP Registry, Postgres, Node/Bun/Python conformance)
cargo fmt --all --check
cargo clippy --offline --workspace --all-targets -- -D warnings
cargo test --offline --workspace
cargo build --release -p blok-cli --bin blokctl  # Build native blokctl binary

# Legacy TypeScript workspace
bun install
bun run build
bun run test
bun run lint
bun run ci:fast
bun run ci:packaging

bun run runner:dev
bun run runner:test
bun run helper:dev
bun run helper:test
bun run core:build:dev

bun run http:dev
bun run build:cli
bun run cli:dev
bun run cli:test
bun run nodes:build
```

Use `rg` / `rg --files` for repo searches. Use Biome, not ESLint or Prettier.

Always build with `bun run build`, never a bare `bunx nx run-many -t build`:
the root script appends `scripts/fix-esm-extensions.ts`, which rewrites the
emitted relative imports to the explicit `./x.js` form Node's ESM loader
requires. Without it every `dist/` is Bun-only (#687). `bun run ci:packaging`
proves the packed tarballs import under real Node.

The nx daemon is disabled in `nx.json` (`useDaemonProcess: false`). It hashed
build inputs from a filesystem watcher, so an edit made just before a build
could be hashed at its OLD content: cache hit, task skipped, `dist/` left
stale — and every test, scaffold and packaging gate then read the previous
build (#1067). `bun run build:check` edits a source file, rebuilds, and fails
if `dist` does not carry the edit; the recovery for a stale tree is
`bunx nx reset && bun run build`.

## Authoring Surface

New TypeScript workflows use the typed-handle DSL from `@blokjs/core`.

```ts
import { branch, gt, http, step, tpl, workflow } from "@blokjs/core";

export default workflow("order-intake", { version: "1.0.0", trigger: http.post("/orders") }, (req) => {
  const order = step("validate", validateOrder, { body: req.body });
  step("summary", summarize, { line: tpl`order ${order.id}` });
  branch("lane", gt(order.total, 100), {
    then: () => {
      step("premium", routeOrder, { lane: "premium" });
    },
    else: () => {
      step("standard", routeOrder, { lane: "standard" });
    },
  });
});
```

The authoring rule is simple:

- `workflow(name, opts, build)` defines the workflow.
- The `build(entry)` callback receives the trigger entry handle.
- `step(id, node, inputs, opts?)` runs a node and returns a typed output handle.
- Pass handles into later step inputs directly.
- Use `tpl` when a string contains handles.
- Use `eq`, `ne`, `gt`, `gte`, `lt`, `lte`, or `not` for branch conditions.
- Use the `js` tagged template only for non-structural escape hatches.

Do not write new workflow data flow with `js/` strings or raw `ctx`
condition strings. Those are legacy/compiled forms, not the authoring
model. (The `$` proxy that used to be a third such form is deleted
entirely — see `docs/c/migration-guides/dollar-proxy-removal.mdx`.)

In JSON workflows the same references are carried **structurally** in step
`inputs` — `{"$ref": {"step": "fetch", "path": ["data"]}}`, `@trigger` for the
trigger payload, `@error` for a caught error, `{"$tpl": [...]}` for a string
that embeds one. A load-boundary pass lowers them to the wire format. Legacy
`"js/ctx...."` inputs still load but warn once per workflow at boot; run
`blokctl migrate refs` and see
`docs/c/migration-guides/legacy-expression-strings.mdx`. `scripts/check-no-legacy-expr.sh`
gates this on the authoring surface (docs, templates, examples, editor
packages, these guides).

## Entry Handles

Name the callback argument by trigger kind:

| Trigger | Entry handle | Reads |
|---|---|---|
| HTTP | `req` | `req.body`, `req.params`, `req.query`, `req.headers` |
| Worker | `job` | `job.body`, `job.params.queue`, `job.params.jobId`, `job.params.attempt` |
| Webhook | `event` | `event.body`, `event.headers`, `event.params` |
| Pub/Sub | `msg` | `msg.body`, `msg.headers`, `msg.params` |
| Cron | `tick` | `tick.params`, `tick.headers` |
| gRPC | `rpc` | `rpc.body`, `rpc.params`, `rpc.headers` |
| SSE | `stream` | `stream.params`, `stream.query`, `stream.headers` |
| WebSocket | `conn` | `conn.body`, `conn.params`, `conn.headers` |
| MCP | `call` | `call.body`, `call.headers` |

All entry handles point at the trigger payload in the runtime context; the
names and types help authors pick the right mental model.

## Nodes

Always author nodes with `defineNode()` from `@blokjs/core`.

```ts
import { defineNode } from "@blokjs/core";
import { z } from "zod";

export default defineNode({
  name: "fetch-user",
  description: "Fetches a user by ID",
  input: z.object({ userId: z.string().uuid() }),
  output: z.object({
    user: z.object({ id: z.string(), email: z.string().email() }),
  }),
  async execute(ctx, input) {
    ctx.logger.log(`fetching ${input.userId}`);
    const user = await db.users.findById(input.userId, { signal: ctx.signal });
    return { user };
  },
});
```

The node-side `ctx` ABI is kept. Use it for runtime concerns:

| Field | Purpose |
|---|---|
| `ctx.request` | Trigger payload in runtime form. |
| `ctx.logger` | Structured logs that show in traces. |
| `ctx.env` | Environment variables. |
| `ctx.signal` | Cooperative cancellation. |
| `ctx.publish(name, value)` | Rare side-channel publication. Prefer returning data. |
| `ctx.connection` | WebSocket-only connection API. Prefer helper nodes. |
| `ctx.stream` | SSE-only stream API. Prefer helper nodes. |

Hard rules:

- Keep Zod `input` and `output` schemas.
- Return output; never mutate `ctx.state` or `ctx.vars`.
- Do not create class-based `BlokService` nodes.
- Avoid `any`; use `unknown` and narrow.
- Throw plain `Error` for failures unless a specific framework error is needed.

### Capability manifests

Nodes and workflows may declare `capabilityManifest` v1 metadata: explicit
effects, narrow required capabilities, opaque secret reference names,
determinism/idempotency, maturity, resource bounds, and optional
runtime/trigger constraints. Select the narrowest truthful declaration. Never
put a secret value in a manifest, workflow value, log, trace, or model context.

Missing metadata remains backward compatible for ordinary execution, but is
never agent-safe by default. Only a valid `agent-compatible` manifest is
eligible for later agent policy evaluation; `trusted-legacy`,
`denied-to-agents`, missing, and invalid manifests fail closed at that boundary.
See `docs/d/fundamentals/capability-manifests.mdx` and ADR 0003.

Agent-facing steps may declare `agentStep`, `approval`, `assertionGate`,
`evidenceGate`, and `outputTrust` metadata. The runner requires explicit agent
completion, routes approval `ask` through the durable H1-01 interaction port,
and validates assertion/evidence gates before publishing state. Model output
cannot establish trusted provenance; `outputTrust: "trusted"` requires a
deterministic non-agent implementation and valid capability manifest.

## Handles and Persistence

Every successful step stores its output at `ctx.state[id]`. A failed step writes
nothing. The handle returned by `step()` is how authors read that output later.

```ts
const user = step("load-user", loadUser, { userId: req.params.id });
step("send", sendEmail, { to: user.user.email });
```

Fourth-argument knobs:

| Knob | Effect |
|---|---|
| none | Store at `ctx.state[id]`. |
| `{ as: "name" }` | Store at `ctx.state[name]`; returned handle is rooted there. |
| `{ spread: true }` | Merge returned object keys into top-level state. |
| `{ ephemeral: true }` | Store nothing; returned handle is unreadable. |

`ephemeral: true` is only for side effects such as logging, audit, response
helpers, or emitters. Do not read an ephemeral handle.

## Strings and Escape Hatches

Use `tpl` for strings that contain handles:

```ts
step("notify", notify, { message: tpl`order ${order.id} is ${order.status}` });
```

Use `js` only when structural handles cannot express the value:

```ts
step("classify", classify, {
  lane: js`${order.total} > 100 ? "premium" : "standard"`,
});
```

`js` emits an opaque mapper expression. It is the escape hatch for ternaries,
nullish defaults, `.map`, date/env reads, and similar logic. Prefer handles,
`tpl`, and branch operators first.

`@blokjs/expr` is node-specific: its `expression` input is plain JavaScript for
that node to evaluate. Do not prefix it with a mapper marker.

## Control Flow

Use callback control-flow primitives from `@blokjs/core`.

```ts
branch("route", order.inStock, {
  then: () => {
    step("ship", shipOrder, { id: order.id });
  },
  else: () => {
    step("backorder", backorder, { id: order.id });
  },
});

const reserved = forEach(order.items, (item, index) => {
  step("reserve", reserveInventory, { sku: item.sku, index });
}, { as: "line" });

switchOn(event.body.kind, {
  cases: [
    { when: "payment", do: () => step("payment", handlePayment, { event: event.body }) },
  ],
  default: () => step("unknown", logUnknown, { event: event.body }, { ephemeral: true }),
}, { id: "route-event" });

tryCatch("saga", {
  try: () => step("charge", chargeCard, { order }),
  catch: (err) => step("rollback", refund, { reason: err.message }),
});
```

Branch conditions use typed operators (`eq`, `ne`, `gt`, `gte`, `lt`, `lte`,
`not`) or a boolean handle. `switchOn` case `when` values are static literals.

### Four Footguns

1. Arm-scoped handles do not escape their arm. To use a result downstream,
   use the flow primitive's returned handle when it has one, such as `forEach`
   results, or have every branch/switch/tryCatch arm write to one shared `as`
   key with unique step ids.
2. Ephemeral handles are unreadable.
3. Step ids are one flat namespace, including mutually exclusive arms.
4. `forEach` `as` and `asIndex` keys share the same state namespace as step
   ids and outer loops.

See `docs/d/primitives/handles-and-footguns.mdx`.

## Sub-workflows

Use `subworkflow(id, name, inputs, opts?)` from `@blokjs/core`. The child is
looked up by name at dispatch time, so there is no node schema to type the
response from — pass an explicit type parameter for a typed read (defaults to
`unknown`, same convention as `runtimeNode<In, Out>`).

```ts
const receipt = subworkflow<{ data: string }>("receipt", "send-receipt", { orderId: order.id });
step("respond", RespondNode, { body: receipt.data }, { ephemeral: true });
```

The parent step inputs become the child workflow's request body. With
`wait: true` (default), the child response is stored at the parent step key and
the returned handle points there. The child name must match the registered
workflow name.

## Worker Workflows

Use the same handle DSL. The entry handle is `job`.

```ts
import { step, workflow } from "@blokjs/core";

export default workflow(
  "process-background-job",
  { version: "1.0.0", trigger: { worker: { queue: "background-jobs", concurrency: 5, retries: 3 } } },
  (job) => {
    step("process", processJob, {
      payload: job.body,
      jobId: job.params.jobId,
      attempt: job.params.attempt,
    });
  },
);
```

Runtime mapping:

```txt
job.body                 -> job payload
job.params.queue         -> queue name
job.params.jobId         -> job id
job.params.attempt       -> current attempt
ctx.vars._worker_job     -> full runtime metadata inside node execute only
```

`trigger.queue` is not a usable trigger kind. Use `worker`.

## Trigger Types

| Trigger | Key config |
|---|---|
| `http` | `method`, `path`, `accept` |
| `grpc` | `service`, `method`, `proto` |
| `cron` | `schedule`, `timezone` |
| `pubsub` | `provider`, `topic`, `subscription` |
| `webhook` | `source`, `events`, `secret` |
| `websocket` | `events`, `path` |
| `sse` | `events`, `channels`, `path` |
| `mcp` | `path`, `serverName`, `tool` or `resource`, `transports` |
| `worker` | `queue`, `concurrency`, `retries`, `provider` |

Trigger-level middleware, scheduling, concurrency keys, and reliability options
apply across trigger kinds when supported by their schema.

## Runtime Nodes

JavaScript/TypeScript nodes target the project's explicit `runtime` selection
(`node`, `bun`, or `deno`), while the orchestrator host is a separate concern.
The canonical step kinds are `runtime.nodejs`, `runtime.bun`, and
`runtime.deno`. Other runtimes use `type: "runtime.<lang>"`: project handlers run on
local persistent workers (ADR 0019); the ports below apply only to remote gRPC sidecars.
Legacy `nodejs`, `typescript`, and `ts` aliases normalize to Node.js with an
actionable diagnostic; they never select Bun or Deno.

| Runtime | Step type | Default port |
|---|---|---|
| Go | `runtime.go` | 9001 |
| Rust | `runtime.rust` | 9002 |
| Java | `runtime.java` | 9003 |
| Kotlin | `runtime.kotlin` | 9011 |
| C# | `runtime.csharp` | 9004 |
| PHP | `runtime.php` | 9005 |
| Ruby | `runtime.ruby` | 9006 |
| Elixir | `runtime.elixir` | 10010 |
| Python3 | `runtime.python3` | 9007 |
| Swift | `runtime.swift` | 9008 |
| Dart | `runtime.dart` | 9009 |

The JavaScript runtime contract, worker topology, package-manager separation,
and permission boundary are governed by
`docs/architecture/adr-0016-javascript-runtimes.md`. Deno is schema- and
resolver-visible in the current contract slice; its persistent worker is a
later implementation slice. No runtime may spawn a fresh process per step.

Use generated runtime stubs when available, then pass the stub node value to
`step()`.

## Legacy Object/JSON Workflows

The object-style `workflow({ steps: [...] })` surface in `@blokjs/helper` and
JSON workflows remain supported for compatibility and migration. New TypeScript
workflows should use callback handles.

| Legacy v1 / mapper form | v2 IR meaning | Handle DSL authoring |
|---|---|---|
| `steps[].name` + `nodes[name].inputs` | `steps[].id` + inline `inputs` | `step("id", node, inputs)` |
| `steps[].node` | `steps[].use` | pass the node object to `step()` |
| `set_var: true` | default persistence | no option needed |
| `set_var: false` | `ephemeral: true` | `step("id", node, inputs, { ephemeral: true })` |
| previous response reads | previous step result | keep and pass the producing handle |
| request/body reads | trigger request | read the entry handle |
| template strings | mapper template | `tpl` |
| raw branch comparison | branch expression | branch operators or boolean handle |

`blokctl migrate workflows` converts old workflow shapes. The runner rejects
the removed `set_var` field at load time.

## Testing

Use Vitest. Focus tests around the touched package, then run broader pipelines
for shared behavior.

```bash
bun run --filter @blokjs/runner test
bun run --filter blokctl test
bun run --filter @blokjs/runner typecheck
bun run lint:check
bun run ci:fast
```

Concurrency is capped on purpose (#867): `nx.json` pins `"parallel": 3` and
the root `test` scripts set `VITEST_MAX_WORKERS=3`, so a full run stays at
~9 worker processes. Unbounded, each `vitest run` defaults to `cpus - 1`
workers and nx runs 3 projects at once — ~27 processes on a 10-core box,
which is enough oversubscription to make timing-sensitive suites flake.
Raise both together if you have the cores; do not raise one without the other.

Testing utilities — all from `@blokjs/core/testing`, no server and no config:

- `runNode(node, input, opts?)` — one node, Zod-validated in and out, returns
  its typed output (rejects on failure).
- `runWorkflow(wf, input, opts?)` — takes the `workflow()` export directly and
  runs it through the real engine. `run.ok`, `run.response`, `run.state(id)`,
  `run.step(id)` (resolved `inputs`, `output`, `executed`), `run.steps`.
  `opts.mock` replaces nodes by ref, validated against that node's output schema.
- `NodeTestHarness` / `WorkflowTestRunner` — the classes underneath, when you
  need the raw result envelope or manual node registration.

Author docs: `docs/d/fundamentals/testing.mdx`.

## SPA / Inertia

Blok speaks the Inertia **v3** protocol against the stock
`@inertiajs/react | vue3 | svelte` client. A page is a workflow, a prop is a
step, and the contract is declared ONCE outside the workflow callback so the
frontend can `import type` it.

```ts
import { http, workflow } from "@blokjs/core";
import { always, defer, definePage, shared } from "@blokjs/inertia";

export const Dashboard = definePage("Dashboard", {
  auth: always(currentUser),                          // exempt from only/except
  orders: listOrders,                                 // regular
  stats: defer(heavyStats, { group: "dashboard" }),   // announced, fetched next
});

export default workflow("dashboard", { version: "1.0.0", trigger: http.get("/") }, (req) => {
  Dashboard.render(req, "page", "/", { orders: { userId: shared(currentUser, "auth").id } });
});
```

- `render(req, id, url, inputs, options?)` takes **node inputs per prop**, not
  values, and emits ONE `page` control step. The runner resolves the selected
  props in parallel as steps `<id>.<key>` (plus `<id>.$render`), so per-prop
  `retry` / `idempotencyKey` / `maxDuration` work and a prop can be a
  `runtimeNode()` in any language.
- Props run concurrently: one prop can never read another's output. Read the
  request, or a middleware step's output through `shared(node, "auth")`.
- Modes: `always`, `optional`, `defer`, `merge`, `once`, `scroll` — `merge` and
  `scroll` only describe what the CLIENT does, so they compose with the others.
- Middleware is the EXISTING middleware system: `inertia.shared` (steps `auth`
  and `flash`), `inertia.auth`, `inertia.csrf`, `inertia.encryptHistory`,
  registered by name. **`auth` and `flash` are reserved step ids.**
- There is no session store: flash and error bags ride a signed one-shot cookie
  and `BLOK_FLASH_SECRET` is required.
- Test with `runPage()` / `runPrecognition()` from `@blokjs/core/testing`; a
  prop's step id is `"<pageId>.<propKey>"`.
- Never hand-roll the page object — the wire format lives only in
  `@blokjs/inertia`.
- Two deployment modes: **in-project** (Vite app in `client/`, built into
  `client/dist`, served by Blok via `BLOK_STATIC_DIR`) and **standalone** (a
  separate Vite app on its own origin, reaching Blok through
  `BLOK_CORS_ORIGIN`). Both speak the same protocol; only static serving and
  CORS differ.
- The commands: `blokctl gen app-types` (writes `blok-pages.d.ts` +
  `blok-routes.ts`), `blokctl add spa` (scaffolds the client into an existing
  project; `blokctl create spa` for a new one), `blokctl inertia start-ssr` /
  `stop-ssr` / `check-ssr`, and `blokctl inertia doctor` (shell markers, page
  existence, secrets, `ASSET_VERSION`, `inertia.csrf`, SSR health).
- `--kit auth` on `add spa` (or `create project --spa <fw> --kit auth`) is the
  auth starter kit: `@blokjs/session` + `@blokjs/auth`, the ten routes written
  as one file each under `src/workflows/auth/`, the `Auth/*` + `Dashboard`
  pages with a `GuestLayout`, generated session/flash secrets, and
  `inertia.session,inertia.shared,inertia.csrf` as the global chain. See
  `docs/d/spa/starter-kit.mdx`.
- An agent can read the page contract without reading source: the MCP tools
  `inertia.pages.list`, `inertia.page.get(component)` and
  `inertia.routes.list` (read-only, dev-only unless `BLOK_INERTIA_MCP=1`), and
  `docs/llms.txt` / `docs/llms-full.txt`.

Author docs: `docs/d/spa/` (start at `docs/d/spa/index.mdx`). Runnable
examples: `examples/inertia-{react,vue,svelte,standalone}`.

## Blok Studio

Studio lives in `apps/studio` and is served at `/__blok` by triggers that enable
tracing. It shows runs, step inputs/outputs, errors, logs, metrics, queues, and
concurrency state.

## Import Patterns

```ts
// New authoring surface
import { defineNode, workflow, step, branch, forEach, switchOn, tryCatch, tpl, js, http } from "@blokjs/core";
import { eq, ne, gt, gte, lt, lte, not } from "@blokjs/core";

// Runtime/testing internals when needed
import { Configuration, Runner } from "@blokjs/core/runtime";
import { runNode, runWorkflow, NodeTestHarness, WorkflowTestRunner } from "@blokjs/core/testing";

// Shared runtime types
import type { Context, RequestContext, ResponseContext } from "@blokjs/shared";

// Zod
import { z } from "zod";
```

## Do Not

- Do not author new workflow data flow with mapper strings or raw condition
  strings. (`$` proxies no longer exist — the import doesn't compile.)
- Do not mutate `ctx.state` or `ctx.vars` inside nodes.
- Do not read ephemeral handles.
- Do not reuse step ids anywhere in a workflow.
- Do not name a `forEach` `as` key after an existing step id or outer loop key.
- Do not create class-based nodes.
- Do not skip Zod schemas.
- Do not use `any` unless there is no reasonable alternative.
- Do not hardcode runtime ports when env vars exist.
- Do not edit generated `.blok/runtimes/` files.
- Do not use ESLint/Prettier.
- Do not call `process.exit()` from a `blokctl` command. Exported command
  functions throw; `withErrorBoundary` (`packages/cli/src/services/commander.ts`)
  wraps every `.action()`, prints the message once and sets `process.exitCode`,
  which is what lets the telemetry flush run. `scripts/check-no-process-exit.sh`
  gates it; clack cancel paths and a long-running command's final signal exit
  are the only exceptions, and each carries a `#899 allow-list` comment.

## Do

- Keep GitHub Project issue/PR status current when doing roadmap work.
- Use one branch and one PR per issue.
- Use `defineNode()` for nodes and callback handles for workflows.
- Keep nodes small and single-purpose.
- Run focused tests first, then the local pipeline relevant to the change.
