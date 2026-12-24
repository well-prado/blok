# Contributing to BLOK

BLOK 3 is a Rust workspace. This page takes you from a clone to a merged pull request. Building an
app *with* BLOK is another subject: start at the [README](README.md) and the guides in
[`docs/guides/`](docs/guides/).

- Bugs and ideas: [issues](https://github.com/well-prado/blok/issues). For a change bigger than a fix,
  open one before writing code, so that you do not build something that will not be taken.
- Questions: [Discord](https://discord.gg/uFs9bYwfM9).
- A vulnerability: never in a public issue. Follow [SECURITY.md](SECURITY.md).

Everyone follows the [Code of Conduct](CODE_OF_CONDUCT.md). Contributions are under the
[Apache-2.0 license](LICENSE).

## Set up

You need stable Rust (`rustup update stable`; CI pins one version, in
`.github/workflows/rust-core.yml`), and Node.js 24, Bun and Python
3.12 for the conformance suite. PostgreSQL's `initdb` and `pg_ctl` on the path turn the Postgres
tests on. The other handler languages are optional: a test for a language whose toolchain is missing
is skipped.

```bash
git clone https://github.com/well-prado/blok.git && cd blok
git config core.hooksPath .githooks          # rustfmt and strict Clippy before every push
cargo run -p blok-cli --bin blokctl -- --help
```

## How the code is laid out

The crates in `crates/` form rings, and a crate depends only on its own ring or an inner one.

| Ring | What lives there | Crates |
|---|---|---|
| 1. Domain | Entities, workflow IR, expressions, static checker. No I/O, no async | `blok-domain` |
| 2. Engine | Workflow execution, step layers, ports (traits) | `blok-engine` |
| 3. Adapters | HTTP, SQL stores, triggers, runtimes, registry, edge, metrics, logs | `blok-http`, `blok-store-*`, `blok-triggers`, `blok-runtime-*`, `blok-registry`, `blok-router`, … |
| 4. Composition | The `blokctl` command, the server, the Node.js and Python bindings | `blok-cli`, `blok-server`, `blok-napi`, `blok-pyo3` |

Other folders: `docs/architecture/` holds the decision records (ADRs), `schemas/` the JSON Schemas,
`tests/` the conformance suite, and `crates/vendor/` patched third-party code.

## Rules the core keeps

CI refuses a change that breaks one of these:

- **Rings 1 and 2 stay pure.** `blok-domain` and `blok-engine` never depend on `reqwest`, `axum`,
  `sqlx`, `wasmtime` or `tonic`, and `blok-domain` has no async runtime. New I/O is a trait in the
  engine and an implementation in ring 3.
- **No panics in library code.** No `unwrap()`, `expect()`, `panic!()`, `todo!()` or `dbg!()` under
  `src/`; return an error. Tests may use them.
- **Functions have at most 65 lines** (`clippy.toml`).
- **Clippy is strict:** `-D warnings` on every target.
- **Dependencies** pass `cargo deny` (`deny.toml`). Look for one already in the workspace first.

And reviewers look for these:

- A CLI command returns an exit code; it never calls `process::exit()`.
- A bug fix comes with a test that fails without it.
- Contracts are promises to apps: a released node never gains an error under the same id (it ships as
  `@N+1`), and an applied migration never changes.
- A decision that others will build on gets an ADR in `docs/architecture/`.
- When the authoring rules change, `AGENTS.md` and `CLAUDE.md` change together.

## Test

```bash
cargo test -p blok-domain                    # the crate you are changing
cargo clippy --workspace --all-targets -- -D warnings
./scripts/ci-rust-local.sh                   # what CI runs: everything above and more
```

The full script needs `cargo-deny` (`cargo install cargo-deny --locked`) and takes a while; while you
work, run the crate you touch. With `BLOK_CI_OFFLINE=0` it may download crates.

## Open a pull request

1. Branch from `main`. One subject per pull request: small ones are reviewed sooner.
2. Add a line under `## [Unreleased]` in [`CHANGELOG.md`](CHANGELOG.md), written for the person who
   uses BLOK. If an app has to do something to take the change, say what under `### Upgrade`:
   `blokctl upgrade` prints it.
3. Fill in the pull request template: what changes, why, the ADRs that govern it and how you tested.
4. CI must be green. It runs on Linux and takes about 20 minutes; changes to deploy files, the edge
   or a runtime start more jobs.
5. A maintainer reviews, and the pull request is squashed into `main` with its title as the commit
   message, so write the title as you want it read in the history.

Maintainers cut releases from `main`; the support policy is in
[`docs/releases/versioning.md`](docs/releases/versioning.md).
