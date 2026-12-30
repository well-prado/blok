# Blok Architecture

This directory is the canonical home for repository-wide architecture.
Implementation issues and pull requests may refine an accepted decision, but
they must not silently contradict it.

Every document here describes BLOK 3: the Rust core (`crates/`) and Studio (`apps/studio`).
The decisions and designs of the Blok 1/2 TypeScript implementation (`core/`, `packages/`,
`triggers/`, `sdks/`, `apps/desktop`), among them ADRs 0016 to 0018, the runtime sidecar ADRs and
the agent harness program, moved to [docs/history/architecture](../history/architecture/README.md)
unchanged (rule 5 below).

## BLOK 3 decisions

- [ADR 0019: Polyglot local workers](adr-0019-polyglot-local-workers.md)
- [ADR 0020: Official blocks keep their data in the project database](adr-0020-block-sql-on-host-database.md)
- ADR 0021: BLOK Cloud, what to replace first, and when a replacement counts (proposed; moved with BLOK Cloud to its private repository, `docs/adr-0021-blok-cloud-order-and-bar.md`)
- [ADR 0022: Durable runs v2 — runs schedule themselves, every write is fenced](adr-0022-durable-runs-v2.md)
- [ADR 0023: Workflows written as durable-looking code, compiled to the graph](adr-0023-workflows-as-code.md)
- [ADR 0024: One tree per crossing — a step's payload is parsed once and written once](adr-0024-one-tree-per-crossing.md)
- [ADR 0025: One worker, many requests — a worker waiting on the host holds no process](adr-0025-one-worker-many-requests.md)
- [ADR 0026: `blokctl dev --vm` runs workers in a microVM built like the production image](adr-0026-dev-workers-in-a-microvm.md)
- [ADR 0027: A `transaction` block is one database transaction](adr-0027-transaction-block-is-a-database-transaction.md)
- [ADR 0028: `Idempotency-Key` and rate limits on http triggers](adr-0028-http-idempotency-and-rate-limits.md)
- [ADR 0029: App migrations and retention in `blokctl serve`](adr-0029-app-migrations-and-retention.md)
- [ADR 0030: JWT fit for a payment gateway — exp, key rotation, JWKS, short sessions](adr-0030-jwt-for-a-payment-gateway.md)
- [ADR 0031: Observability for a payment gateway — every signal, off the request path](adr-0031-observability-off-the-request-path.md)
- [ADR 0032: Other databases go through `db/query@1` and `db/write@1`](adr-0032-other-databases-through-db-query.md)
- [ADR 0033: `blokctl upgrade` moves a project to a new release in one command](adr-0033-blokctl-upgrade.md)
- [ADR 0034: Blueprints, a whole system in one command](adr-0034-blueprints.md)
- [ADR 0035: A workflow as a step of another workflow](adr-0035-a-workflow-as-a-step.md)
- [ADR 0038: A project of services, one trace across them](adr-0038-services-and-distributed-traces.md)
- [ADR 0039: What a BLOK app is, and BLOK Cloud deploys nothing else](adr-0039-what-is-a-blok-app.md)
- [ADR 0040: Node properties, checked on generated inputs](adr-0040-node-properties.md)
- [ADR 0041: Workflow verification over every path of the IR](adr-0041-workflow-verification.md)
- [ADR 0042: Third-party packages in every handler language](adr-0042-third-party-packages-per-language.md)
- [ADR 0043: Proved nodes (`proof` in the contract, `blokctl prove`)](adr-0043-proved-nodes.md)
- [ADR 0044: Blocks v2 (own migrations, sessions for verified users, ledger, audit, flags)](adr-0044-blocks-v2.md)
- [ADR 0045: Catalog node standard and family interfaces](adr-0045-catalog-node-standard-and-interfaces.md)
- [ADR 0046: Raw SQL stays the default; types come from the database, not a query builder](adr-0046-raw-sql-stays-the-default.md)
- [ADR 0057: `serve` survives being frozen and restored](adr-0057-frozen-and-restored.md)
- [ADR 0058: Apps that sleep on your own hosts](adr-0058-apps-that-sleep-on-hosts.md)
- [ADR 0059: The engine chooses the fast path of a run](adr-0059-fast-runs-chosen-by-the-engine.md)
- [ADR 0060: Access rules named on the route](adr-0060-access-rules-on-the-route.md)
- [ADR 0061: A stream trigger fed by a message broker](adr-0061-streams-fed-by-a-broker.md)
- [ADR 0062: A body read line by line, and bodies that are not text](adr-0062-a-body-read-line-by-line.md)
- [ADR 0063: Fair queues with limits that change while they run](adr-0063-fair-queues.md)
- [ADR 0064: Routes that answer as things happen](adr-0064-live-routes.md)
- [ADR 0065: Calls from another site's page (CORS)](adr-0065-cors-on-the-route.md)
- [ADR 0066: Socket.IO for clients that speak nothing else](adr-0066-socketio-clients.md)
- [ADR 0067: Requests that talk both ways](adr-0067-requests-that-talk-both-ways.md)
- [ADR 0068: A connection from a row](adr-0068-a-connection-from-a-row.md)
- [ADR 0069: A workflow that starts when a channel speaks](adr-0069-a-workflow-that-starts-when-a-channel-speaks.md)
- [ADR 0070: One limit for many routes](adr-0070-one-limit-for-many-routes.md)
- [ADR 0071: Answers in pieces](adr-0071-streamed-answers.md)
- [ADR 0072: What a node says](adr-0072-what-a-node-says.md)
- [ADR 0073: The Studio API, v1](adr-0073-the-studio-api.md)
- [ADR 0074: Connected accounts: BLOK gets and renews the token](adr-0074-connected-accounts.md)
- [ADR 0082: A workflow that runs once for each published version](adr-0082-once-per-published-version.md)
- [ADR 0083: Runs that store no values, and reads that leave no run each](adr-0083-runs-that-store-no-values.md)
- [ADR 0075: A workflow that hears of failed runs](adr-0075-a-workflow-that-hears-of-failed-runs.md)
- [ADR 0076: An agent writes a draft, a person brings it in](adr-0076-an-agent-writes-a-draft.md)
- [ADR 0077: AI usage is counted by the host](adr-0077-ai-usage-is-counted-by-the-host.md)
- [ADR 0078: A database that may sleep](adr-0078-a-database-that-may-sleep.md)
- [ADR 0079: An agent is a durable run, and a tool is a workflow](adr-0079-an-agent-is-a-durable-run.md)
- [ADR 0080: A form from the body's schema](adr-0080-a-form-from-the-body-schema.md)
- [ADR 0081: A round of cases is compared with the last](adr-0081-a-round-of-cases-is-compared-with-the-last.md)
- [Node isolation: `uses` and shared modules](node-isolation.md)
- [blok-tsdb: BLOK's embedded metric store (CLOUD-10)](blok-tsdb.md)
- [Streams on the host database (CLOUD-8)](streams.md)
- [`blokctl dev` on a big project (BLOK-39)](dev-hot-reload-at-scale.md)
- [Connection stores: versions, rotation without a restart, read log](connection-stores.md)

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
