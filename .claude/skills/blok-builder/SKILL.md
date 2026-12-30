---
name: blok-builder
description: >-
  Build modular applications, custom nodes, and declarative workflows with the Blok 3
  Rust core (`blokctl`). Use whenever creating a new Blok project, choosing built-in
  ready-made modular blocks or WASI 0.2 packages for an application, authoring Node.js,
  Bun, Python 3, WASI, or gRPC nodes, wiring HTTP/Cron/Queue/Webhook/MCP workflows,
  managing S10 connections, or debugging `blokctl check`, `doctor`, and `dev`.
---

# Blok 3 Application, Node & Workflow Builder

You are building on the **Blok 3 native Rust core** (`blokctl`). Always follow this
5-step procedure so every project is modular, statically checked, secure by default,
and reuses official built-in blocks instead of reinventing common infrastructure.

---

## Step 1 — Check Built-In Ready-to-Use Blocks & Packages FIRST

Before writing any custom node for common backend capabilities, inspect what Blok 3
already ships out of the box (`blokctl blocks list`):

### A. Official Ejectable Modular Blocks (Layer 2 — full editable source)

When ejected via `blokctl add block <name> --db <adapter>`, these write closed node
contracts, starter executable handlers, and checked workflows straight into your repo
(and can later be upgraded cleanly with 3-way merge via `blokctl upgrade block <name>`).

| Block | Command | Ready-to-Use Node IDs | Included HTTP Routes | Adapters |
|---|---|---|---|---|
| `@blok/auth` | `blokctl add block @blok/auth --db sql` | `auth/verify-credentials@1`, `auth/profile@1` | `POST /auth/login` (401 on `invalid_credentials`), `GET /auth/me` (`auth: required`) | `memory`, `sql`, `drizzle` |
| `@blok/billing` | `blokctl add block @blok/billing --db sql` | `billing/record-invoice@1` | `POST /billing/checkout` (201) | `memory`, `sql` |
| `@blok/notifications` | `blokctl add block @blok/notifications --db sql` | `notifications/send@1`, `notifications/preferences@1`, `notifications/inbox@1`, `notifications/record-delivery@1` (3.x `notifications/dispatch@1` kept) | `POST /notifications` (admin; `workflows/notifications/notify@1` as a step), `GET /notifications`, `POST /notifications/read`, `GET`/`PUT /notifications/preferences`, `PUT /notifications/defaults`, `POST /notifications/send` (3.x); the app sends each channel in `workflows/notifications/deliver-<channel>@1` | `sql` (`memory`: 3.x only) |
| `@blok/storage` | `blokctl add block @blok/storage --db s3` | `storage/presign-upload@1` | `POST /storage/presign` (200) | `s3`, `r2`, `local` |
| `@blok/queue` | `blokctl add block @blok/queue --db sql` | `queue/enqueue-job@1` | `POST /queues/:queue/jobs` (202) | `memory`, `sql`, `nats` |
| `@blok/mail` | `blokctl add block @blok/mail --db resend` | `mail/send-template@2` | `POST /mail/send` (202) | `resend`, `smtp` |
| `@blok/webhooks` | `blokctl add block @blok/webhooks --db sql` | `webhooks/deliver@1` | `POST /webhooks/deliver` (200, idempotent, 3 retries) | `memory`, `sql` |
| `@blok/teams` | `blokctl add block @blok/teams --db sql` | `teams/create@1` | `POST /teams` (201, `auth: required`) | `memory`, `sql`, `drizzle` |

### B. Official Sandboxed WASI 0.2 Packages (Layer 1 — `blok.lock` SRI-verified)

Run inside the built-in Wasmtime 29 sandbox with zero host runtime dependencies:

| Package | Command | Node ID | Input / Output |
|---|---|---|---|
| `@blok/stripe` | `blokctl install @blok/stripe --require-provenance` | `stripe/charge@1` | `{ amount: integer }` → `{ chargeId: string, status: string }` |

### C. Quick Selection Matrix by Application Type

Match the user's app description to the right starter blocks immediately:

- **B2B Multi-Tenant SaaS:** `@blok/auth` + `@blok/teams` + `@blok/billing` + `@blok/mail` + `@blok/stripe` (WASI)
- **E-commerce / Digital Checkout:** `@blok/auth` + `@blok/billing` + `@blok/stripe` (WASI) + `@blok/notifications` + `@blok/webhooks` + `@blok/queue`
- **Media / File / AI Processing App:** `@blok/auth` + `@blok/storage` (`s3`/`r2`) + `@blok/queue` + custom `runtime.python3` or `runtime.bun` processing nodes
- **Integration / Webhook Automation Hub:** `@blok/webhooks` + `@blok/queue` + `@blok/notifications` + custom connector nodes with S10 connections
- **Internal API / Microservice:** `blokctl init` + `@blok/auth` (if authenticated) + domain-specific custom nodes

---

## Step 2 — Probe & Enable Pluggable Runtimes

Runtimes in Blok 3 are modular and opt-in per project (`blok.json`):

```bash
blokctl runtime list
```

Choose the narrowest runtime for each node:

| Runtime ID | Execution Model | When to Pick It |
|---|---|---|
| `runtime.wasi` | Built-in Wasmtime 29 sandbox (~27 µs, zero host deps) | Third-party/Marketplace packages, pure transforms, connectors needing strict isolation |
| `runtime.nodejs` | Persistent Node.js worker (`.ts`/`.mjs`/`.js`, 1 shared PID) | App business logic & starter modular blocks using Node ecosystem |
| `runtime.bun` | Persistent Bun worker (`.ts`, 1 shared PID) | TypeScript nodes without a build step |
| `runtime.python3` | Persistent Python 3 worker (`.py`, 1 shared PID) | AI/ML, scoring, analytics, data pipelines |
| `runtime.go`, `runtime.rust`, `runtime.java`, `runtime.kotlin`, `runtime.csharp`, `runtime.php`, `runtime.ruby`, `runtime.elixir`, `runtime.swift`, `runtime.dart` | Persistent local worker (handler next to its contract; compiled languages build into `.blok/build/<lang>/`), or a remote gRPC sidecar (`blok.runtime.v1`) | Any language-specific node; contract per language in `docs/architecture/adr-0019-polyglot-local-workers.md` |

Initialize or add runtimes:

```bash
blokctl init <project-name> --runtimes runtime.wasi,runtime.nodejs,runtime.bun,runtime.python3  # Creates ./<project-name>; omit the name to initialize the current directory
# Or add later (fails closed with OS install commands if missing/outdated):
blokctl runtime add python3
# Or connect any of the 10 gRPC sidecar runtimes (auto-discovers nodes via ListNodes + Health):
blokctl runtime add go --endpoint http://127.0.0.1:9001
```

---

## Step 3 — Author Custom Nodes (Best Practices)

**Does it already exist? (reuse ladder, before any `blokctl new node`)** Stop at the first rung that fits: (1) a built-in node: `db/query@1` / `db/write@1` for SQL on the project database (`queries/<name>.sql`), `http/request@1` for an HTTP call, `queue/enqueue@1` for a job, `render/template@1` for HTML/text, `data/map@1` to reshape data, `run/signal@1` to wake a run (`blokctl doctor --reuse` prints the full list); (2) an official block (`blokctl blocks list`, `blokctl add block @blok/<name>`); (3) a tested catalog node or connector (`blokctl node search <words>`, `blokctl catalog search <words>`); (4) a node this project already has (look in `nodes/` before adding a twin). Only then write a node, one operation per node, and answer in its contract: `"reuse": { "checked": ["db/query@1", "node search: stripe"], "why": "why none fits" }` (`blokctl new node` writes it empty). `blokctl doctor --reuse` fails while a custom node looks like a built-in, a block or a catalog connector, duplicates another node, packs several operations behind an `op` input, or has no `why`; run it after every node you add (`--json` for tools).

**A workflow that comes from n8n:** `blokctl import n8n <file.json>` brings a workflow exported from n8n: its triggers, steps, expressions and services as workflows, handlers and catalog nodes, with a report in `import-n8n/` of what is missing and the connections to create. Then work through **Missing** and **To review** there (docs/guides/import-n8n.md).

Always scaffold first so the contract, handler, and `.blok/project-workflow.schema.json` stay in sync:

```bash
blokctl new node <domain>/<name>@1 --runtime nodejs   # creates .contract.json + .mjs + .test.json
blokctl new node <domain>/<name>@1 --runtime bun      # creates .contract.json + .ts
blokctl new node <domain>/<name>@1 --runtime python3  # creates .contract.json + .py
blokctl new node <domain>/<name>@1 --runtime go       # also rust, java, kotlin, csharp, php, ruby, elixir, swift, dart (local workers)
```

### Canonical Version-First Node Folder Layout

Every node lives in its own dedicated folder under `nodes/v<major>/`, co-locating its `.contract.json`, handler, and any node-specific helper files:

- **≤ 20 nodes in project:** `nodes/v1/<node-name>/<node-name>.contract.json` + `<node-name>.<ext>`
- **> 20 nodes in project (or official domain blocks):** `nodes/v1/<group>/<node-name>/<node-name>.contract.json` + `<node-name>.<ext>`

`blokctl new node` automatically switches from flat `nodes/v1/<name>/` to grouped `nodes/v1/<group>/<name>/` once the project has more than 20 nodes.

### Every Node Carries Its Tests (`<name>.test.json`)

`blokctl new node` writes `<name>.test.json` beside the contract. Keep it, and add a case for each declared error and each effect:

```json
{
  "node": "shop/pay@1",
  "connections": { "psp": { "key": "sk_test_1" } },
  "setup": [{ "sql": "INSERT INTO orders (id, total) VALUES (?, ?)", "params": ["o1", 10] }],
  "cases": [
    { "name": "pays", "input": { "orderId": "o1" },
      "expect": { "output": { "ok": true },
                  "sql": [{ "sql": "SELECT paid FROM orders WHERE id = ?", "params": ["o1"], "rows": [{ "paid": 1 }] }] } },
    { "name": "refuses an unknown order", "input": { "orderId": "zz" }, "expect": { "error": "order_not_found" } }
  ]
}
```

`blokctl test [<node id or path>...] [--json]` calls each node directly in its own language's worker, on a fresh SQLite database with the project's migrations applied and then `setup`, with only the connections the file declares (never `.blok/connections.secret.json`). `"output"` and rows match as a subset. A case may add its own `"connections"` and `"setup"`. The command fails when a case fails and lists nodes without a test; run it after every node edit. A node that moves money or changes state also declares `"properties"` in its contract (ADR 0040): `[{ "name", "holds": "sum(output.postings[*].amount) == input.grossCents", "when"?: "input.fee >= 0", "errors"?: "forbidden" }]`, a small closed expression language over `input` and `output` (paths with `[*]`, integer arithmetic, `== != < <= > >=`, `! && || =>`, `sum len min max abs contains`, `all/any/count(list, <predicate over it>)`); `blokctl test --properties [--seed N] [--cases N]` calls the real handler in its own worker on inputs generated from the `input` schema (200 by default, seed 1; a `"generate"` schema in the test file narrows them, and a property must hold on outputs, not only on declared errors), shrinks a breaking input to the smallest one and prints it (`counterexample` in `--json`), and lists the nodes that change state with no property; an undeclared error or `invalid_output` breaks every property, `blokctl check` refuses a property that does not parse. A node whose bug costs the most can also carry a proof (ADR 0043): `"proof": { "prover": "lean", "spec": "proofs/<Name>.lean", "theorems": ["<Ns>.<theorem>"] }` with a Lean 4 model of the handler in its `proofs/` folder; `blokctl prove` accepts it only with no `sorry`, no axiom of its own and its properties holding, writes the receipt to `blok.lock`, and refuses a changed spec until `--update`; never weaken a theorem or a property to make it pass.

**Workflow verification (ADR 0041):** `blokctl check` also walks every path of each workflow and warns (`Verify:`) on a step with an outside effect followed by a step that can end the run when the effect has no `undo` (`no-undo`), a money workflow (effect `payment`/`money`) without idempotency and `rateLimit` (`money-guard`), a `wait` for an event with no `timeout` (`wait-forever`), a `stream` trigger with no `maxAttempts` (`blocked-stream`: a record that always fails holds the ones after it), and entries after an unconditional `fail` (`unreachable`); declare a read-only outside call as `http.read`/`network.read`, give effects an `undo` or move them after the steps that can fail, accept a rule on purpose with blok.json `"verifyAllow": { "<workflow id>": ["no-undo"] }`, and `"verify": "strict"` makes the findings errors.

### Contract Rules (`nodes/v1/[<group>/]<name>/<name>.contract.json`)

```json
{
  "id": "orders/create@1",
  "description": "Validates and persists a customer order.",
  "input": {
    "type": "object",
    "properties": {
      "customerId": { "type": "string" },
      "amountCents": { "type": "integer", "minimum": 1 }
    },
    "required": ["customerId", "amountCents"]
  },
  "output": {
    "type": "object",
    "properties": {
      "orderId": { "type": "string" },
      "status": { "type": "string" }
    },
    "required": ["orderId", "status"],
    "additionalProperties": false
  },
  "errors": ["insufficient_stock", "invalid_amount"],
  "effects": ["db"],
  "idempotent": false,
  "retries": 0,
  "connections": {
    "payments": { "provider": "stripe", "optional": false }
  }
}
```

**Mandatory Node Guardrails:**
1. **Closed output schema:** ALWAYS set `"additionalProperties": false` on `output` so `blokctl check` catches typos in downstream workflows statically.
2. **Explicit business errors:** Declare every expected domain error in `"errors": [...]`. A node with a connection uses the common codes (`invalid_input`, `unauthorized`, `forbidden`, `not_found`, `conflict`, `provider_rejected`, `quota_exceeded`, `rate_limited` and `upstream_unavailable` both retryable, `timeout`, `maybe_sent` (sent, but nobody can confirm it: never retryable), `invalid_signature`) or `<provider>_*` ones (ADR 0045), and says `"implements": "<family>/<verb>@1"` when it provides a family interface; a step may name the interface and blok.json `"providers"` picks the node. Inside JS/TS throw `Object.assign(new Error("..."), { code: "insufficient_stock" })`; inside Python raise a custom exception with `err.code = "insufficient_stock"`. Undeclared errors become `500 unexpected`. A worker that dies fails its requests with the retryable `worker_lost` (503); a durable run retries the step, and `ctx.attempt` says which try it is, and `ctx.stepStarts` how many times this step has started in its run (send an effect whose receiver takes no idempotency key only when it is 1; the retryable errors that mean the call never acted, like a 429 on its only write, go in `"nothingDone"`, and a start that ended with one is not counted).
3. **Explicit effects:** Declare `"effects"` truthfully (`"db"`, `"network"`, `"email"`, `"filesystem"`). Never mark a side-effecting node as pure. `"db"` gives the handler `ctx.sql(text, params)` (`"db.read"` gives it read-only: writes fail, and a run of read-only nodes needs no journal) (Python: `ctx["sql"](text, params)`; Ruby, PHP, Elixir, Go, Rust, Swift, Java, Kotlin, C# and Dart: see the ADR 0020 table; an array of `{ sql, params }` is one transaction; an uncaught failure is an unexpected 500) on the project database (`serve --db` / `DATABASE_URL`, `.blok/dev.sqlite` in dev); never open a database driver or a SQLite file in a handler (ADR 0020).
   - A step that works long hears that its run was stopped, or that nobody waits for it: JS/TS `ctx.signal` (an `AbortSignal`) · Python `ctx["stopped"]()` · Ruby `ctx["stopped"].call` · PHP `$ctx['stopped']()` · Go `blok.Context(ctx)` · C# `Blok.Stopping` · Java/Kotlin `Blok.stopped(ctx)` · Elixir `Blok.stopped?(ctx)` · Rust `stopped()` · Swift `stopped(ctx)` · Dart `await stopped(ctx)`. Look between two parts of the work and return what was done: the step's `undo` gets it (docs/guides/stopping-runs.md).
4. **S10 Managed Connections (ZERO `process.env` / `os.environ`):** Declare external credentials under `"connections"` and configure them with:
   ```bash
   blokctl connection add stripe --name prod-stripe --field apiKey=sk_...
   ```
   Read them via `ctx.connections.payments.apiKey` (JS/TS) or `ctx["connections"]["payments"]["apiKey"]` (Python).
5. **Single purpose & JSON-only I/O:** Keep each node focused on one responsibility; return plain JSON-serializable objects matching `output`.
6. **Logging:** `console.log` / `print` / `puts` / `fmt.Println` / `println!` go to `stderr`: protocol frames start with `\x1e`, so user output can never corrupt the NDJSON channel.
7. **Isolated node folder:** A node's code imports only files in its own folder and what its contract declares in `"uses": { "modules": ["orders/lib@1"], "packages": { "zod": "^3.23.0" } }`. Code shared by several nodes is a module: a folder under `nodes/` or `lib/` with a `module.json` (`{ "id": "orders/lib@1", "uses": {..} }`), listed by id in `uses.modules`. `blokctl check` warns about any other import that leaves the folder (`../../lib`, a path alias, `sys.path`); `"isolation": "strict"` in `blok.json` makes it an error. Copy a node into another project with exactly the modules and packages it lists.

**Write a new node in TypeScript** (`<node-name>.ts`), typed from its contract with `Handler<"<domain>/<name>@1">` from `.blok/node.d.ts`. It needs no build step: on `runtime.nodejs`, Node.js 22.18 or newer strips the types (rename the `.mjs` that `blokctl new node` writes; `--runtime bun` already writes `.ts`). Stripping checks nothing, so run `tsc --noEmit` over `nodes/` in CI with `"strict"`, `"erasableSyntaxOnly"` and `"allowImportingTsExtensions"` (no `enum`, `namespace` or parameter properties). Keep a tested `.mjs` node as it is and convert it when you change it in depth. Pick another language when the work asks for it: Python for ML and data, Rust for heavy computing, WASI for isolation.

### Handler Templates

**Node.js ESM (`nodes/v1/create/create.mjs` or `nodes/v1/orders/create/create.mjs`):**
```js
export default async function execute(input, ctx) {
  if (input.amountCents <= 0) {
    const err = new Error("Amount must be positive.");
    err.code = "invalid_amount";
    throw err;
  }
  const _apiKey = ctx.connections?.payments?.apiKey;
  return { orderId: `ord_${Date.now()}`, status: "created" };
}
```

**Bun TypeScript (`nodes/v1/create/create.ts` or `nodes/v1/orders/create/create.ts`):**
```ts
export default async function execute(
  input: { customerId: string; amountCents: number },
  ctx: { connections?: Record<string, Record<string, string>> },
): Promise<{ orderId: string; status: string }> {
  return { orderId: `ord_${input.customerId}_${Date.now()}`, status: "created" };
}
```

**Python 3 (`nodes/v1/score/score.py` or `nodes/v1/analytics/score/score.py`):**
```python
class BlokNodeError(Exception):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code

def execute(input, ctx):
    if input.get("amountCents", 0) < 0:
        raise BlokNodeError("invalid_amount", "Negative amount is not allowed")
    return {"score": 95, "tier": "high"}
```

---

## Step 4 — Compose Declarative Workflows (`workflows/v1/[<group>/]<name>/<name>.json`)

JSON workflows follow the **same** version-first folder convention as nodes, with collision-free canonical IDs derived from their nested path:

- **≤ 20 workflows:** `workflows/v1/<name>/<name>.json` (`"$schema": "../../../.blok/project-workflow.schema.json"`, ID `workflows/<name>@1`)
- **> 20 workflows (grouped by domain):** `workflows/v1/<group>/<name>/<name>.json` (`"$schema": "../../../../.blok/project-workflow.schema.json"`, ID `workflows/<group>/<name>@1`)

Scaffold a workflow with:

```bash
blokctl new workflow create-order --method POST --path /orders --node orders/create@1
# Or grouped by domain:
blokctl new workflow orders/create --method POST --path /orders --node orders/create@1
```

### Canonical Workflow Example (Auth + Multi-Runtime + S10 + Error Mapping + Undo)

```json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "CreateOrder",
  "description": "Creates an order, charges via WASI Stripe, and scores in Python.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/orders",
      "status": 201,
      "auth": { "mode": "required" },
      "errors": {
        "insufficient_stock": 409,
        "invalid_amount": 400
      }
    }
  },
  "steps": [
    {
      "name": "order",
      "node": "orders/create@1",
      "connect": { "payments": "prod-stripe" },
      "inputs": {
        "customerId": "${auth.subject}",
        "amountCents": "${request.body.amountCents}"
      }
    },
    {
      "name": "charge",
      "node": "stripe/charge@1",
      "inputs": { "amount": "${request.body.amountCents}" }
    },
    {
      "name": "risk",
      "node": "analytics/score@1",
      "inputs": { "amountCents": "${request.body.amountCents}" }
    }
  ],
  "result": {
    "orderId": "${order.orderId}",
    "chargeId": "${charge.chargeId}",
    "riskTier": "${risk.tier}"
  }
}
```

### Workflow Rules (Enforced Statically by `blokctl check`)

1. **Schema binding:** Always keep `"$schema": "../.blok/project-workflow.schema.json"`.
2. **Interpolation syntax:** Use `${request.body.*}`, `${request.params.*}`, `${request.query.*}`, `${request.headers.*}`, `${request.ip}` (http routes: the caller's address, the peer or the last `X-Forwarded-For` entry a private-network proxy added), `${request.rawBody}` (http routes: the body's exact bytes as text, for a webhook signature check; not UTF-8 gets 400), `${auth.subject}`, `${auth.tenantId}`, `${<stepName>.<field>}`; a name with other characters goes in brackets and quotes (`${request.query['page[size]']}`); a step every branch of a `conditions` block with an `else` makes under one name is read after the block, a field only one of them gives as nullable. `"result": { "$http": { "status": 204 } }` answers no body and `{ "$http": { "rawText": "..", "headers": { "Content-Type": "text/plain" } } }` a text (`rawBase64`: bytes). Never use legacy `"js/ctx..."` or `${ctx...}` strings. An `http` trigger's `"lines": { "run": "workflows/batches/items@1", "batch": 100, "maxLineBytes": 1048576 }` reads an NDJSON body of any length while it arrives: `run` gets `${request.body.lines}` (`[{ index, value }]`, or `{ index, value: null, error: "line_too_large", bytes, head }`), one batch after the other, and must take a line twice without harm; the route's own workflow runs once the body came whole, with `${request.body}` = `{ lines, tooLarge, batches, totals }`. `${request.path}` is the path the request asked for, without its query (a route with `aliases` or a wildcard: a path may end in `/*name`, the rest of the address as `${request.params.name}`), and `${request.rawQuery}` the query exactly as it was written (its order, encoding and repeated names), for a provider that signs the address it calls. `${request.rawBase64}` is the exact bytes of a body that is not text (one sent in gzip arrives expanded), and `"maxBodyBytes"` a route's own limit (413; docs/guides/streaming.md). `"requireBody": true` refuses a request with no body or a JSON `null` (422; `errorBody.codes` calls it `body_required`), which a `body` schema with no `required` field takes as `{}`. `"fromAnySite": true` takes a write a page of another site sent, with whatever cookies came along (a SAML provider's answer; else 403 `cross_origin_request`), and hides from the run all a browser sends by itself (`request.cookies` is empty): the workflow checks what came, tied to a sign-in it started, and it goes with no `auth` (docs/guides/auth.md). A route answers bytes with `"$http": { "status", "headers", "rawBase64" }`. `"frames": { "run": "workflows/chats/take@1", "prefix": { "skip"?: 1, "bytes": 4 }, "contentTypes": ["application/x-chat"] }` is for a client that keeps one HTTP/2 request open and waits for the answer to each message (s2s, gRPC and Connect framing): `run` gets `${request.body.frame}` (base64, without its length) and `${request.body.index}`, answers `{ "frame"?, "end"? }`, and must take a message twice without harm; other content types run the route's own workflow (docs/guides/two-way-requests.md). An `http` trigger's `"form": { "title", "intro"?, "submit"?, "done"?: ".." | { "title"?, "text"?, "goTo"?: "/thanks/{{id}}" }, "fields"?: ["email", { "name": "topic", "label"?, "help"?, "options"? }], "captcha"?: { "provider": "turnstile"|"hcaptcha", "siteKey" }, "lang"?: "pt-BR", "color"?, "logo"? }` beside its `body` serves, on GET at the same path, a page that asks for the body (texts, numbers, dates, choices, boxes, files), with no JavaScript: errors come back beside their fields, `auth`, `rateLimit` and `maxBodyBytes` hold, a form sent twice counts once, and JSON clients see no difference (docs/guides/forms.md, ADR 0080); a captcha needs a first step `captcha/verify@1` with `"token": "${request.captcha}"` and a connection holding `secret`; blok.json `"defaults": { "form": { "lang", "color", "logo" } }` is the look of all of them. A form whose questions are only known when it opens names a node, `"form": { "title", "from": "survey/page@1" }`, with no `body`: it gets `{ params, query }`, only reads and returns `{ form, body }`, `{ wait: true }`, `{ goTo }` or `{ said }`. Use it instead of a page for a form that stands alone. An `http` trigger's `"live": { "on": ["run:${request.params.id}"] }` runs its workflow, which only reads (`db.read`, `kv.read`, `db.touch`), again each time a channel speaks (or after `every`, 15 s) and streams what it finds: `"result": { "events": [{ "data", "id"?, "event"? }], "done"?: true, "idleSeconds"? }`, read after `${request.live.cursor}` (the client's `Last-Event-ID`, then the last `id` sent); `on` and `cursor` may also read the output of the route's access rule (`"env:${access.id}"`); `"as": "answer"` holds one ordinary answer back while `"response": { "wait": "${found.rows.0} == null" }` is true, a long poll, whose `"response"` may also set `"status": "${..}"`. Tell the channel with `realtime/publish@1` (`{ channel }`, sent at the commit inside a `transaction` block); `blokctl test` gets the first look (docs/guides/live-routes.md). An `http` trigger's `"stream": { "as": "sse" }` (or `ndjson`) sends the answer while a node still works (docs/guides/streamed-answers.md): the node's contract has `"writes"` (the schema of one piece) and its handler calls `await ctx.write?.({ text })` (Python `ctx["write"]`, `None` when nobody listens; JavaScript, TypeScript and Python) and still returns the whole output; its step has `"stream": { "data": "${chunk.text}", "event": "delta", "if"? }` (`{}` sends the piece as it is), a step that calls a workflow too (`${chunk}` is then the inner event's `data`); the built-in `answer/write@1` (`{ data }`) sends one piece itself; `"result": { "events": [..] }` goes last. An error before the first piece is an ordinary answer, after it an `error` event; a caller that leaves fails the step with `client_closed` (undos run); no `idempotency`, `live`, `lines`, `frames` or `wait` with it. A node test checks the pieces with `"expect": { "written": [..] }`. A `"trigger": { "channel": { "on": ["jobs"], "every"?: "15s", "body"? } }` runs its workflow in the background (`--workers`) a few milliseconds after `realtime/publish@1` tells the channel, instead of a cron every second: one run at a time over every replica, messages gather, the run reads the database and never the message, and `every` finds what a lost message said (docs/guides/channel-triggers.md). A `"trigger": { "runs": { "on"?: ["failed", "stuck", "deadline_missed"], "workflows"?: ["billing/*"] } }` runs its workflow (`--workers`) when a run of another one fails for good, whatever started it: write "tell somebody" once this way, not an `onError` in each step. It reads `${request.body}` = `{ runId, workflow, kind, step, error: { code, message, node }, startedAt, at, attempt, count }`; failures alike gather for a minute into one run with `count`, an error below 500 whose caller waits for it is an answer and not a failure, and an alert that fails starts no other (docs/guides/failed-runs.md, ADR 0075). A `"trigger": { "release": {} }` runs its workflow (`serve --workers`) once for each published version, whatever the number of replicas and without holding `/ready`; the version is the app's files, so a restart, a changed variable or going back runs nothing, and it reads `${request.body}` = `{ version, previous }` (docs/guides/releases.md, ADR 0082). `"cors": { "origins": ["*"], "expose"?: ["x-total"] }` on an `http` trigger, or blok.json `"defaults": { "cors": [{ "prefix": "/api/", "origins": [..] }] }`, lets pages of other sites call with a token, never a cookie: never write an `OPTIONS` route. `db/touch@1` is `db/write@1` for a write that may be lost or repeated (a sweep every second, a mark): no journal. An app that keeps another server's API chooses the shape of the errors BLOK writes (a step's, the body schema's, auth's, the rate limit's) by route prefix, blok.json `"defaults": { "errorBody": [{ "prefix": "/api/", "body": { "error": "${message}" }, "codes": { "invalid_request": { "status": 400 } } }] }`, and one `http` trigger's `"errorBody"` says only what differs there (`{ "codes": { "invalid_request": { "status": 422 } } }`); `codes` also takes `invalid_json` (a body that is not JSON) and the code of the error an `auth.verify` node refused the credential with, whose message `${message}` then is; templates read `${code}`, `${message}`, `${status}`, `${details}` (the error's own data), `${fields}`, `${problems}` (the same as a list), `${path}`, `${timestamp}`, `${retryAfter}`, `${limit}`, `${remaining}` and `${reset}`, and `"contentType": "application/problem+json"` (whole, or in one of `codes`) names the type of the body (with a type that is not JSON, a `body` that is a text goes out as it is, unescaped: never `${message}` or `${path}` in HTML), and a code's `status` may be a redirect (303) with the header `location`. An `http` trigger's `"refused": { "run": "workflows/requests/refused@1" }` hands a request BLOK refused before the workflow ran (its body, query, sign-in or signature; never a rate limit) to another workflow, as `${request.body}` = `{ status, code, answer, body }`, with the caller's answer unchanged: an app that keeps every request it was sent needs no open `body` schema.
3. **Auth safety:** Any reference to `${auth.*}` REQUIRES `"auth": { "mode": "required" }` on the trigger — public routes referencing `${auth.*}` fail `blokctl check`. With `"mode": "optional"` an anonymous caller's `${auth}` is null and its fields read as null (`"if": "${auth.subject} == null"`).
4. **S10 connection binding:** If a node declares a required connection handle (`payments`), the step MUST bind it in `"connect": { "payments": "<saved-alias>" }`.
5. **Transactions & side effects:** A `transaction` block is one database transaction (ADR 0027): inside it only nodes whose `effects` are `db` or `db.read`, and no `wait`; `blokctl check` refuses anything else. Use `undo` compensation steps or enqueue async work via `@blok/queue`. Inside a node, `ctx.sql([{ sql, params, expect: { rows: 1 } }])` rolls the whole list back with `sql_expect_failed` when a statement touches another row count.
   - **Money routes:** set `"idempotency": { "required": true }` and `"rateLimit": { "limit": 10, "per": "1m" }` on the `http` trigger (ADR 0028), `"accept": "application/json"` when its body has an optional number (a form is refused with 415, so an amount left empty never counts as not sent), and pass `ctx.stepKey` (`<runId>:<step path>`, stable across retries and replays) to the provider as the idempotency key of each charge. Add sensitive key names to blok.json `"redact"` (ADR 0030).
   - **Who may use a route, written once:** `"access": "<rule>"` in a trigger's `auth` (http or mcp) is who may use the route, by a name of blok.json `"access": { "project": { "node": "teams/access@1", "inputs": { "userId": "${auth.subject}", "projectId": "${request.params.project_id}" } }, "own": { "open": "Reads only the caller's own rows." } }` (ADR 0060): the rule's node runs as the workflow's first step, may only read, and fails when the caller may not go on (or the rule has `"allow": "${access.rows.0.admin} == true"`, else 403 `forbidden`: a query is enough, no node of yours), and its output reads as `${access.<field>}`; never repeat that step in each workflow. Once blok.json has a rule, a route or tool that names none does not load (`check`, `dev` and `serve` refuse it), and one that needs no check names an `open` rule, whose text says why.
   - **Callers with an API key:** `"verify": "keys/verify@1"` in a trigger's `auth` (http or mcp) checks the app's own API keys before the run: the node gets `{ credential }` (the Bearer token the host's sign-in does not know), may only read, and returns `{ subject, tenantId?, roles?, scopes? }`, which is `${auth}` and what `rateLimit` and `idempotency` count by; an error it declares answers 401 with no run; one that reads a secret binds it, `"verify": { "node": "keys/verify@1", "connect": { "key": "signing" } }` (`"headers": ["x-project"]` there gives it those request headers too, as `{ credential, headers }`, when the key alone does not say who calls; `"ip": true` gives it the caller's address, as `{ credential, ip }`, for a key that works from some addresses only; `errorBody.codes` gives one of its errors another status than 401). A key that comes in a header of its own (`x-api-key`) takes `"header": "x-api-key"` beside `"verify"` (`"authorization"` gives the node the whole of it, for a scheme that is not Bearer): a request that carries it signs in by it alone, one without it as usual, and no run, log or Studio page shows its value. `"shared": true` in `rateLimit` counts over every replica in the project database; blok.json `"budgets": { "<connection>": { "limit": 25000, "per": "12h" } }` caps the calls all replicas make with a connection, each try counted, and one over it fails with the retryable `rate_limited` without being sent. What AI models use is added up by run, workflow and day (`GET /__blok/api/v1/ai/usage`; a node counts when its input names a `model` and its output has a `usage`), and blok.json `"ai": { "prices": { "small-*": [{ "since": "2026-12-01", "input": 1, "output": 10 }] }, "limits": { "support": { "workflows": ["support/*"], "perMonth": 50 } } }` (money for a million tokens; a new price is a new line) stops the next call of a spent month with `budget_exceeded`, not retried, or `ai_price_missing` for a model without a price; `ai/cost@1` gives an answer's cost for a sum of your own (docs/guides/ai-costs.md, ADR 0077); after a change to an AI step's model or text run `blokctl eval <workflow>`: its `<wf>.eval.json` (`metrics`, `cases` or `csv`, `stubs` for nodes that send) scores the answers against the last round in `evals/`; it spends money, so a person agrees to the cost first (docs/guides/evaluating-ai.md, ADR 0081). One limit for many routes is blok.json `"rateLimits": { "api": { "paths": ["/api/*"], "except"?: ["/api/time"], "limit": 750, "refill"?: 250, "per": "10s", "headers"?: "x-ratelimit", "shared"?: true } }` (ADR 0070, docs/guides/request-limits.md), never a `rateLimit` copied into each route: a caller spends one allowance over all of them, unknown paths and refused keys count too, each counted answer carries `x-ratelimit-limit|remaining|reset`, the closest `paths` wins and a route's own `rateLimit` replaces it; an `auth.verify` node may add `"rateLimit": { "key"?, "name"? }` beside `subject` (keys that share an allowance, or another limit).
   - **Agent tools:** an agent tool (`"trigger": { "mcp": { "description": "..", "auth": { "mode": "optional" }, "rateLimit": { "limit": 60, "per": "1m" } } }`, served on `POST /mcp`, or, with `"server": "admin"`, only on that server of blok.json `"mcp": { "servers": { "admin": { "path": "/admin/mcp", "auth": {..} } } }`, whose tools no other server lists) reads `${request.body.*}` and `${request.headers.*}` (an API key the app resolves itself), never `query` or `params`, and a tool that moves money sets `"idempotent": true` (the same caller with the same arguments gets the same run; a run that waits or retries answers `{"status", "runId"}`, not an error).
   - **An AI agent:** `blokctl add block @blok/agent --db <provider>`; its step `workflows/agents/answer@1` takes your workflows as `tools`, each `"use": "free"|"ask"|"never"` (docs/guides/agents.md).
   - **A step per item:** With `each` a step runs per item; add `"until": "${look.done} == true"` (the item's own output under the step's name, where its `inputs` read the item before's, null for the first) and the items run one at a time, none after the one for which it holds. A workflow without a trigger declares what it takes in a top-level `"input"` JSON schema, checked where it is called, and `workflow/describe@1` (`{ ids }`) answers each one's title, description and input.
   - **Tags:** `"tags": { "order": "${request.body.order}" }` says what a workflow's runs are about (up to 8; `request`, `auth` and `env`, kept at the start, or a step or a wait, `"${invoice.id}"`, kept once that ended; stored in clear and shown to people, never one that reads a redacted name); `GET /__blok/api/v1/runs?tag=order:1042` finds them, also by state, time and person (docs/guides/finding-runs.md).
   - **Workflow as a step:** A step whose `node` is a workflow id (`{ "name": "pay", "node": "workflows/billing/charge@1", "inputs": {..} }`) runs that workflow inside the run (ADR 0035): `inputs` become its `request.body` (and the route's caller as `request.ip`), its `result` is the step's output, its steps are keyed `pay:<step>` so a resume skips what it finished, its undos run with the caller's only when the run fails for good, and its spans nest under the call. Write a repeated flow once as a workflow (no trigger keeps it internal) instead of copying its steps. A step's `"onError"` entries run once it failed for good, before the run fails with the same error (they do not save the run; `"catch": { "as": "refused", "codes": ["provider_rejected"] }` does: the run goes on, `${refused.code}` and the fields below read under `"if": "${refused} != null"` and the step's own output under `"${refused} == null"`, never in a `transaction` block; on a step with `each`, `"items": true` in it takes each failed item alone and tries the others: null in its place of the output, and `${refused}` is the list of errors, each with its `index`), and read `${error.code}`, `${error.message}`, `${error.node}`, `${error.retryAfterMs}` and `${error.details}` (null when the error has none; `http/request@1` gives `{ status, body }`, a handler what it put in `err.details` (each language's form in ADR 0019), an object of up to 64 KiB, never a secret). When each customer has a secret of their own in a row (their Slack, their Stripe), the step fills the node's connection with `"sealed": { "slack": { "value": "${team.rows.0.token}", "key": "token-key", "field": "botToken", "aad": "${team.rows.0.id}" } }`: `value` is a `crypto/encrypt@1` text, `key` the connection that encrypted it, and the host opens it at the call; never open it with a `crypto/decrypt@1` step or pass a token as an input, which the journal keeps (docs/guides/customer-connections.md).
6. **Webhooks & Signatures:** For inbound provider webhooks, configure `"signature"` (`stripe`, `github`, `slack`, `hmac`) on the HTTP trigger; never verify signatures manually inside business nodes.
7. **Durable Waits & Scheduling:** Use `wait` steps for durable pauses (persisted in SQLite/PostgreSQL and resumed via `POST /__blok/runs/:id/replay` or wakeup pollers) and `cron` / `queue` triggers for background work.

---

## Step 5 — Mandatory Verification Loop

Never finish a change without running these commands and confirming exit code `0`:

```bash
blokctl check              # Static contract, reference, auth, connection, and transaction check
blokctl doctor             # Verifies host runtimes, blok.lock SRI integrity, and all workflows
blokctl upgrade --check    # Newer BLOK release? What it changes here; `blokctl upgrade` applies it (binary, blocks, connectors, AGENTS.md/CLAUDE.md, deploy files; edits kept)
blokctl doctor --reuse     # Reuse lint: fails while a custom node duplicates a built-in, block or catalog node, or has no "reuse"."why"
blokctl doctor --workflows # Workflow lint: a workflow copied for one more route (use trigger "aliases"), a name that is not its path, no description, a write with no "body" schema
blokctl openapi            # Confirms OpenAPI 3.1 contract matches expected routes & errors
blokctl run <id> --input '{}'   # Fast direct execution test of a node or workflow (`--connect handle=name` picks a node's connection)
blokctl studio              # Opens the project's Studio in the browser, on the running dev or one it starts; a person changes, tries and tests workflows there, and it saves the same JSON files you edit: read a file again before you change it
blokctl studio keys add --name Ana --can see,operate --db postgres://..  # A key for the Studio of a server (`serve --studio`), shown once; `see`, `seeValues`, `operate`, `edit`, and `seeTables` (the rows of the app's tables, only when named); `keys ls|rm <id>` (a cancelled one stops at once); every action is recorded, GET /__blok/api/v1/audit
blokctl studio serve --db postgres://.. [--app https://app.example.com] [--port 4000] [--host 0.0.0.0]  # The Studio of a deployed app in a process of its own, from the app's image: the app keeps no Studio route; actions wait in the database for `serve --workers`, once each (docs/guides/studio.md)
blokctl studio serve --tickets https://<panel> [--host 0.0.0.0]  # One Studio for every project of a panel (BLOK Cloud), each at /<project id>/ inside it, opened by one-time tickets and `BLOK_STUDIO_TICKETS_SECRET`; no project folder, never edits, reads each project's last release from its own database (docs/guides/studio.md)
blokctl dev --port 3000    # Live server: HTTP + OpenAPI (/openapi.json) + MCP (/mcp) + Studio (/__blok) + SQLite (.blok/dev.sqlite)
```

In `blokctl dev`, test authenticated routes with `Authorization: Bearer dev:<subject>` (requests without a bearer token fail closed with `401`). Inspect live runs and metrics at `GET /__blok/runs` and `GET /__blok/metrics`.

`blokctl dev` reloads edits without a restart: a handler edit restarts only that language's workers (rebuilt first for compiled languages, syntax-checked for interpreted ones), and a contract or workflow edit swaps the engine. A compile or `blokctl check` error is printed and the previous version keeps serving.

---

## Step 6 — Serverless Scale-to-Zero Production Deployment

When deploying to production or serverless platforms:

1. Generate a minimal `Dockerfile` tailored strictly to the runtimes enabled in `blok.json` plus scale-to-zero manifests:
   ```bash
   blokctl deploy init --target keda         # Kubernetes/EKS + KEDA HTTPScaledObject (min: 0) + Queue ScaledObject
   blokctl deploy init --target cloudrun     # Google Cloud Run (minScale: 0)
   blokctl deploy init --target fly          # Fly.io (auto_stop_machines = "stop", min_machines_running = 0)
   blokctl deploy init --target aws-lambda   # AWS Lambda + Lambda Web Adapter + SAM template
   blokctl deploy init --target azure        # Azure Container Apps: ARM JSON body for `az rest --method put`
   blokctl deploy init --target compose      # Docker Compose with Postgres on one machine (`systemd`: a unit, no container)
   blokctl deploy init --target keda --studio --domain shop.example.com  # Also Studio beside the app, off or asleep until wanted (not on aws-lambda)
   ```
   The image is multi-stage: each compiled polyglot language enabled in `blok.json` (`go`, `rust`, `swift`, `java`, `kotlin`, `csharp`, `dart`) gets a build stage with its toolchain that runs `blokctl build --lang <lang>`; the final `debian:trixie-slim` stage copies only the built workers and installs only their run-time (JRE for Java/Kotlin, the .NET runtime, Ruby, PHP CLI, Elixir, the Swift libraries; nothing for Go/Rust/Dart). Toolchain images are `ARG`s (`GO_IMAGE`, `JDK_IMAGE`, `DOTNET_VERSION`, ...) overridable with `docker build --build-arg`. A runtime reached over gRPC (`endpoint`/`port` in `blok.json`) gets nothing in the image.
2. Run in production using `blokctl serve` (never `blokctl dev`):
   - Starts every polyglot worker before accepting traffic and refuses to boot, naming the language, if one cannot run (a worker missing from `.blok/build/` or a run-time missing from the image); the compilers are not needed once `blokctl build` has run.
   - Reads `PORT` (default `8080`), `DATABASE_URL` (PostgreSQL or SQLite), `BLOK_JWT_SECRET` (HS256 JWT bearer verification; fails closed on boot if any route requires auth and no secret is provided; also bound as the `jwt` connection, so the `@blok/auth` login signs tokens with it unless the project binds its own), and `BLOK_CONNECTIONS_JSON` / `BLOK_CONN_<ALIAS>__<FIELD>` for production S10 secrets (`BLOK_CONN_ADMIN__API_KEY` fills `admin.apiKey`: the alias matches in any case with `_` for `-`, an all-upper-case field reads in camelCase, and it joins the fields the connections file holds; `blokctl doctor` warns about a variable no workflow binds).
   - Pass `--workers` to enable the cooperative background loop for durable `wait` wakeups and `DispatchStore` queue workers.
   - Rejects `Bearer dev:*` tokens, disables Studio by default (enable only with `--studio`), and drains in-flight requests cleanly on `SIGTERM` / `SIGINT`.
   - Survives being frozen and restored by its host (gVisor, a microVM, the cgroup freezer; ADR 0057): it opens new connections, reads nothing cached before the freeze and renews the leases of what it was running before it claims anything; with `BLOK_FREEZE_TOKEN` set the host asks first with `POST /__blok/freeze` (200 once nothing is under way and every database connection is closed, else 409; on a BLOK Cloud host with gVisor the agent does this for idle apps while `blokctl edge` holds the next request, ADR 0058).

### A project of services (ADR 0038)

When the system is more than one app (an `api` in front, a `payments` service behind it), make the
root `blok.json` list them and give each its own folder, a BLOK app of its own:

```json
{ "name": "shop", "version": "0.1.0",
  "services": { "api": { "path": "services/api", "public": true }, "payments": { "path": "services/payments" } } }
```

- `blokctl check`, `blokctl dev` and `blokctl cloud deploy` at the root take every service. `dev` runs
  each on its own port (`port`, else the next free one) and sets `BLOK_SERVICE_<NAME>_URL` of all of
  them; BLOK Cloud runs one app per service, and only `"public": true` ones get a public URL.
- On BLOK Cloud each app needs a Postgres database. When `blokctl cloud deploy` answers `database_required`, nothing was
  created: show the person the choices it lists (one may cost), then deploy again with the `--database` they chose.
- One service calls another with `http/request@1` by name, never by address:
  `{ "service": "payments", "path": "/charges", "method": "POST", "idempotencyHeader": "Idempotency-Key" }`.
  `blokctl check` refuses a name the project does not declare.
- Every request carries the run's `traceparent`, so the service called is one trace with its caller
  (a child of the caller's run); a handler making its own call sends `ctx.traceparent`.

---

## Step 7 — Opt-In Modular Observability & Live Monitor

Blok 3 projects ship minimal by default (zero Prometheus/Grafana/Loki/Tempo bloat). Install only the observability modules the application needs:

```bash
blokctl obs list                           # Show available opt-in modules
blokctl obs add metrics                    # Opt-in GET /metrics (Prometheus counters & p95 latency histograms)
blokctl obs add logging                    # Structured NDJSON logs to stderr (Grafana Loki / CloudWatch ready)
blokctl obs add tracing                    # Non-blocking OTLP/HTTP span export (/v1/traces -> Tempo / Jaeger)
blokctl obs add alerting                   # Prometheus alert rules (observability/alerts/blok-alerts.yml)
blokctl obs add dashboards                 # Pre-provisioned Grafana overview dashboard
blokctl obs add stack --tier lite|full     # Docker Compose stack (lite: Prometheus+Grafana | full: +Loki+Tempo+Alerts)
blokctl obs status                         # Inspect enabled modules & endpoints
blokctl obs remove <module>                # Cleanly remove a module
blokctl monitor --host http://127.0.0.1:3000 [--token <jwt>] [--once]
blokctl mcp [--app <url>] [--allow-code]   # MCP server for an agent without a terminal: drafts, tests, proposes; a person runs `blokctl mcp drafts|diff|apply|pr|discard`
```
