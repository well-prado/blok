# Blok Architecture

This directory is the canonical home for repository-wide architecture.
Implementation issues and pull requests may refine an accepted decision, but
they must not silently contradict it.

> **Blok 3 status.** Since `d82cf306` this repository holds only the Rust core
> (`crates/`) and Studio (`apps/studio`). Documents here that cite `core/`,
> `packages/`, `triggers/`, `sdks/` or `apps/desktop` describe the removed Blok 1/2
> TypeScript implementation; they stay as history (rule 5 below), not as a map of
> the code. Local handlers in every language run on the persistent workers of
> [ADR 0019](adr-0019-polyglot-local-workers.md), not on the per-language SDK
> sidecars of ADR 0017 and runtime ADR 0002 (a remote gRPC sidecar stays
> optional). Handlers reach the project database through
> [ADR 0020](adr-0020-block-sql-on-host-database.md).

## Architecture programs

- [Coding harness and enforced agent workflows](agent-harness/README.md)
- [Observability](observability.md)
- [blok-tsdb — BLOK's embedded metric store (CLOUD-10)](blok-tsdb.md)
- [Security model](security-model.md)
- [Trigger system](trigger-system.md)
- [Streams on the host database](streams.md)
- [WASI Component Model runtime](runtime/adr/0001-wasi-component-runtime.md)
- [ADR 0016 — Selectable JavaScript execution runtimes](adr-0016-javascript-runtimes.md)
- [ADR 0016 conformance evidence](adr-0016-javascript-runtimes-conformance.md)
- [ADR 0002 — Dart runtime sidecar](runtime/adr/0002-dart-runtime.md)
- [Dart runtime conformance](runtime/dart-conformance.md)
- [ADR 0003 — Zig runtime: transport decision (deferred)](runtime/adr/0003-zig-transport-decision.md)
- [ADR 0017 — Elixir/BEAM runtime sidecar](adr-0017-elixir-beam-runtime.md)
- [ADR 0018 — Serverless HTTP lifecycle and capability contract](adr-0018-serverless-http-lifecycle.md)
- [ADR 0019 — Polyglot local workers](adr-0019-polyglot-local-workers.md)
- [ADR 0020 — Official blocks keep their rows in the project database](adr-0020-block-sql-on-host-database.md)
- ADR 0021 — BLOK Cloud: what to replace first, and when a replacement counts (proposed; moved with BLOK Cloud to its private repository, `docs/adr-0021-blok-cloud-order-and-bar.md`)
- [ADR 0022 — Durable runs v2: runs schedule themselves, every write is fenced](adr-0022-durable-runs-v2.md) (proposed)
- [ADR 0035 — A workflow as a step of another workflow](adr-0035-a-workflow-as-a-step.md)

## Decision governance

Architecture-affecting work must follow this sequence:

1. Add or amend an ADR under the applicable `docs/architecture/*/adr/`
   directory.
2. Link the ADR from the implementation issue.
3. State the ADR conformance evidence in the pull request.
4. Add automated conformance coverage where the decision is machine-testable.
5. Supersede an accepted ADR explicitly; never rewrite history so a reversed
   decision appears to have always been true.

An architecture-affecting pull request is incomplete when its documentation,
tests, or runtime behavior disagree with the accepted ADRs.
