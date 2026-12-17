# BLOK Cloud: what we learn from Ubicloud and omicron

The decision is [ADR 0021](../adr-0021-blok-cloud-order-and-bar.md). This page joins the two source maps it
rests on:

- [reference-ubicloud.md](reference-ubicloud.md): Ubicloud at commit `6a59cd4`, AGPL-3.0. Its design may be
  studied; none of its code may enter this repository.
- [reference-omicron.md](reference-omicron.md): Oxide omicron at commit `b43d213`, MPL-2.0. Self-contained
  files may be reused one at a time, keeping their MPL header.

Both are shallow clones in BLOK Forge (`blok-forge/.blok/clones/{ubicloud,omicron}`), registered and indexed
there as projects `ubicloud` and `omicron`. Every claim in the maps cites `path:line` in those clones. Nine of
those citations were checked by hand against the code on 2026-12-11.

On 2026-12-16 a second round asked how BLOK Cloud could feel as easy as Vercel or Laravel Cloud, run on Azure
Container Apps in Deskree's subscription. The proposal is [azure.md](azure.md). It rests on three more source
maps, whose clones are also in Forge and TOS:

- [reference-paas.md](reference-paas.md): Dokku, Coolify and Dokploy (deploys, previews, rollback).
- [reference-serverless.md](reference-serverless.md): Knative Serving, the KEDA HTTP add-on and kamal-proxy
  (scale from zero, revisions, the edge swap).
- [reference-nitric-azure.md](reference-nitric-azure.md): Nitric's Azure provider (a framework on Container
  Apps, and what a Contributor cannot do).

## The engine: what the control plane needs from BLOK's journal

Both control planes are durable state machines on one SQL database. Ubicloud drives each resource with a
`strand` row; omicron runs each operation as a `steno` saga. The rules below come from one or both. Whether
BLOK's journal already meets each one is the first thing the plan must establish.

| Rule | From | Where |
|---|---|---|
| One durable run per resource, keyed by the resource's id, so a model can signal its run with no lookup | Ubicloud | `model/strand.rb`, `prog/vm/nexus.rb:191` |
| Taking a lease is one UPDATE that also bumps `try` and pre-writes a jittered backoff schedule; a failed step rolls back and that schedule is the retry | Ubicloud | `model/strand.rb:116-127` |
| A worker kills itself before its lease can expire (91 s against 120 s) | Ubicloud | `scheduling/dispatcher.rb:36,472-502` |
| A signal inserts a row **and** wakes the run in one statement; a nap is a compare-and-set, so a wake that lands mid-step is never lost | Ubicloud | `model/semaphore.rb:16-37`, `model/strand.rb:314-323` |
| Child runs, and the last child to finish wakes its parent | Ubicloud | `prog/base.rb:341-474`, `model/strand.rb:159-183` |
| A deadline on reaching a step opens an alert, and reaching the step resolves it | Ubicloud | `prog/base.rb:513-540` |
| The whole plan (steps and params) is stored before the run starts | omicron | `schema/crdb/dbinit.sql:3048-3172` |
| Step events are append-only, written insert-or-ignore, and retried until durable | omicron | `nexus/db-queries/src/db/datastore/saga.rs:125-153`, `sec_store.rs:60-171` |
| Each step runs at least once; a step never re-runs once a later step has started | omicron | `nexus/src/app/background/tasks/saga_recovery.rs:14-30` |
| Undo runs only for completed steps; a step with a partial effect gets a no-op step before it whose undo cleans up | omicron | `nexus/src/app/sagas/instance_start.rs:134-151` |
| A failed undo leaves the run "stuck" until an operator abandons it with a reason | omicron | `nexus/src/app/saga.rs:418-482` |
| Writes are fenced by owner **and** generation (omicron leaves step events unfenced, a TODO to avoid) | omicron | `nexus/db-queries/src/db/datastore/saga.rs:131-132` |
| Step names are a contract with stored runs: drain runs before changing a workflow, or version its id | omicron | `saga_recovery.rs:513-521` |
| Tests inject a failure at every step, run every action twice and every undo twice | omicron | `nexus/src/app/sagas/test_helpers.rs:637-918` |

What BLOK has today, for comparison: durable runs with `undo` and LIFO compensation; `wait` on a duration, a
time or an event (`crates/blok-domain/src/ir.rs:252-263`); fan-out with `each` and `concurrency`;
`blok_dispatch` with leases and attempts; `blok_leases`; `blok_idempotency`. A step may call a workflow,
which runs inline in the parent run under a key prefix (`crates/blok-engine/src/engine.rs:900-920`); there
is no child run with a lifecycle of its own. The rule-by-rule gap analysis is §1 of [plan.md](plan.md).

## Deploying apps: desired state with generations

- **omicron's blueprints** are the model for rollouts. A pure planner writes an immutable blueprint, which can
  become the target only if its parent is the current target. Each host receives its config with a generation
  and refuses an older one, so every control-plane instance can apply it at once. A rolling update changes one
  zone per blueprint and waits for inventory to confirm (`docs/reconfigurator.adoc:75-80`,
  `sled-agent/config-reconciler/src/ledger.rs:424-437`, `nexus/reconfigurator/planning/src/planner.rs:1711-1899`).
- **Ubicloud's converge** adds new servers before removing old ones, and its rollouts go canary first, then
  host by host with a gap and a pause semaphore (`prog/postgres/converge_postgres_resource.rb:15-217`,
  `prog/rollout_rhizome.rb:19-199`).

## Reaching hosts

- **Ubicloud is agentless:** SSH with commands built only from frozen templates and escaped placeholders,
  one process per host at a time through a `flock`, long jobs as `systemd-run` units checked, run and cleaned
  by each step, and secrets only on stdin (`rhizome/common/lib/command.rb`, `model/sshable.rb:267-278`,
  `rhizome/common/bin/daemonizer2`).
- **omicron has an agent per host** with a generated HTTP API, a ledger of its config and a reconciler
  (`sled-agent/api/src/lib.rs`, `ledger/src/lib.rs`).
- The plan takes both: SSH to bootstrap a host and install `blokctl`, then `blokctl agent`, which ledgers a
  `HostConfig { generation }` and reconciles toward it ([plan.md §2.6](plan.md#26-hosts)).

## Per piece of ADR 0021

| # | Piece | Ubicloud | omicron | Take |
|---|---|---|---|---|
| 1 | Router and TLS | No L7 edge: DNS round-robin plus nftables DNAT; ACME DNS-01 against its own Knot zone | Nexus terminates TLS with a rustls SNI resolver rebuilt by a task; no ACME | rustls with an SNI table swapped atomically, plus ACME (HTTP-01, TLS-ALPN-01, DNS-01 for wildcards) |
| 2 | Control plane | Strands, SQL placement scoring, converge, canary rollouts | Blueprints, generations, sagas | The engine rules above, blueprints for deploys |
| 3 | Queues | The strand table is a Postgres queue (SKIP LOCKED, lease, backoff) | DB delivery rows with an advisory lease | Add what both lack: max attempts, a dead-letter table, push wake-ups |
| 4 | Metrics, dashboards, alerts | VictoriaMetrics, ad-hoc Grafana, deduplicated pages | Pull collector with producer leases, ClickHouse, OxQL scoped per tenant | Tenant-scoped metric schemas; speak Prometheus and PromQL; the page model |
| 5 | Logs and traces | otelcol to Parseable; no tracing | JSON log files and support bundles; no OTel | OTLP in, per-tenant streams with retention, support bundles built from steps |
| 6 | Object storage | MinIO on ordinary VMs, per-consumer credentials | None (content-addressed artifact store) | Per-consumer credentials; checksums; replicas on distinct hosts |
| 7 | Streams | None | None | Designed from scratch |
| 8 | KV | None | Generation compare-and-swap columns | Designed from scratch, on Postgres first |
| 9 | OIDC provider | OIDC client only; HS256 workload tokens | Relying party only; device-code grant for the CLI | Asymmetric tokens with JWKS and discovery; device-code for `blokctl login` |
| 10 | Secrets | Column encryption under one master key, no re-keying | HKDF keys per purpose with an epoch | A root key with HKDF per purpose and tenant, an epoch for rotation, a re-encryption job |

Files that may be reused under MPL-2.0: omicron's `ledger`, `certificates`, `key-manager` and `range-requests`
(the last needs porting from Dropshot to axum). The plan writes its own ledger instead: reusing omicron's whole
brings `slog`, `camino` and `dropshot`. `steno` itself is Apache-2.0 and could be a dependency or a
reference for the journal's semantics; its source is not in the clone.
