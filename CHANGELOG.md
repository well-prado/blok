# Changelog

All notable changes to BLOK 3 are recorded here. Versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html), and the git tag `vX.Y.Z` is the canonical version.

The TypeScript line (0.x to 2.x) has its own [frozen changelog](docs/history/CHANGELOG-ts.md). Its code
stays at the [`v2.5.5`](https://github.com/well-prado/blok/tree/v2.5.5) tag.

## [Unreleased]

### Added

- `install.sh` installs `blokctl` from the GitHub releases after checking its SHA-256:
  `curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh`.
- Homebrew: `brew install well-prado/tap/blokctl`.
- Each release publishes the `ghcr.io/well-prado/blokctl:<version>` image (amd64 and arm64), built from
  the release's Linux binaries.

### Changed

- `blokctl deploy init` builds on `ghcr.io/well-prado/blokctl:<its own version>` instead of
  `wellnz/blokctl:latest`, so a deployed app runs the `blokctl` that generated it. With 3.0.0-beta.1, pass
  `--base-image ghcr.io/well-prado/blokctl:3.0.0-beta.1` to get the same.

### Fixed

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

[Unreleased]: https://github.com/well-prado/blok/compare/v3.0.0-beta.1...HEAD
[3.0.0-beta.1]: https://github.com/well-prado/blok/releases/tag/v3.0.0-beta.1
