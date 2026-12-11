<div align="center">
  <img src="docs/assets/logo/dark.svg" alt="Blok" height="80">

  <h3>BLOK 3</h3>

  <p>Backend workflows in JSON, nodes in any of 13 languages, durable runs, one Rust binary.</p>

  <a href="https://github.com/well-prado/blok/releases"><img src="https://img.shields.io/github/v/release/well-prado/blok?include_prereleases&label=release" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/well-prado/blok" alt="License"></a>
  <a href="https://discord.gg/uFs9bYwfM9"><img src="https://img.shields.io/discord/1317176082268426240?label=discord" alt="Discord"></a>
</div>

> **Beta.** `3.0.0-beta.1` is the first public release of BLOK 3. The contract and workflow schemas may still change before 1.0.

## What it is

In BLOK, a route is a **workflow**: a JSON file listing the steps a request goes through. Each step runs a **node**, a small function with a JSON contract that declares its input, its output, the errors it can raise and the side effects it has. `blokctl check` checks every workflow against those contracts before anything runs.

- **13 languages, no process per step.** Nodes are written in Node.js, Bun, Python, Ruby, PHP, Elixir, Go, Rust, Swift, Java, Kotlin, C# or Dart. Each language runs on a pool of persistent workers. WASI 0.2 packages run sandboxed in Wasmtime, and remote services plug in as gRPC sidecars.
- **Durable runs.** Every run is journaled step by step, in SQLite in development and Postgres in production. A `wait` can sleep for days across restarts, and replaying a run does not repeat the steps that had side effects.
- **One binary serves everything.** It answers the HTTP routes and serves OpenAPI 3.1, an MCP server for agents and Studio, a web UI for runs, step inputs and outputs, errors and logs.
- **Ready-made blocks.** `@blok/auth`, `billing`, `notifications`, `storage`, `queue`, `mail`, `webhooks` and `teams` are ejected into your project as source you own. `@blok/stripe` installs as a sandboxed WASI package.
- **Deploy and observe.** `blokctl deploy init` writes a Dockerfile and manifests for Cloud Run, Fly, AWS Lambda or KEDA. Metrics, logs and tracing are opt-in with `blokctl obs add`.

## Install

On macOS and Linux (x64 and arm64), the script picks the right binary and checks its SHA-256:

```bash
curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh
```

It installs to `~/.local/bin`. `BLOK_INSTALL_DIR` changes the folder and `BLOK_VERSION=v3.0.0-beta.1` pins a release.

Or with Homebrew: `brew install well-prado/tap/blokctl`.

On Windows, download `blokctl-x86_64-pc-windows-msvc.exe` from the [releases](https://github.com/well-prado/blok/releases).

To build from source: `cargo build --release -p blok-cli --bin blokctl`.

## Quickstart

Create a project and start the dev server. Node.js must be installed for this starter:

```bash
blokctl init my-app --runtimes runtime.nodejs
cd my-app
blokctl dev --port 3000
```

The starter already has a route:

```bash
curl -X POST http://127.0.0.1:3000/hello -H 'content-type: application/json' -d '{"name": "world"}'
# {"greeting":"Hello, world!"}
```

Studio is at http://127.0.0.1:3000/__blok and the OpenAPI document is at `/openapi.json`. The dev server reloads when `nodes/` or `workflows/` change.

### Your first node and workflow

In another terminal, scaffold a node and a route that uses it:

```bash
blokctl new node math/add@1 --runtime runtime.nodejs
blokctl new workflow add --node math/add@1
```

Write the contract, `nodes/v1/add/add.contract.json`. The output is closed, so the node cannot return fields it did not declare:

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

Write the handler, `nodes/v1/add/add.mjs`:

```js
export default async function execute(input) {
  return { sum: input.a + input.b };
}
```

Then write the workflow, `workflows/v1/add/add.json`. The `mcp` trigger also exposes the route as a tool for AI agents at `POST /mcp`:

```json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "add",
  "version": "1.0.0",
  "trigger": {
    "http": { "method": "POST", "path": "/add" },
    "mcp": { "tool": "add", "description": "Adds two numbers." }
  },
  "steps": [
    { "name": "sum", "node": "math/add@1", "inputs": { "a": "${request.body.a}", "b": "${request.body.b}" } }
  ]
}
```

Check it and call it:

```bash
blokctl check
curl -X POST http://127.0.0.1:3000/add -H 'content-type: application/json' -d '{"a": 2, "b": 3}'
# {"sum":5}
curl -X POST http://127.0.0.1:3000/add -H 'content-type: application/json' -d '{"a": "two", "b": 3}'
# 400 {"error":"invalid_input","message":"a: expected number, got string","node":"math/add@1"}
```

The same node can be written in any of the other languages: `blokctl new node <id> --runtime runtime.python3` (or `runtime.go`, `runtime.rust`, ...). `blokctl runtime list` shows which runtimes this machine has.

## Production

```bash
BLOK_JWT_SECRET=... blokctl serve --port 8080 --db postgres://user:pass@host/db
blokctl deploy init --target cloudrun   # or fly, aws-lambda, keda
```

`serve` checks HS256 JWTs on routes that require auth, starts every language worker before it takes traffic, and drains on `SIGTERM`. Several replicas can share one Postgres.

## Commands

| Command | What it does |
|---|---|
| `blokctl init <app>` | Create a project and check the runtimes it needs |
| `blokctl new node` / `new workflow` | Scaffold a node (contract + handler) or an HTTP workflow |
| `blokctl check` / `doctor` | Check workflows against contracts; check runtimes and package integrity |
| `blokctl dev` | Dev server: routes, OpenAPI, MCP, Studio, SQLite, hot reload |
| `blokctl serve` | Production server: JWT auth, Postgres, graceful drain |
| `blokctl blocks list` / `add block` | Browse and eject the official blocks |
| `blokctl install` | Install a sandboxed WASI package, verified by SRI hash |
| `blokctl build` / `deploy init` | Prebuild compiled-language workers; write deployment files |
| `blokctl obs add` / `monitor` | Add metrics, logging or tracing; watch a running server |

`blokctl <command> --help` lists every option.

## Learn more

- [AGENTS.md](AGENTS.md) is the full authoring reference: folder layout, contracts, workflow expressions, auth, blocks and database access with `ctx.sql`. `blokctl init` copies an `AGENTS.md` into each project, so coding agents follow the same rules.
- [ADR 0019](docs/architecture/adr-0019-polyglot-local-workers.md) covers the 13-language workers and each language's handler signature.
- [ADR 0020](docs/architecture/adr-0020-block-sql-on-host-database.md) covers how nodes use the project database.

## Contributing

The Rust workspace lives in `crates/`. Before opening a pull request, run the local CI. It runs fmt, clippy, the workspace tests, Postgres and the 312-case conformance suite on Node, Bun and Python:

```bash
./scripts/ci-rust-local.sh
```

Questions and ideas are welcome in [issues](https://github.com/well-prado/blok/issues) and on [Discord](https://discord.gg/uFs9bYwfM9).

## License

Apache License 2.0. See [LICENSE](LICENSE).
