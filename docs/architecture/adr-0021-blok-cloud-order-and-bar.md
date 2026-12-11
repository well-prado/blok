# ADR 0021: BLOK Cloud — what to replace first, and when a replacement counts

- Status: Proposed
- Date: 2026-12-11
- Scope: BLOK Cloud (backlog project CLOUD): its control plane, and each piece
  that replaces infrastructure an app runs next to BLOK today

## Context

The goal is a cloud built on BLOK, where an app needs no Kafka, RabbitMQ,
Prometheus, Grafana, MinIO, Caddy, Keycloak or Vault beside it. The CLOUD
backlog lists 21 items. This ADR fixes the order and the bar each piece clears
before it counts as a replacement.

What BLOK already has to build on (checked 2026-12-11):

- **Durable runs.** The journal (`blok_runs`, `blok_run_steps`,
  `blok_run_undos`) lives on SQLite or Postgres. The store conformance suite
  proves that a crashed run resumes without repeating finished steps, that a
  durable wait wakes up, and that `undo` steps compensate in reverse order.
- **Work dispatch.** `blok_dispatch` (queue, status, `claimed_by`,
  `lease_until_ms`, attempts), `blok_leases` (scope, key, owner, expiry) and
  `blok_idempotency`, run by `serve --workers`.
- **Triggers:** `http`, `cron`, `queue` and `mcp`. `@blok/queue` has memory, sql
  and nats adapters.
- **Run traces** in `blok_trace_runs` / `blok_trace_spans`, and a Studio with a
  dashboard grid.
- **Observability modules that point outside.** `metrics` exposes `/metrics`
  for Prometheus, `logging` writes NDJSON to stderr, `tracing` exports OTLP,
  `alerting` writes Prometheus rules and `dashboards` provisions Grafana.
- **Dogfood apps.** The Plane port runs behind Caddy and keeps attachments in a
  MinIO fork (`pgsty/silo`). Forge is a BLOK app with a project registry, auth
  and a UI; it deploys nothing yet.

References read for the control plane (2026-12-11):

- **Ubicloud** (AGPL-3.0). The control plane is one app (web and the
  `respirate` dispatcher) plus Postgres. It "cloudifies" bare-metal Linux
  machines rented from Hetzner, Leaseweb or AWS, reached over SSH. Each
  resource is driven by a `Strand` row (a program, a label stack, a lease,
  parent and child strands) that `respirate` runs in partitions. Ubicloud
  itself still runs MinIO, VictoriaMetrics, Grafana and Parseable.
- **Oxide omicron** (MPL-2.0). Nexus builds each operation (create an
  instance, delete a disk) as a `steno` saga: a DAG of actions, each with an
  undo action, persisted in CockroachDB.

Both are mapped in detail, with `path:line` citations, in [blok-cloud/](blok-cloud/README.md).

## Options for the control plane

1. **An IaaS underneath** (OpenStack, CloudStack, OpenNebula). Rejected:
   running it is a job of its own, and BLOK Cloud deploys apps, not VMs.
   Rented machines already give us the VMs.
2. **Kubernetes underneath** (KEDA, Knative, OpenFaaS). Rejected for the cloud
   itself: it brings back etcd, a control plane we do not own and the stack
   this backlog removes. `deploy init --target keda` stays for users who
   already run Kubernetes.
3. **Adopt Ubicloud or a PaaS (Coolify) and extend it.** Rejected: the control
   plane would not be BLOK, and Ubicloud's AGPL would spread to what we build
   on it.
4. **The Ubicloud model, written as a BLOK app.** Chosen.

## Decision

### Control plane

- Each managed resource (host, app, deployment, route, certificate) is a row in
  the project database plus a durable workflow run that drives it: Ubicloud's
  strand and program, with BLOK's journal in place of the label stack.
- Each step that changes the outside world declares its effect and has an
  `undo` step, as omicron's sagas do. A crash resumes the run without repeating
  finished effects; a failure unwinds in reverse order.
- One Postgres holds all state: the database `blokctl serve --db` already
  takes. No etcd, CockroachDB or Consul.
- Work spreads over `serve --workers`: each run is claimed from its own row in
  `blok_runs` (owner, generation, lease, next time) by one statement under
  `SKIP LOCKED`, as Ubicloud claims strands. `blok_dispatch` stays the table
  of the `queue` trigger and `blok_leases` the cron lock. When one dispatcher
  is not enough, partition by run id, as `respirate` does.
- Before piece 2, the journal meets the rules listed in
  [blok-cloud/plan.md §1](blok-cloud/plan.md#1-the-engine-gap-analysis)
  (Phase 0, the durable core), under an ADR of its own. Phase 0 and piece 1
  start together; neither needs the other.
- Machines are rented Linux hosts, bare metal or VMs, from any provider. The
  control plane reaches them over SSH with a key held in a `connection`,
  installs `blokctl`, and runs each app as `blokctl serve` behind the BLOK
  router (piece 1 below). SSH is for bootstrap only: from then on the host
  runs `blokctl agent`, which keeps its desired state with a generation and
  refuses an older one (omicron's sled-agent), and `blokctl edge`. An app is
  the OCI image `blokctl deploy init` already builds, run under Podman and
  systemd; hosts are joined by WireGuard.
- It is a BLOK 3 app: JSON workflows, with nodes in Rust on the Rust worker of
  [ADR 0019](adr-0019-polyglot-local-workers.md), so the cloud runs on BLOK's
  own runtime. A node may use another language when the library it needs only
  exists there. Rust handlers may depend on crates (the slice ADR 0019
  announced); the types the control plane shares with the host agent, and its
  pure planner, are the crate `blok-cloud-core`.
- It lives in this repository (`cloud/`) and uses the official `@blok/auth`,
  `@blok/teams` and `@blok/notifications` blocks. Forge, which proved the
  registry, auth and UI ideas, becomes its first tenant and dogfood app.
- Ubicloud is a design reference only. Its code is AGPL-3.0 and this
  repository is Apache-2.0, so nothing is copied from it. omicron's MPL-2.0
  files may be reused one file at a time, keeping their license header.

### Rules for every replacement

1. **Speak the standard where a small one exists:** the S3 API, the Prometheus
   exposition format and a PromQL subset, OTLP, OIDC. Users can then mix BLOK
   pieces with the originals, and the parity suites run against both. Where
   the standard is large (AMQP, the Kafka wire protocol), BLOK offers its own
   API and trigger and does not emulate the protocol.
2. **A piece counts as a replacement only after three gates:**
   - **Parity:** a suite for the subset the piece promises, run by the local
     CI against the original and against BLOK, green on both.
   - **Benchmark:** a script in the repository runs both on the same machine
     with the same durability settings, and the table is published under
     `docs/benchmarks/`. The bar per piece is below.
   - **Operation:** a `kill -9` at any moment loses nothing that was
     acknowledged; backup and restore are tested; an upgrade by one version
     runs without downtime; the state is visible in Studio; a runbook page
     exists.
3. **A dogfood app runs on the piece for 7 days** (the Plane port or Forge)
   before the docs make it the default. The adapter to the original stays.
4. Each piece's own ADR may raise its bar. It may not drop a gate.
5. **Each piece is a module an app turns on**, the way `obs add` and
   `add block` work today, and none needs another unless the order below says
   so. What sits in the hot path (the router, object storage, metric and log
   ingest) is a Rust crate; the rest is BLOK workflows with Rust nodes.

### Order

The order follows four tests, in this priority: what the control plane needs
first, what a dogfood app uses today, what BLOK already half has, and data
risk last.

| # | Piece | Replaces | CLOUD items | Why in this place |
|---|---|---|---|---|
| 1 | TLS, routing by host, compression in `serve` | Caddy | 19 | The control plane routes apps; the Plane port proves it |
| 2 | Control plane | Fly, Cloud Run, KEDA as homes for BLOK apps | 2 | The product; every later piece is deployed by it |
| 3 | Queues | RabbitMQ | 3, 4, 5, 6 | Dispatch, leases and the `queue` trigger exist; the control plane leans on them too |
| 4 | Metrics, dashboards, alerting | Prometheus, Grafana, Alertmanager | 10, 12, 16, then 11, 13 | BLOK's own metrics first, other services' later |
| 5 | Logs and outside traces | Loki, Tempo, Jaeger | 14, 15 | Runs already have traces; TOS already uses tantivy |
| 6 | Object storage | MinIO | 18 | The Plane port needs it; its data risk waits for the tooling of pieces 4 and 5 |
| 7 | Streams | Kafka, Redpanda | 7, 8, 9 | Builds on the queue model; the highest bar |
| 8 | KV, counters, pub/sub | Redis | 17 | Realtime (WebSocket, SSE) exists |
| 9 | OIDC provider with SSO | Keycloak, Auth0 | 20 | `@blok/auth` exists |
| 10 | Secrets with rotation and audit | Vault | 21 | Connections exist |

### The bar for each piece

The numbers are proposals: each piece's own ADR fixes them before its
implementation starts, and may only raise them.

1. **Router.**
   - Parity: certificates issued and renewed through Let's Encrypt (HTTP-01),
     several apps routed by `Host`, gzip and brotli, HTTP/2, WebSocket and SSE
     passed through, static files.
   - Benchmark: requests per second and p99 against Caddy, static and proxied.
     Bar: at least 70% of Caddy's throughput, p99 at most 1.5 times Caddy's.
   - Operation: renewal without a restart; the Plane port runs without Caddy.
2. **Control plane.**
   - Parity: deploy from a git ref or an image, rolling update gated by
     `/health`, rollback, scale out and in by load, add and remove hosts.
   - Benchmark: zero failed requests during a rolling update under a constant
     load, and the time from deploy to serving, published.
   - Operation: a `kill -9` of the control plane in the middle of a deploy
     resumes it; losing a host moves its apps; the control plane upgrades
     itself through itself.
3. **Queues.**
   - Parity: publish; competing consumers; ack and nack; redelivery when a
     lease expires; dead letters after N attempts, reprocessed from Studio;
     delay; priority; per-message TTL.
   - Benchmark: durable publish-to-ack throughput and end-to-end p99 against
     RabbitMQ quorum queues. Bar: at least 50% of its throughput, p99 at most
     twice its own.
   - Operation: `kill -9` of the producer, the consumer and the server in turn
     loses no acknowledged message. Delivery is at least once, and
     `blok_idempotency` is how consumers drop duplicates.
4. **Metrics, dashboards, alerting.**
   - Parity: samples from any Prometheus endpoint, retention and downsampling;
     `rate`, `sum by` and `histogram_quantile` return the same values as
     Prometheus on the same scraped data; the BLOK overview dashboard renders
     in Studio; alert rules with `for` and labels, silences, delivery through
     the mail, notifications and webhooks blocks.
   - Benchmark: ingest rate, bytes per sample on disk and query p99 against
     Prometheus. Bar: at most twice its bytes per sample and twice its query
     p99.
   - Operation: retention enforced; a restart loses at most the last flush
     interval.
5. **Logs and outside traces.**
   - Parity: NDJSON and OTLP logs and traces ingested and searchable by label
     and by text; a trace that crosses an outside service shows whole in
     Studio.
   - Benchmark: ingest rate and query p99 against Loki. Bar: at least 50% of
     its ingest rate, query p99 at most twice its own.
   - Operation: retention and a disk cap enforced.
6. **Object storage.**
   - Parity: the S3 subset the Plane port and `@blok/storage` use: put, get,
     head, delete, ListObjectsV2, multipart upload, SigV4 presigned URLs,
     range reads. The suite runs against the MinIO fork and against BLOK.
   - Benchmark: MB/s for large objects and operations per second for small
     ones, against MinIO and Garage on the same disk. Bar: at least 70% of
     MinIO's.
   - Operation, the strictest gate: a checksum on every object, verified on
     read; a `kill -9` during an upload never leaves a readable corrupt
     object; the piece's ADR decides replication or erasure coding before it
     holds user data.
7. **Streams.**
   - Parity: append, partitions, consumer groups with committed offsets,
     replay from an offset or a time, retention by time and size, compaction
     by key.
   - Benchmark: throughput and p99 at the same durability against Kafka and
     Redpanda. The Postgres tier (CLOUD-8) publishes its numbers with no bar;
     the file-segment tier (CLOUD-9) must reach at least 50% of Kafka's
     throughput.
   - Operation: a consumer group resumes from its committed offset after a
     `kill -9`.
8. **KV, counters, pub/sub.**
   - Parity: get, set and delete with TTL, increment, publish and subscribe,
     all from a node's `ctx`.
   - Benchmark: operations per second and p99 against Redis, published. Bar:
     p99 under 1 ms for get and set from a node on the same host.
   - Operation: the piece's ADR states what survives a restart.
9. **OIDC provider.**
   - Parity: authorization code with PKCE, refresh tokens, discovery, JWKS and
     logout, proven by the OpenID Foundation conformance suite's basic OP
     profile, and single sign-on between two BLOK apps.
   - Benchmark: token endpoint throughput, published, with no bar.
   - Operation: a signing key rotates without logging anyone out.
10. **Secrets.**
    - Parity: versioned secrets, rotation without a restart, and a log of
      who read each secret, encrypted under a master key kept outside the
      database.
    - Benchmark: read latency, published, with no bar.
    - Operation: the audit log is append-only; the procedure for a lost master
      key is written down.

## Consequences

- Postgres becomes the one stateful dependency of BLOK Cloud. Its high
  availability (replicas, point-in-time restore) is the base of the platform,
  and must be documented before the control plane holds an app that matters.
- The observability modules keep generating Prometheus and Grafana files until
  pieces 4 and 5 pass their gates; then the default changes and the old output
  stays as an option.
- Each row of the order gets its own ADR, and so does the durable core
  (Phase 0). The queue model (CLOUD-3) and the log (CLOUD-7) were already
  planned that way.
- Out of scope: hypervisors and VMs of our own, Kubernetes as a dependency,
  AMQP or Kafka wire compatibility, multiple regions.
- Open, for later ADRs: where the time series and the logs are stored
  (Postgres or files of their own), and whether BLOK Cloud offers managed
  Postgres to user apps, as Ubicloud does.

## Amendments from the plan (2026-12-11)

[blok-cloud/plan.md](blok-cloud/plan.md) read the engine and designed the
control plane on top of it. It changed four points above, still Proposed:

1. **Scheduling.** The first draft spread work through `blok_dispatch`. The
   control plane needs a lease, a generation and a next time on each run
   (Ubicloud's strand), so runs schedule themselves from `blok_runs`;
   `blok_dispatch` stays the queue trigger's table.
2. **Where the control plane lives.** The first draft grew it out of Forge.
   Forge is a Bun app outside this repository, and the registry, auth and
   teams it needs exist as official blocks, so the control plane is a BLOK
   app here and Forge is its first tenant.
3. **Rust nodes.** The Rust worker allows only the standard library and
   `serde_json`; control plane nodes need an HTTP client with mTLS and
   certificate signing, so the crate slice ADR 0019 announced comes first,
   and shared types live in `blok-cloud-core`.
4. **Hosts.** SSH for bootstrap only, then a host agent with generations and
   the edge; apps as the image `deploy init` builds, under Podman and
   systemd; WireGuard between hosts. Phase 0, the durable core, comes before
   piece 2 under an ADR of its own:
   [ADR 0022](adr-0022-durable-runs-v2.md).
