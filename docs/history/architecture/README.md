# Architecture of the TypeScript line (history)

Moved from `docs/architecture/` when BLOK 3 replaced the TypeScript runtime (Plane BLOK-22). They
are kept unchanged as the record of what was decided and why; paths in them such as
`core/runner/src/...` or `docs/architecture/...` name where things were then. The code they
describe is at the [`v2.5.5`](https://github.com/well-prado/blok/tree/v2.5.5) tag.

Where BLOK 3 went instead:

| Then | BLOK 3 |
| --- | --- |
| [ADR 0016](adr-0016-javascript-runtimes.md), [ADR 0017](adr-0017-elixir-beam-runtime.md), [runtime ADRs](runtime/adr/), [runtime adapters](runtime-adapters.md) | [ADR 0019, polyglot local workers](../../architecture/adr-0019-polyglot-local-workers.md) and [ADR 0025](../../architecture/adr-0025-one-worker-many-requests.md) |
| [ADR 0018, serverless HTTP lifecycle](adr-0018-serverless-http-lifecycle.md) | `blokctl serve` and `blokctl deploy init` ([ADR 0039](../../architecture/adr-0039-what-is-a-blok-app.md)) |
| [Observability](observability.md) | [ADR 0031](../../architecture/adr-0031-observability-off-the-request-path.md) |
| [Trigger system](trigger-system.md), [security model](security-model.md) | The workflow `trigger` ([schema reference](../../reference/schemas.md)), [ADR 0028](../../architecture/adr-0028-http-idempotency-and-rate-limits.md), [ADR 0030](../../architecture/adr-0030-jwt-for-a-payment-gateway.md) |
| [Universal node library](universal-node-library.md) | Closed node contracts ([reference](../../reference/schemas.md)) and the node catalog |
| [Agent harness](agent-harness/README.md) | MCP triggers (`"trigger": { "mcp": .. }`) |

## Documents

- [Agent harness and enforced agent workflows](agent-harness/README.md)
- [Observability](observability.md)
- [Security model](security-model.md)
- [Trigger system](trigger-system.md)
- [Runtime adapters](runtime-adapters.md)
- [Universal node library](universal-node-library.md)
- [ADR 0001: WASI Component Model runtime](runtime/adr/0001-wasi-component-runtime.md)
- [ADR 0002: Dart runtime sidecar](runtime/adr/0002-dart-runtime.md), [Kotlin](runtime/adr/0002-kotlin-runtime.md), [Swift](runtime/adr/0002-swift-runtime-sidecar.md); [Dart conformance](runtime/dart-conformance.md), [Elixir conformance](runtime/elixir-conformance.md)
- [ADR 0003: Zig runtime transport (deferred)](runtime/adr/0003-zig-transport-decision.md)
- [ADR 0016: Selectable JavaScript execution runtimes](adr-0016-javascript-runtimes.md) and its [conformance evidence](adr-0016-javascript-runtimes-conformance.md)
- [ADR 0017: Elixir/BEAM runtime sidecar](adr-0017-elixir-beam-runtime.md)
- [ADR 0018: Serverless HTTP lifecycle and capability contract](adr-0018-serverless-http-lifecycle.md)
