<div align="center">
  <img src="docs/assets/logo/dark.svg" alt="BLOK" height="80">

  <h3>BLOK 3</h3>

  <p>Backend workflows you can read, nodes in any of 13 languages, durable runs, one Rust binary.</p>

  <a href="https://github.com/well-prado/blok/releases"><img src="https://img.shields.io/github/v/release/well-prado/blok?include_prereleases&label=release" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/well-prado/blok" alt="License"></a>
  <a href="https://discord.gg/uFs9bYwfM9"><img src="https://img.shields.io/discord/1317176082268426240?label=discord" alt="Discord"></a>
</div>

> **Beta.** BLOK 3 is in beta (`3.0.0-beta.50`). Until 1.0, contracts, workflows and commands may still change.

## About BLOK

BLOK is a backend framework for teams that want to see what their application does. Every route is a **workflow**, a short list of steps you can read top to bottom, and every step runs a **node**, a small function with a contract that says what goes in, what comes out, which errors it raises and what it touches. BLOK checks the whole application against those contracts before anything runs, then serves it from one Rust binary.

You write the workflows in JSON, TypeScript or Rust, and the nodes in the language that suits the job:

- **Nodes in [13 languages](docs/architecture/adr-0019-polyglot-local-workers.md)**: Node.js, Bun, Python, Ruby, PHP, Elixir, Go, Rust, Swift, Java, Kotlin, C# and Dart. Each language runs on a few persistent workers, never a process per step, and [Node.js, Bun, Rust, Go, Java, Kotlin, C# and Elixir workers take many requests at once](docs/architecture/adr-0025-one-worker-many-requests.md).
- **[Workflows as code](docs/architecture/adr-0023-workflows-as-code.md)**: write a workflow as a TypeScript or Rust function and it compiles to the same graph as the JSON file, so the checker, Studio and durable runs see no difference.
- **[The database, from any node](docs/architecture/adr-0020-block-sql-on-host-database.md)**: a node calls `ctx.sql(text, params)` and the server runs it on the project's database, SQLite in development and Postgres in production. No driver, no credentials in your code.
- **[Durable runs](docs/architecture/adr-0022-durable-runs-v2.md)**: a run that changes the world is journaled step by step. It survives a crash, waits for days or for a signal, retries with backoff, and a replay never repeats a step whose effects already happened.
- **Everything on one port**: your routes, an OpenAPI 3.1 document, an MCP server for AI agents, and Studio, a web UI that shows every run with its steps, inputs, outputs, errors and logs.
- **Ready-made blocks**: `@blok/auth`, `billing`, `notifications`, `storage`, `queue`, `mail`, `webhooks` and `teams` are copied into your project as source you own.

Workers keep each node in its own process, so a crash or an endless loop in one node never takes the server down. That isolation costs little: on Laravel Rust's Chirper benchmark with one vCPU, a route that reads one record with two queries costs 0.336 ms of CPU per request, against Laravel Rust's 0.324 ms ([ADR 0024](docs/architecture/adr-0024-one-tree-per-crossing.md), which also tracks the work left on large responses).

## Installation

On macOS and Linux (x64 and arm64), the install script picks the right binary and checks its SHA-256:

```bash
curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh
```

It installs `blokctl` in `~/.local/bin`. Set `BLOK_INSTALL_DIR` to pick another folder, or `BLOK_VERSION=v3.0.0-beta.50` to pin a release. You can also use Homebrew:

```bash
brew install well-prado/tap/blokctl
```

On Windows, in PowerShell, this does the same and adds the folder to your PATH:

```powershell
irm https://raw.githubusercontent.com/well-prado/blok/main/install.ps1 | iex
```

To build from source, run `cargo build --release -p blok-cli --bin blokctl`.

`blokctl` itself needs nothing else. Each language you write nodes in needs its own toolchain on the machine (`node`, `bun`, `python3`, `cargo`, ...), except under `blokctl dev --vm` ([below](#first-run-after-clone)). `blokctl runtime list` shows which ones are ready.

### With Claude Code

The `blok-3` plugin teaches Claude how to build a BLOK app (blueprints, blocks, catalog nodes, closed contracts, `blokctl check`):

```bash
claude plugin marketplace add well-prado/blok
claude plugin install blok-3@blok
```

Then ask Claude for the app, for example: *"Use the blok-3 plugin to create a BLOK app for a bakery's orders, with sign-in, run `blokctl check` and start it with `blokctl dev`."*

The `blok-cloud` plugin lets Claude see your BLOK Cloud projects, deploys, logs and runs, and publish when you ask. You sign in through the browser and choose
what it may do ([its README](plugins/blok-cloud/README.md)): `claude plugin install blok-cloud@blok`.

## Quickstart

Create a project and start the development server. This starter uses Node.js:

```bash
blokctl init my-app --runtimes runtime.nodejs
cd my-app
blokctl dev
```

```text
blok: watching nodes/ and workflows/ for changes (BLOK_DEV_WATCH=0 turns it off)
Blok 3 server (dev) listening on http://127.0.0.1:3000
  Store:   .../my-app/.blok/dev.sqlite
  Studio:  http://127.0.0.1:3000/__blok/studio#key=...
  Health:  http://127.0.0.1:3000/health
  OpenAPI: http://127.0.0.1:3000/openapi.json
  Live:    ws://127.0.0.1:3000/__blok/realtime/ws/:channel (SSE: /__blok/realtime/sse/:channel)
```

The starter already has a route. Call it:

```bash
curl -X POST http://127.0.0.1:3000/hello -H 'content-type: application/json' -d '{"name": "world"}'
# {"greeting":"Hello, world!"}
```

Open the Studio link it prints to see that run, step by step (`blokctl studio` starts the app and opens it for you). Leave the server running: it reloads on its own when you change `nodes/` or `workflows/`.

## First run after clone

A project you clone should run as its author ran it, without installing its runtimes and packages first. `blokctl dev --vm` runs the workers of every language in a small Linux microVM built from the same steps as the production image (a compiled language's worker is built in a VM of its production build image), so a package with a native addon (a password hasher, an image library) gets the Linux build it will have in production, whatever your machine is:

```bash
git clone https://github.com/you/your-app.git
cd your-app
blokctl dev --vm
```

The first run pulls `debian:trixie-slim`, installs the runtimes inside the VM and runs `npm ci --omit=dev` there: 70 s on an Apple Silicon Mac, once. After that, `dev --vm` starts like `dev`, and its first request waits about 0.3 s while the VM boots. The packages go in `.blok/vm/packages/` and are mounted over `node_modules` inside the VM only, so your own `node_modules` stays yours, for your editor and tests. Changing `package.json` or the lockfile installs them again on the next start. A Go, Rust, Swift, Java, Kotlin, C# or Dart project also pulls that language's build image (`golang:1-trixie`, `eclipse-temurin:21-jdk`, ...) once; its worker is built in `.blok/vm/build/`, apart from the native `.blok/build/`.

`--vm` is a preview, on Apple Silicon Macs and Linux. The first `dev --vm` downloads libkrun and the `blok-vm` helper (about 15 MB) from BLOK's `blok-vm-v1` release into `~/.blok/vm/`, checked against a SHA-256 built into `blokctl`. Until that release is published, install libkrun yourself (on macOS, `brew tap slp/krun`, `brew trust --tap slp/krun`, then `brew install slp/krun/libkrun`; on Linux, your distribution's `libkrun` package) and build the `blok-vm` helper beside `blokctl`: `cargo build --release -p blok-cli -p blok-vm` builds both. [ADR 0026](docs/architecture/adr-0026-dev-workers-in-a-microvm.md) has the design and the numbers.

## Your first node and workflow

In another terminal, inside `my-app`, scaffold a node:

```bash
blokctl new node math/add@1 --runtime runtime.nodejs
```

### The node

It writes three files in `nodes/v1/add/`, with a starter that echoes its input. Make them add two numbers. The contract, `add.contract.json`, describes the node. Its output is closed, so the node can never return a field it did not declare:

```json
{
  "id": "math/add@1",
  "description": "Adds two numbers.",
  "input": {
    "type": "object",
    "properties": { "a": { "type": "number" }, "b": { "type": "number" } },
    "required": ["a", "b"]
  },
  "output": {
    "type": "object",
    "properties": { "sum": { "type": "number" } },
    "required": ["sum"],
    "additionalProperties": false
  },
  "effects": [],
  "errors": []
}
```

The handler, `add.mjs`, does the work:

```js
export default async function execute(input) {
  return { sum: input.a + input.b };
}
```

And the test, `add.test.json`, says what must hold. `blokctl test` runs it:

```json
{
  "node": "math/add@1",
  "cases": [{ "name": "adds", "input": { "a": 2, "b": 3 }, "expect": { "output": { "sum": 5 } } }]
}
```

### The workflow

A workflow turns the node into a route. `new workflow` wires it from the node's contract:

```bash
blokctl new workflow add --node math/add@1
```

```json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "add",
  "version": "1.0.0",
  "description": "Adds two numbers.",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/add",
      "status": 200,
      "body": {
        "type": "object",
        "properties": { "a": { "type": "number" }, "b": { "type": "number" } },
        "required": ["a", "b"],
        "additionalProperties": false
      }
    }
  },
  "steps": [
    { "name": "add", "node": "math/add@1", "inputs": { "a": "${request.body.a}", "b": "${request.body.b}" } }
  ]
}
```

Beside `"http"`, `"mcp": { "tool": "add", "description": "Adds two numbers." }` would also offer it to AI agents as a tool at `POST /mcp`.

Check the project and call the route. A request the body schema refuses never reaches your code:

```bash
blokctl check
# Check OK: 2 workflow(s) validated against 2 contract(s). ...

curl -X POST http://127.0.0.1:3000/add -H 'content-type: application/json' -d '{"a": 2, "b": 3}'
# {"sum":5}

curl -X POST http://127.0.0.1:3000/add -H 'content-type: application/json' -d '{"a": "two", "b": 3}'
# 422 {"error":"invalid_request","fields":{"a":"The a field expected number, got string."},"message":"..."}
```

### The same workflow, as code

If you prefer code to JSON, write the workflow in TypeScript. Replace `add.json` with `workflows/v1/add/add.ts`:

```ts
import { workflow, http, math } from "../../../.blok/workflow";

export default workflow({ trigger: http.post("/add") }, async ({ request, step }) => {
  const sum = await step(math.add, { a: request.body.a, b: request.body.b });
  return sum;
});
```

Or in Rust, as `workflows/v1/add/add.rs`:

```rust
use blok::prelude::*;

#[workflow(http = "POST /add")]
async fn add(request: Request<Numbers>) -> Flow<Sum> {
    let sum = step(math::add, Numbers { a: request.body.a, b: request.body.b }).await?;
    Ok(sum)
}
```

Both answer `{"sum":5}` like the JSON file. `blokctl` never runs the body: it compiles it into the same steps, and each step takes the name of the variable that holds its output (`sum`). That is why a workflow holds steps, conditions, loops, waits and a result, and anything else, such as arithmetic, belongs in a node. It also means `blokctl` reads `add.rs` without compiling it, so `Numbers` and `Sum` need no declaration there. For TypeScript, `blokctl` writes `.blok/workflow.d.ts` with a type for every node, so your editor completes `math.add` and its fields. A mistake points at its line:

```text
error [invalid_input]: .../workflows/v1/add/add.rs:5:20: `math::ad` is not a node of this project: node `shop/create-order@1` is written `shop::create_order`, and `@2` `shop::create_order_v2`
```

Keep one file per route: a project with both `add.json` and `add.ts` fails `blokctl check`.

## Nodes in any language

Pick the language per node with `--runtime`. The scaffold writes a starter in that language and enables its runtime in `blok.json`:

```bash
blokctl new node pages/visit@1 --runtime runtime.bun
blokctl new node math/multiply@1 --runtime runtime.rust
```

A node that needs the database declares `"effects": ["db"]` in its contract and calls `ctx.sql`. This Bun node, `nodes/v1/visit/visit.ts`, counts page visits. `$1, $2, …` placeholders work on SQLite and Postgres alike:

```ts
export default async function execute(input: { page: string }, ctx: any) {
  await ctx.sql("CREATE TABLE IF NOT EXISTS visits (page TEXT PRIMARY KEY, n BIGINT NOT NULL)");
  const { rows } = await ctx.sql(
    "INSERT INTO visits (page, n) VALUES ($1, 1) ON CONFLICT (page) DO UPDATE SET n = visits.n + 1 RETURNING n",
    [input.page],
  );
  return { visits: rows[0].n };
}
```

A Rust node may take and return its own types. This is `nodes/v1/multiply/multiply.rs`, built into a persistent worker the first time it runs:

```rust
use serde_json::Value;

#[derive(Deserialize)]
pub struct Numbers { a: f64, b: f64 }

#[derive(Serialize)]
pub struct Product { product: f64 }

pub fn execute(input: Numbers, _ctx: Value) -> Result<Product, NodeError> {
    Ok(Product { product: input.a * input.b })
}
```

Every language's handler signature, error type and `ctx.sql` call is in [AGENTS.md](AGENTS.md), [ADR 0019](docs/architecture/adr-0019-polyglot-local-workers.md) and [ADR 0020](docs/architecture/adr-0020-block-sql-on-host-database.md).

## Running in production

In production, `blokctl serve` runs the same project on Postgres:

```bash
BLOK_JWT_SECRET=... blokctl serve --db postgres://user:pass@host/db --workers
```

`serve` checks JWTs on routes that require auth: HS256 with `BLOK_JWT_SECRET` (rotate with `BLOK_JWT_PREVIOUS_SECRETS`), or RS256/ES256 through `BLOK_JWT_JWKS_URL`; every token must carry `exp`, and `BLOK_JWT_ISSUER`/`BLOK_JWT_AUDIENCE` add checks ([ADR 0030](docs/architecture/adr-0030-jwt-for-a-payment-gateway.md)). It applies the app's `migrations/NNNN_name.sql` (`blokctl migrate new <name>`) at boot, starts every language worker before it takes traffic, answers `/ready` once the database and workers are up, and drains on `SIGTERM`. `--workers` resumes durable runs whose wake-up is due or whose process died, and deletes finished runs after 30 days (`"retention"` in blok.json). On a scale-to-zero platform that sets `BLOK_WAKE_URL` and `BLOK_WAKE_TOKEN` (BLOK Cloud Hibernate does), `serve` posts `{"next_at": "<RFC 3339>" | null}` there with that bearer token whenever the soonest durable run retry, resume or `wait` timeout or queued job changes (checked every 5 s), and once more after the `SIGTERM` drain, so the platform wakes the app in time; a failed hint is logged and retried, never stopping `serve`. Several replicas can share one Postgres. Studio stays off unless you pass `--studio`; then it takes only a token with the scope `blok:studio` (an app's own roles never reach it), and it hides passwords, tokens and card numbers in the runs it shows.

A route that takes money sets `"idempotency": { "required": true }` and `"rateLimit"` on its `http` trigger: a repeated `Idempotency-Key` gets the stored answer instead of a second charge ([ADR 0028](docs/architecture/adr-0028-http-idempotency-and-rate-limits.md)).

To ship it, generate a Dockerfile and the manifests for your platform:

```bash
blokctl deploy init --target cloudrun   # or fly, aws-lambda, keda, azure
```

The Dockerfile builds each compiled language in its own stage and ships only the workers. Observability is opt-in: `blokctl obs add metrics|tracing|logging|alerting|dashboards`. It adds Prometheus `/metrics` per workflow, step and node, including durable runs (waiting, due, orphaned, retrying), `ctx.sql` time and the trace writer. It also adds one OTLP trace per run that keeps the caller's `traceparent`, JSON logs with `trace_id`, `/ready` for load balancers, and Prometheus alerts with a Grafana dashboard ([ADR 0031](docs/architecture/adr-0031-observability-off-the-request-path.md)).

## Commands

| Command | What it does |
|---|---|
| `blokctl init <app>` | Create a project and check the runtimes it needs |
| `blokctl new node` / `new workflow` | Scaffold a node (contract, handler and `<name>.test.json`) or an HTTP workflow |
| `blokctl test` | Run every node's own tests (`<name>.test.json`) in its language's worker, on a fresh database |
| `blokctl check` / `doctor` | Check workflows against contracts; check runtimes and package integrity |
| `blokctl dev` | Development server: routes, OpenAPI, MCP, Studio, SQLite, reload on save; `--vm` runs every language's workers in a microVM |
| `blokctl run <id>` | Run one node or workflow once, without a server |
| `blokctl serve` | Production server: JWT auth, Postgres, durable workers, graceful drain |
| `blokctl runtime list` | Show which language runtimes this machine has |
| `blokctl blocks list` / `add block` | Browse and copy in the official blocks |
| `blokctl install` | Install a sandboxed WASI package, verified by its SRI hash |
| `blokctl build` / `deploy init` | Prebuild compiled-language workers; write deployment files |
| `blokctl obs add` / `monitor` | Add metrics, logging or tracing; watch a running server |

`blokctl <command> --help` lists every option.

## Learning BLOK

- The [documentation](docs/README.md): [getting started](docs/getting-started.md), [concepts](docs/concepts.md), [guides](docs/guides/README.md) whose examples run in CI, the generated [CLI reference](docs/reference/cli.md) and [file references](docs/reference/schemas.md) from the v1 schemas, and the [versioning policy](docs/releases/versioning.md). [docs/site](docs/site/README.md) serves them as a BLOK app.
- [AGENTS.md](AGENTS.md) is the full authoring reference: folder layout, contracts, workflow expressions, auth, durable runs and blocks. `blokctl init` copies an `AGENTS.md` into every project, so coding agents follow the same rules you do.
- The architecture decisions explain how BLOK works and why:
  - [ADR 0019](docs/architecture/adr-0019-polyglot-local-workers.md): persistent workers in 13 languages.
  - [ADR 0020](docs/architecture/adr-0020-block-sql-on-host-database.md): `ctx.sql` and the `db` effect.
  - [ADR 0022](docs/architecture/adr-0022-durable-runs-v2.md): durable runs, waits and signals.
  - [ADR 0023](docs/architecture/adr-0023-workflows-as-code.md): workflows written in TypeScript and Rust.
  - [ADR 0024](docs/architecture/adr-0024-one-tree-per-crossing.md): typed Rust nodes and the cost of a step.
  - [ADR 0025](docs/architecture/adr-0025-one-worker-many-requests.md): one worker, many requests.
- Security: [ADR 0028](docs/architecture/adr-0028-http-idempotency-and-rate-limits.md) and [ADR 0030](docs/architecture/adr-0030-jwt-for-a-payment-gateway.md); observability: [ADR 0031](docs/architecture/adr-0031-observability-off-the-request-path.md). The Blok 1/2 security and observability documents are in [docs/history](docs/history/README.md).

## Examples

[`examples/`](examples) holds three complete apps that start with one command: a JSON API with login and Postgres, a SaaS with a page app, and one workflow in ten languages.

## Contributing

Thank you for considering a contribution! The Rust workspace lives in `crates/`. Before you open a pull request, run the local CI: formatting, clippy, the workspace tests, Postgres and the conformance suite on Node.js, Bun and Python.

```bash
./scripts/ci-rust-local.sh
```

[CONTRIBUTING.md](CONTRIBUTING.md) has the details. Questions and ideas are welcome in [issues](https://github.com/well-prado/blok/issues) and on [Discord](https://discord.gg/uFs9bYwfM9).

## Code of Conduct

To keep the BLOK community welcoming to everyone, please read and follow the [Code of Conduct](CODE_OF_CONDUCT.md).

## Security Vulnerabilities

If you find a security vulnerability, please do not open a public issue. Follow [our security policy](SECURITY.md) to report it privately.

## License

BLOK is open-source software licensed under the [Apache License 2.0](LICENSE).
