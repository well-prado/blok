# Changelog

All notable changes to BLOK 3 are recorded here. Versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html), and the git tag `vX.Y.Z` is the canonical version.

The TypeScript line (0.x to 2.x) has its own [frozen changelog](docs/history/CHANGELOG-ts.md). Its code
stays at the [`v2.5.5`](https://github.com/well-prado/blok/tree/v2.5.5) tag.

## [Unreleased]

## [3.0.0-beta.2] — 2026-12-13

Durable runs v2, workflows written in TypeScript and Rust, workers that take many requests at once, and
`blokctl dev --vm`.

### Added

- **Durable runs v2** ([ADR 0022](docs/architecture/adr-0022-durable-runs-v2.md)):
  - A run finishes on the workflow version it started with, so an edit reaches new runs only.
  - Runs hold a lease. `serve --workers` claims due and orphaned runs, so a replica killed mid-run is
    finished by another without repeating an effect.
  - Every run write is fenced: the first write wins.
  - A retryable step error retries the run with backoff, up to the contract's `retries` + 1 attempts (else 5).
  - Run keys, signals, and `wait: {event, timeout?}`. A signal is sent by the `run/signal@1` node or by
    `POST /__blok/api/runs/:id/signals/:name`, and read as `${<waitName>.payload}`.
- **Workflows as code** ([ADR 0023](docs/architecture/adr-0023-workflows-as-code.md)): a `.rs` file under
  `workflows/` holding one `#[workflow] async fn`, or a `.ts` file holding `export default workflow(..)`, is
  loaded like a JSON workflow and compiles to the same graph.
- Conditions join comparisons with `&&`, `||` and `!`.
- **One worker, many requests** ([ADR 0025](docs/architecture/adr-0025-one-worker-many-requests.md)):
  Node.js, Bun and Rust workers take many requests at once while they wait on the host. Module-level
  state in those handlers must be safe to share.
- A Rust node reads and returns its own types ([ADR 0024](docs/architecture/adr-0024-one-tree-per-crossing.md)
  phase 2).
- **`blokctl dev --vm`** ([ADR 0026](docs/architecture/adr-0026-dev-workers-in-a-microvm.md)): the Node.js
  and Bun workers run in a libkrun microVM built from the production image's steps, with the project's
  packages installed for Linux. On first use, `blokctl` downloads libkrun and `blok-vm` from the
  `blok-vm-v1` release (macOS arm64, Linux x64 and arm64) and checks their SHA-256.
- `install.sh` installs `blokctl` from the GitHub releases after checking its SHA-256:
  `curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh`.
- Homebrew: `brew install well-prado/tap/blokctl`.
- Each release publishes the `ghcr.io/well-prado/blokctl:<version>` image (amd64 and arm64), built from
  the release's Linux binaries.

### Changed

- A run is durable (journaled, resumed after a crash) only when its workflow has a `wait`, an `undo`, or a
  step whose node declares effects other than `db.read`, or when its caller holds it by key or retries it.
  Other runs keep their trace but write no journal, so declare effects honestly.
- `effects: ["db.read"]` lends the node a read-only database connection.
- Each language's worker pool is eight per CPU (8 to 32; `BLOK_WORKER_POOL_SIZE` up to 64), and a request
  no longer queues behind a busy worker while a slot is free.
- `blokctl deploy init` builds on `ghcr.io/well-prado/blokctl:<its own version>` instead of
  `wellnz/blokctl:latest`, so a deployed app runs the `blokctl` that generated it. With 3.0.0-beta.1, pass
  `--base-image ghcr.io/well-prado/blokctl:3.0.0-beta.1` to get the same.
- The image `deploy init` writes installs the project's JS packages (`npm ci --omit=dev`, or
  `bun install --production`) and uses Node.js 26 LTS.
- The host schema is a list of versioned migrations in `blok_schema_migrations`. A database made by an older
  `blokctl` upgrades on connect.

### Performance

- On Laravel Rust's Chirper benchmark with one vCPU, a read-only feed serves twice the requests it did, and a
  route reading one record costs 0.336 ms of CPU per request against Laravel Rust's 0.324 ms.
- A step's output is held once, not copied.
- Traces are written a batch at a time, in a few statements.
- A pooled Postgres connection is pinged only after it sat idle a minute.
- A WASI component's SHA-256 is verified once, when it is compiled.

### Fixed

- A backlog of traces no longer runs Postgres out of locks.
- Several stores opening one new SQLite file at once no longer fail with `database is locked`.
- The PyO3 wheels take their version from the Cargo workspace (`3.0.0b1`). The first wheels attached to
  3.0.0-beta.1 said `3.0.0a0` and were replaced.

## [3.0.0-beta.1] — 2026-12-11

First public beta of BLOK 3, which rebuilds BLOK around a Rust core. A project is a `blok.json`, JSON
workflows and nodes with closed contracts, run by one native binary, `blokctl`. The contract and workflow
schemas may still change before 3.0.0.

### Added

- **`blokctl`**, one binary for the whole lifecycle: `init`, `new`, `check`, `doctor`, `run`, `dev`, `serve`,
  `build`, `deploy init`, `openapi`, `obs` and `monitor`, plus `install` and `publish` for packages and
  `blocks`, `add`, `upgrade` and `remove` for blocks.
- **`blokctl dev`** serves the HTTP workflows with their OpenAPI document, an MCP endpoint and the Studio at
  `/__blok`, keeps runs in `.blok/dev.sqlite`, and hot-reloads `nodes/` and `workflows/`.
- **`blokctl serve`** for production: Postgres with `--db`, HS256 JWT auth (`BLOK_JWT_SECRET`) and a graceful
  drain on `SIGTERM`.
- **Nodes in 13 languages** on persistent local workers, a small pool per runtime instead of a process per
  step: JavaScript and TypeScript (Node.js or Bun), Python, Ruby, PHP, Elixir, Go, Rust, Swift, Java, Kotlin,
  C# and Dart ([ADR 0019](docs/architecture/adr-0019-polyglot-local-workers.md)). `blokctl build` compiles
  the compiled languages into `.blok/build/`.
- **Closed contracts**: each node declares its input, output, error codes, effects and connections.
  `blokctl check` checks the workflows against them, and the server answers invalid input with a 400 before
  the node runs.
- **Durable runs**, journaled on SQLite or Postgres: a run that crashes resumes without repeating the steps
  that had effects, `wait` steps survive a restart, and `undo` steps compensate in reverse order.
- **`ctx.sql`** gives nodes in every language the project database, run by the host
  ([ADR 0020](docs/architecture/adr-0020-block-sql-on-host-database.md)).
- **MCP**: a workflow with an `mcp` trigger becomes a tool, with its input schema taken from the workflow and
  the contract.
- **Blocks**: `@blok/auth`, `@blok/billing`, `@blok/notifications`, `@blok/storage`, `@blok/queue`,
  `@blok/mail`, `@blok/webhooks` and `@blok/teams` as source ejected into the project, and sandboxed WASI 0.2
  packages such as `@blok/stripe`, pinned by SRI hash in `blok.lock`.
- **Deployment and observability**: `deploy init` writes a Dockerfile with the compiled workers prebuilt and
  scale-to-zero manifests for KEDA, Cloud Run, Fly and AWS Lambda. `obs add` adds metrics, logging, tracing,
  alerting or dashboards.
- **Release assets**: `blokctl` for macOS (arm64, x64), Linux (x64, arm64, glibc 2.35+) and Windows x64, each
  with a `.sha256`, plus experimental `blok-kernel` N-API addons and PyO3 wheels.

### Removed

- The TypeScript runtime and the `@blokjs/*` packages. They stay at the `v2.5.5` tag. There is no automatic
  migration from a 2.x project.

### Known limits

- Windows is built but not tested.
- There is no binary for musl Linux (Alpine).

[Unreleased]: https://github.com/well-prado/blok/compare/v3.0.0-beta.2...HEAD
[3.0.0-beta.2]: https://github.com/well-prado/blok/compare/v3.0.0-beta.1...v3.0.0-beta.2
[3.0.0-beta.1]: https://github.com/well-prado/blok/releases/tag/v3.0.0-beta.1
