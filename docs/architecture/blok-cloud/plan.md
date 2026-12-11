# BLOK Cloud: the plan

- Status: proposal for [ADR 0021](../adr-0021-blok-cloud-order-and-bar.md), which stays Proposed until the user
  accepts it. Written 2026-12-11 against commit `84214e6d`.
- Goal, in the user's words: "construir nossa própria nuvem completa de BLOK 3, totalmente compatível com o
  framework BLOK 3". Built in Rust, modular, with nodes in other languages where a library only exists there.
- Sources: the code under `crates/` (cited `path:line`), the two reference maps in this folder, ADRs 0019 and
  0020. Nothing here comes from Ubicloud's code (AGPL-3.0); its design is described only.
- The PR-sized tasks of the first two phases are in [plan-first-phases.md](plan-first-phases.md).

Sections: §1 what the engine has to gain before a control plane can stand on it; §2 the architecture; §3 the
phases, in the ADR's order; §4 the amendments this plan makes to ADR 0021; §5 the questions left open.

## The decisions in one screen

1. **Phase 0, the durable core, comes first.** BLOK's journal meets about half of the rules the control plane
   needs (§1). Runs become their own scheduler: each `blok_runs` row carries an owner, a generation, a lease
   and its next time, and `serve --workers` claims runs from that table. `blok_dispatch` stays the table of the
   `queue` trigger. Phase 0 runs in parallel with the router (phase 1), which does not need it.
2. **The control plane is a BLOK 3 app in this repository** (`cloud/`): JSON workflows, Rust nodes, the
   official `@blok/auth`, `@blok/teams` and `@blok/notifications` blocks. Its shared types and its pure
   planner are a crate, `blok-cloud-core`, that the host agent links too. Forge, which proved the registry,
   auth and UI ideas, becomes its first tenant.
3. **Hosts:** SSH only to bootstrap a machine. From then on each host runs `blokctl agent` (a desired-state
   ledger fenced by generation, as omicron's sled-agent) and `blokctl edge` (the router of phase 1), joined to
   the other hosts by WireGuard.
4. **An app is the OCI image `blokctl deploy init` already builds**, run under Podman and systemd. Images move
   between hosts by digest, agent to agent, so no registry is needed. Each app gets its own Postgres database
   and role; its connections arrive as the `BLOK_CONN_*` variables `blokctl serve` already reads.
5. **Deploys are blueprints:** a pure planner writes the next desired state of an app; it becomes the target
   only if its parent is the target; host configs carry generations; a rolling update changes one instance
   per step and waits for the host to report it healthy.
6. **The console is Studio; the API is the control plane's HTTP workflows**, so OpenAPI and MCP come for free.
7. **Each of the ten pieces is a module an app turns on** (§2.8), and each passes the three gates of ADR 0021
   and seven days of dogfood before it becomes a default.

## 1. The engine: gap analysis

### How a durable run works today

- A run is a row in `blok_runs` (`crates/blok-store-sql/src/schema.rs:7-19`). Executing it replays the
  workflow from its first entry; every step's output is memoized under its key and returned from the journal
  on replay (`crates/blok-engine/src/layers.rs:313-335`). Steps whose contract declares no effects are held in
  memory and written with the run's next durable write (`crates/blok-engine/src/deferred.rs:1-8`).
- Whoever starts a run executes it: the HTTP request, the cron tick (`run_id` `cron:<wf>:<fire_ms>`,
  `crates/blok-triggers/src/cron.rs:135`), the queue job (`job:<id>:<attempt>`,
  `crates/blok-triggers/src/queue.rs:90`), or `blokctl run --run-id`.
- `serve --workers` runs one loop per process (`crates/blok-cli/src/commands/dev.rs:351-391`) that polls every
  `--poll-ms`, 1000 by default (`crates/blok-cli/src/lib.rs:174-179`). It claims `waiting` runs whose wake-up
  time passed (`crates/blok-store-sql/src/journal.rs:283-313`) and resumes them one after another
  (`crates/blok-engine/src/engine.rs:421-437`).
- A step whose node is a workflow runs inline in the parent run, under a key prefix
  (`crates/blok-engine/src/engine.rs:900-920`). There is no child run with a lifecycle of its own.
- A step with `undo` records an undo entry once it completes (`engine.rs:812-822`,
  `journal.rs:161-218`); a failure runs the undo steps in reverse order (`engine.rs:940-965`).
- The store conformance suite proves crash replay, wait and wake-up, post-crash LIFO undo and deferred
  writes on memory, SQLite and Postgres (`crates/blok-store-memory/src/conformance.rs:524,669,832,1125`).

### Rule by rule

The rules are the table of [README.md](README.md#the-engine-what-the-control-plane-needs-from-bloks-journal).
"Task" names the Phase 0 task that closes the gap ([plan-first-phases.md](plan-first-phases.md#phase-0)).

1. **One durable run per resource, keyed by its id, signalled with no lookup.**
   - Today: the run id is whatever the caller passes. `start_run` is an upsert that turns any existing row
     back to `running` (`journal.rs:32-41`), so a second start with a resource's id reopens a finished run
     instead of refusing. There is no signal: `wait: {event}` (`crates/blok-domain/src/ir.rs:255-264`)
     schedules no time (`engine.rs:994`) and only `POST /__blok/api/runs/:id/resume`
     (`crates/blok-server/src/studio_api/runs.rs:30`) moves it on, writing `{resumed: true}` with no name and
     no payload (`engine.rs:395-398`).
   - Add: a `run_key` column with at most one unfinished run per key; starting on a busy key queues, skips or
     fails, as the caller says; signals by key or run id that carry a name and a payload; a named
     `wait: {event}` that returns the payload. Tasks P0-9, P0-10.
2. **Taking a lease is one UPDATE that bumps the attempt and pre-writes a jittered backoff; a failed step
   rolls back and that schedule is the retry.**
   - Today: runs have no lease. Claiming a wake-up is a SELECT and then a conditional UPDATE of the status,
     with no owner and no expiry (`journal.rs:283-313`). A process that dies in the middle of a run leaves it
     `running` forever: nothing scans `running` rows, and only Studio's resume button recovers it. Step
     retries loop in memory with no delay and are forgotten on a crash (`layers.rs:436-480`).
   - Add: `owner`, `generation`, `lease_until_ms`, `attempt` and `next_at_ms` on `blok_runs`; a single
     claim statement (`FOR UPDATE SKIP LOCKED` on Postgres) that also writes the backoff of the next attempt;
     claims cover crashed `running` runs whose lease expired. Tasks P0-4, P0-7.
3. **A worker stops before its lease can expire.**
   - Today: no run lease. `blok_dispatch` has a heartbeat (`crates/blok-store-sql/src/dispatch.rs:104-123`),
     but the queue worker never calls it (`queue.rs:71-124`), so a job that runs longer than its 30 s lease
     (`queue.rs:55`) is claimed a second time while the first still runs.
   - Add: a renewal task per running run at a third of the lease; when renewal fails or the lease is within a
     margin of expiry, the worker cancels the run's future and writes nothing more. No `process::exit`: the
     generation fence (rule 12) makes a late write harmless anyway. Task P0-6.
4. **A signal inserts a row and wakes the run in one statement; a nap is a compare-and-set, so a wake that
   lands mid-step is never lost.**
   - Today: `schedule_wakeup` is an unconditional UPDATE (`journal.rs:258-269`). A resume that arrives
     between the run's last step and that UPDATE is overwritten.
   - Add: `blok_run_signals`; `signal` inserts and sets `next_at_ms` to now in one statement; suspending is
     conditional on the generation and on no matching unconsumed signal. Task P0-9.
5. **Child runs, and the last child to finish wakes its parent.**
   - Today: inline sub-workflows and in-memory joins (`engine.rs:727-744,849-874`). A run has one wake-up
     slot (`wakeup_step_key`, `journal.rs:258-261`), so two branches that wait at once overwrite each other.
     The first suspended item of an `each` stops its siblings from starting (`engine.rs:855-869`).
   - Add: a system node `run/start@1` that starts a child run (own key, own lease, own journal) and either
     returns or waits for it; a child's end wakes its parent in the same transaction; every suspension point
     re-checks its own condition on replay, so the run's `next_at_ms` is the earliest of its pending targets
     and the single slot goes away. Tasks P0-8, P0-10.
6. **A deadline on reaching a step opens an alert; reaching the step resolves it.**
   - Today: nothing. A contract's `timeoutMs` bounds one call (`layers.rs:455-462`).
   - Add: `deadline` on a step; overdue deadlines raise a `run.deadline_missed` alert row that the
     notifications block can deliver; completing the step clears it. Task P0-11.
7. **The whole plan is stored before the run starts.**
   - Today: the run stores its workflow id and its redacted input (`engine.rs:536-564`); a resume runs
     whatever that workflow is now (`engine.rs:341`). Editing a workflow, or a hot reload in `dev`, changes
     the plan of runs already in flight.
   - Add: `blok_workflow_plans`, content-addressed by a hash of the IR; the run stores the hash; replay uses
     the stored plan. Task P0-3.
8. **Step events are append-only, written insert-or-ignore, and retried until durable.**
   - Today: a step row is upserted and the last write wins (`journal.rs:448-451`). There are no started or
     failed events. A failed write of the run's end is logged and dropped (`engine.rs:587-601`), leaving the
     run `running`.
   - Add: `blok_run_events` (started, succeeded, failed, suspended, undo started, finished, failed, signal
     consumed), insert-or-ignore; step rows become first-write-wins; journal writes retry with backoff until
     they land or the lease is lost. Task P0-5.
9. **Each step runs at least once; a step never re-runs once a later step has started.**
   - Today: true inside one run, because a step's output is saved before the next step starts
     (`layers.rs:326-335`). Broken across queue retries: each attempt is a new run (`job:<id>:<attempt>`,
     `queue.rs:90`), so a retried job runs every finished step again, effects included.
   - Add: one run per job across attempts (`job:<id>`). Task P0-7.
10. **Undo runs only for completed steps; a step with a partial effect gets a no-op step before it whose undo
    cleans up.**
    - Today: met. Undo entries exist only for completed steps, run in reverse, and undo steps are memoized
      under `undo:<step>` (`engine.rs:952`), so the no-op-before pattern can be written today. The gap is
      recovery: a crash during unwinding leaves the run `running` and nothing resumes the unwind.
    - Add: an `unwinding` status that the claim picks up like any other. Task P0-12.
11. **A failed undo leaves the run stuck until an operator abandons it with a reason.**
    - Today: a failed undo is logged and skipped (`engine.rs:954-963`) and the run ends `compensated`
      (`engine.rs:513-518`): a half-compensated run looks clean.
    - Add: status `stuck`, naming the undo step that failed; `POST /__blok/api/runs/:id/abandon` with a
      reason, recording who and when. Task P0-12.
12. **Every write is fenced by owner and generation.**
    - Today: runs have neither. Executions of one run at once are expected (`deferred.rs:21-22`,
      `journal.rs:420-421`). `blok_dispatch` checks `claimed_by` on complete and release
      (`dispatch.rs:125-151`), which works as an owner fence because worker ids are unique per process.
    - Add: every run write (step, event, undo, suspend, end) is conditional on `(run_id, generation)` and
      fails with `lease_lost` otherwise. Task P0-5.
13. **Step names are a contract with stored runs.**
    - Today: workflow ids carry a major version (`ir.rs:303-313`), but keys of waits, conditions, parallels
      and transactions are positional (`__wait:{idx}`, `c{idx}`, `p{idx}`, `t{idx}`,
      `engine.rs:616-651`): inserting an entry earlier in a workflow renames the keys of runs in flight.
    - Add: stored plans (rule 7) make edits safe for runs in flight; waits get optional names; `blokctl check`
      warns when a workflow whose runs are unfinished changes. Tasks P0-3, P0-8.
14. **Tests inject a failure at every step, run every action twice and every undo twice.**
    - Today: the conformance suite tests stores, not workflows.
    - Add: a fault-injection test kit in `blok-engine` and `blokctl test faults <workflow>`, plus a chaos test
      that kills `serve --workers` processes during 1,000 runs. Task P0-14.

### Gaps outside the table

- **Wake-up latency.** Polling once a second; no push. Task P0-13 adds `LISTEN/NOTIFY` on Postgres and an
  in-process notification on SQLite.
- **Throughput of the worker loop.** Due runs are resumed one at a time (`engine.rs:421-437`). Task P0-4 runs
  claimed runs concurrently, bounded by `--max-runs`.
- **Schema evolution.** Every host table is `CREATE TABLE IF NOT EXISTS` (`schema.rs:1-6`), so adding a
  column needs migrations; apps have none either (ADR 0020 handlers create their own tables). Tasks P0-1,
  and P0-2, which is BETA-15 (`blokctl migrate`) in the BETA backlog.
- **Crates in Rust handlers.** Rust handlers may use only the standard library and `serde_json`
  (`docs/architecture/adr-0019-polyglot-local-workers.md:69-70`). Control plane nodes need an HTTP client
  with mTLS, key generation and certificate signing. Task P0-15 is the slice ADR 0019 announced.
- **Reconciler cadence.** Cron has five fields, so one minute is the shortest period
  (`crates/blok-domain/src/cron.rs:1,55-60`). Reconcilers want 10 to 30 seconds. Task P0-16.

### The journal after Phase 0

New and changed tables (portable DDL, as `schema.rs` is today):

| Table | Columns | Notes |
|---|---|---|
| `blok_runs` (changed) | `+ run_key, plan_hash, parent_run_id, parent_step_key, owner, generation, lease_until_ms, next_at_ms, attempt, abandon_reason, abandoned_by`; status adds `queued`, `unwinding`, `stuck`, `abandoned` | `next_at_ms` replaces `wakeup_at_ms`/`wakeup_step_key`; partial unique index on `run_key` among unfinished runs; index on `next_at_ms` among claimable runs |
| `blok_run_events` | `run_id, seq, step_key, kind, attempt, at_ms, data_json` | append-only; unique `(run_id, step_key, kind, attempt)`, insert-or-ignore |
| `blok_run_signals` | `run_id, seq, name, payload_json, dedupe_key, created_at_ms, consumed_step_key` | unique `(run_id, dedupe_key)` |
| `blok_run_deadlines` | `run_id, step_key, due_at_ms, alerted_at_ms, cleared_at_ms` | one per step that declares `deadline` |
| `blok_workflow_plans` | `plan_hash, workflow_id, ir_json, created_at_ms` | content-addressed, insert-or-ignore |
| `blok_schema_migrations` | `scope, version, name, applied_at_ms` | scope `host` or the app's name |

`RunJournal` (`crates/blok-engine/src/ports.rs:126-181`) gains: `create_run` (insert-or-ignore, returning the
existing run), `claim_runs`, `renew`, `suspend` (compare-and-set), a `Fence { run_id, generation }` argument
on every write, `append_event`, `signal`, `take_signal`, `put_plan`/`get_plan` and `abandon`. A `WakeSource`
port carries push wake-ups. Both ports stay in `blok-engine` with no new dependency; `blok-store-sql` and
`blok-store-memory` implement them, and the conformance suite gets one test per rule.

## 2. The architecture

### 2.1 What "totally compatible with BLOK 3" means

- **An existing BLOK 3 project deploys with no file changed.** The cloud builds the image that
  `blokctl deploy init` already generates (13 languages, polyglot workers prebuilt), runs `blokctl serve` in
  it, gives it `DATABASE_URL`, `BLOK_JWT_SECRET`, `BLOK_CONN_<name>__<field>` for each connection
  (`crates/blok-cli/src/commands/engine_loader.rs:476`) and the variables `blok.json` `env` declares. Health
  is the `/health` route `serve` already has (`crates/blok-server/src/app.rs:270`); shutdown is the `SIGTERM`
  drain it already does.
- **Leaving is free.** The same image runs on Fly, Cloud Run, KEDA or Lambda through `deploy init`.
- **The cloud's own pieces are BLOK 3 code:** the control plane is a BLOK app; the hot paths (router, object
  storage, metric and log ingest) are crates inside `blokctl`; queues, streams and the OIDC provider are
  blocks and triggers; KV and secrets are capabilities a node declares, as `ctx.sql` is (ADR 0020).
- **Proven by a suite:** `cloud-compat` deploys the example apps of this repository, the Plane port and
  Forge, unchanged, and runs each one's own end-to-end tests against the deployed URL.

### 2.2 Components

| Component | Kind | Where | Role |
|---|---|---|---|
| `blok-domain`, `blok-engine`, `blok-store-sql`, `blok-store-memory` | existing crates | `crates/` | the durable core of Phase 0 |
| `blok-router` | new crate | `crates/blok-router` | TLS with an SNI table swapped atomically, ACME, proxy by `Host`, compression, static files; used by `serve` and `blokctl edge` |
| `blok-cloud-core` | new crate, pure | `crates/blok-cloud-core` | types shared by the control plane and the agent (`HostConfig`, `Blueprint`, `Inventory`), the planner, placement scoring, host command templates; no IO |
| `blok-agent` | new crate | `crates/blok-agent`, run as `blokctl agent` | on each host: config ledger, reconciler for Podman units, WireGuard and nftables, inventory, mTLS API |
| control plane | BLOK 3 app | `cloud/` (`blok.json`, `nodes/v1/<group>/…`, `workflows/v1/<group>/…`) | resources, runs, HTTP API; Rust nodes; image `ghcr.io/well-prado/blok-cloud` |
| `blokctl cloud …` | CLI | `crates/blok-cli/src/commands/cloud.rs` | client of the control plane's API |
| Cloud pages | UI | `apps/studio` | hosts, apps, releases, deploys, routes, certificates, runs |

The core rules hold: nothing new enters `blok-domain` or `blok-engine` but ports, IR fields and system nodes
written against ports; `blok-router` and `blok-agent` are adapters; no `unwrap`, `expect` or `panic` in
`src/`, 65 lines per function at most, no `process::exit` in commands (the watchdog cancels futures instead).

### 2.3 The control plane: resources and runs

The pattern is omicron's split, keyed the way Ubicloud keys strands:

- **Each operation on a resource is a run keyed by the resource's id** (`run_key = app:<id>`). A second
  operation on the same key queues behind the first, so one app never has two deploys at once. A signal by
  key reaches whichever run is open.
- **Each kind of resource has a reconciler:** a cron workflow (every 15 s with P0-16) that takes no input,
  compares desired with observed state in SQL, and starts keyed runs for what differs. It is the retry of
  last resort and works the same after a restart.
- Effects go in steps with `undo`; nondeterministic values (ids, keys, ports) are generated in their own
  steps, so a replay reuses them.

| Resource | Table | Operations (keyed runs) | Reconciler |
|---|---|---|---|
| Host | `cloud_hosts` | `hosts/bootstrap`, `hosts/drain`, `hosts/remove`, `hosts/upgrade-agent` | `hosts/reconcile`: marks a host unreachable after 60 s with no inventory, lost after 5 min; re-places its instances |
| App | `cloud_apps` | `apps/deploy`, `apps/rollback`, `apps/scale`, `apps/destroy` | `apps/reconcile`: autoscaling and drift between target blueprint and inventory |
| Release | `cloud_releases` | `releases/build` | none |
| Route (domain) | `cloud_routes` | `routes/add`, `routes/remove` | none |
| Certificate | `cloud_certs` | `certs/issue` | `certs/reconcile`: renews at two thirds of the lifetime |
| Database cluster | `cloud_db_clusters`, `cloud_app_databases` | `dbs/provision`, `dbs/drop` | none |

### 2.4 Tables of the control plane

Created by the app's migrations (P0-2), in its own Postgres database. Users, teams and memberships are the
tables of `@blok/auth` and `@blok/teams`.

| Table | Main columns |
|---|---|
| `cloud_hosts` | id, team_id, name, address, ssh_user, ssh_connection, host_key, roles (`edge`, `worker`, `builder`), state (`bootstrapping`, `ready`, `draining`, `unreachable`, `lost`, `removed`), wg_ip, wg_public_key, cpu, mem_mb, disk_gb, used_cpu, used_mem_mb, agent_version, config_generation, last_seen_at |
| `cloud_inventory` | host_id, generation_applied, instances_json, usage_json, collected_at |
| `cloud_apps` | id, team_id, name, source (`git` url, ref, path, or `image` ref), instances_min, instances_max, cpu, mem_mb, health_path, env_json, target_blueprint_id, current_release_id, state |
| `cloud_releases` | id, app_id, seq, source_sha or image digest, image_digest, blokctl_version, status, created_by, created_at |
| `cloud_blueprints` | id, app_id, parent_id, release_id, placements_json (instance → host, port), reason, created_at |
| `cloud_routes` | hostname, app_id, cert_id, redirect_http |
| `cloud_certs` | id, hostnames, not_after, chain_pem, key_sealed, acme_account, state |
| `cloud_acme_challenges` | token, key_authorization, hostname, expires_at |
| `cloud_db_clusters`, `cloud_app_databases` | cluster: id, admin_connection; app database: app_id, cluster_id, db_name, role, password_sealed |
| `cloud_app_connections` | app_id, name, fields_sealed, version |
| `cloud_tokens` | id, user_id, hash, scopes, last_used_at, expires_at (hashed, shown once) |
| `cloud_audit` | id, at, actor, action, object, data_json (append-only: the app's role has INSERT and SELECT only) |
| `cloud_keys` | purpose, epoch, wrapped_key (the envelope keys of §2.9) |

### 2.5 HTTP and CLI surface

HTTP (workflows with `http` triggers, `auth: required`, OpenAPI from `blokctl openapi`; read-only ones also
get an `mcp` trigger, so an agent can inspect the cloud):

- Hosts: `POST /v1/hosts`, `GET /v1/hosts`, `GET /v1/hosts/:id`, `POST /v1/hosts/:id/drain`,
  `DELETE /v1/hosts/:id`.
- Apps: `POST /v1/apps`, `GET /v1/apps`, `GET /v1/apps/:id`, `PATCH /v1/apps/:id` (scale, resources, env),
  `DELETE /v1/apps/:id`.
- Deploys: `POST /v1/apps/:id/deploys` (`ref` or `image`), `GET /v1/apps/:id/deploys/:deploy`,
  `POST /v1/apps/:id/rollback`.
- Domains and connections: `POST|DELETE /v1/apps/:id/domains/:hostname`,
  `PUT|DELETE /v1/apps/:id/connections/:name`.
- Logs until piece 5: `GET /v1/apps/:id/logs`, proxied from the agents.
- Agents (mTLS only): `POST /agent/v1/enroll`, `POST /agent/v1/inventory`,
  `GET /agent/v1/instances/:id/env`.

CLI, a thin client of that API:

```
blokctl cloud login --url https://cloud.example.com     # token now; device-code once piece 9 exists
blokctl cloud bootstrap --db postgres://… --host root@203.0.113.10
blokctl cloud hosts add|ls|drain|rm
blokctl cloud apps create|ls|rm
blokctl cloud deploy [--ref <git-ref> | --image <ref>]  # from the project folder; reads blok.json
blokctl cloud rollback [--to <release>]
blokctl cloud scale --min 2 --max 6
blokctl cloud domains add|rm <hostname>
blokctl cloud connections set <name> --field key=value
blokctl cloud logs [--follow]
blokctl agent install|run      # on a host; installed by bootstrap
blokctl edge --config <file>   # on a host, or in front of several apps on one machine
```

### 2.6 Hosts

- **Bootstrap** (`hosts/bootstrap`, keyed by host): record the SSH host key on first contact and refuse a
  change; install `blokctl` with `install.sh` (pinned version, SHA-256 checked), Podman, `wireguard-tools`
  and nftables; generate the agent's key on the host and sign its certificate with the control plane's CA;
  start the agent with a one-time enrollment token on stdin; wait for the `agent.enrolled` signal (deadline
  5 min); push the first `HostConfig`. Each effect has an undo. Supported in v1: Debian 12 and 13, Ubuntu
  24.04, on any provider (the operator brings a machine with SSH).
- **SSH discipline** (Ubicloud's design, our own code): commands only from frozen templates with escaped
  arguments (`blok-cloud-core`); the private key reaches `ssh` through a short-lived `ssh-agent` fed on stdin,
  never argv or a file; secrets go on stdin; one session per host at a time.
- **Agent** (`blokctl agent`): keeps `HostConfig { generation, instances, edge, wireguard, firewall }` in a
  ledger (two copies, write then rename, refuses an older generation: omicron's design; our own ~150 lines,
  because reusing omicron's `ledger/src/lib.rs` whole brings `slog`, `camino` and `dropshot`); a reconciler
  drives Podman Quadlet units toward it, every 5 s and on change; pushes inventory every 10 s with one request
  in flight (the heartbeat); answers only on its WireGuard address, over mTLS. An instance's secrets are
  fetched when it starts and written to a 0600 file on tmpfs for `--env-file`; the ledger never holds them.
- **Edge** (`blokctl edge`, phase 1): a separate unit, so an agent upgrade drops no traffic. Its config
  (routes, upstreams, certificates, ACME challenge answers) is a file the agent writes and the edge swaps
  without a restart.
- **Network:** a WireGuard mesh (one /32 per host, peers in `HostConfig`); instances listen on the host's
  WireGuard address; nftables opens 22, 80 and 443 to the world and everything else only to the mesh.
- **DNS:** the operator points domains at the edge hosts. A DNS server of our own is out of scope for v1.

### 2.7 A deploy, end to end

1. `POST /v1/apps/:id/deploys` writes the release row and starts `apps/deploy` keyed by the app.
2. `releases/build` (child run): on a builder host, the agent checks out the commit, runs `blokctl deploy
   init` in a scratch copy when the project has no Dockerfile, `podman build`s, and returns the image digest.
   An `image` source only resolves its digest.
3. The planner (`blok-cloud-core`, pure) reads the app's target, the current blueprint and the inventory and
   writes the next blueprint: one instance added or removed per step, new hosts chosen by a placement query
   (free CPU and memory, spread across hosts, capacity counters updated in the same transaction). It becomes
   the target only if its parent still is.
4. The step pushes the affected `HostConfig`s (generation + 1); target agents copy the image from a peer by
   digest and start the instance; the run waits for the inventory to report it healthy (deadline).
5. Edge configs add the new upstream; the old instance leaves the upstream list, drains, and only then gets
   `SIGTERM`. Zero failed requests follow from that order, not from retries.
6. Repeat until the blueprint matches the target. An undo re-targets the parent blueprint. A rollback is a
   deploy of an earlier release, whose image the hosts still have.

The control plane is itself an app of the cloud. `blokctl cloud bootstrap` runs the control plane on the
operator's laptop against the production Postgres, adds the first host, deploys the control plane image to
it, and exits; the deployed instance claims the runs the laptop left, as it would after any crash. Upgrading
the control plane is a deploy of its new image through itself; runs in flight keep their stored plans.

### 2.8 The ten pieces as modules

None needs another unless the order says so (ADR 0021, rule 5).

| # | Piece | Kind | How an app turns it on | State | HTTP surface | CLI |
|---|---|---|---|---|---|---|
| 1 | Router | crate `blok-router` | `blok.json` `"edge": {domains, acme}` for one app; `blokctl edge --config` for several | certificates on disk, or `blok_edge_certs` with `--db` | `/.well-known/acme-challenge/*`, Studio panel | `blokctl edge`, `blokctl edge certs` |
| 2 | Control plane | BLOK app + `blok-agent` | deploy to it with `blokctl cloud deploy` | `cloud_*` | `/v1/*`, `/agent/v1/*` | `blokctl cloud …` |
| 3 | Queues | engine + `@blok/queue` 3.x | `blokctl add block @blok/queue`; `trigger.queue` gains `topic`, `maxAttempts`, `deadLetter` | `blok_dispatch` (+ `visible_at`, `priority`, `expires_at`), `blok_dispatch_dead` | `/__blok/api/queues`, dead-letter retry | `blokctl queue ls`, `dead`, `retry` |
| 4 | Metrics, dashboards, alerts | crate `blok-tsdb` | `blokctl obs add metrics --backend blok` (also `dashboards`, `alerting`) | sample files under `.blok/tsdb/`; rules, silences, dashboards in Studio metadata | Prometheus query API subset, `/api/v1/write`, Studio dashboards | `obs add … --backend blok` |
| 5 | Logs, outside traces | crate `blok-logs` (tantivy) | `blokctl obs add logging --backend blok` (also `tracing`) | index files under `.blok/logs/`; spans next to `blok_trace_spans` | OTLP/HTTP `/v1/logs`, `/v1/traces`; search API | same |
| 6 | Object storage | crate `blok-objects` | `blok.json` `"objects": {…}`; `@blok/storage` adapter `blok` | blobs by SHA-256 on disk, metadata in Postgres | S3 subset under its own host name | `blokctl objects buckets`, `keys` |
| 7 | Streams | block `@blok/streams` + trigger `stream` | `blokctl add block @blok/streams` | `blok_stream_*` (Postgres tier), segment files (file tier) | Studio offsets and lag | `blokctl stream ls`, `offsets`, `replay` |
| 8 | KV, counters, pub/sub | capability `ctx.kv` | contract `effects: ["kv"]` | `blok_kv` + per-process cache | none (realtime hub for pub/sub) | `blokctl kv get`, `set` |
| 9 | OIDC provider | `@blok/auth` 3.x provider mode | `blokctl add block @blok/auth --provider` | `blok_oauth_clients`, `blok_oauth_codes`, `blok_oauth_keys` | discovery, `/oauth/authorize`, `/oauth/token`, JWKS, logout, device code | `blokctl auth clients add` |
| 10 | Secrets | connection store backend | `blok.json` `"connections": {"store": "db"}` | `blok_secrets`, `blok_secret_versions`, `blok_secret_reads` | Studio | `blokctl connection rotate`, `audit` |

### 2.9 Security

- **Keys:** one root key outside the database (file, environment or a KMS), HKDF per purpose and per team
  with an epoch (omicron's key manager design); a re-encryption run moves rows to a new epoch. The control
  plane needs this from phase 2a for SSH keys, the CA key and app connections; piece 10 offers the same
  store to apps.
- **Tokens** are hashed and shown once; **audit** is append-only, and a test asserts that every mutating
  route writes it (Ubicloud's rule).
- **Tenancy:** a team owns hosts and apps; roles admin, member and viewer; every workflow checks the team.
- **Isolation on a host:** each app's containers run rootless under their own Linux user, with CPU and
  memory limits, dropped capabilities and a read-only root filesystem.

## 3. Phases

Sizes: **S** 1–2 PRs, **M** 3–6, **L** 7–15, **XL** 16 or more. "Done" lists the gates of ADR 0021 for the
piece; every piece also runs its dogfood app for 7 days before the docs make it the default.

```
P0 durable core ──┬──> P2 control plane ──> P6 object storage (replicas across hosts)
P1 router ────────┘
P0 ──> P3 queues ──> P7 streams
P4 metrics/dashboards/alerts, P5 logs/traces, P8 KV, P9 OIDC: no hard dependency
P2a key store ──> P10 secrets
```

The order below is the ADR's. The graph says what may run in parallel when there are hands for it.

Each phase is tracked in the Plane project CLOUD: phase 0 is CLOUD-22, phase 1 CLOUD-19, phase 2 CLOUD-2, and
the pieces keep their CLOUD-3 to CLOUD-21 issues, each with its gates. Task numbers are in
[plan-first-phases.md](plan-first-phases.md).

### Phase 0 — Durable core (base of every piece)

- Scope: the 14 rules of §1 and the five gaps outside the table, with an ADR of its own (journal v2).
- Done: one conformance test per rule, green on memory, SQLite and Postgres in `./scripts/ci-rust-local.sh`;
  the fault kit passes on every workflow of the control plane as it lands; the chaos test (three
  `serve --workers` on one Postgres, one killed every few seconds, 1,000 runs with waits, signals and child
  runs) ends every run exactly once, re-runs no effectful step after a later one started, and loses no
  wake-up; run throughput and wake-up p99 published in `docs/benchmarks/` as the baseline.
- Depends on: nothing. Size: L (16 tasks). Backlog: new parent issue with one sub-issue per task.

### Phase 1 — Router (piece 1, CLOUD-19)

- Scope: `blok-router`: TLS, ACME (HTTP-01, TLS-ALPN-01), routing by `Host`, gzip and brotli, HTTP/2,
  WebSocket and SSE passed through, static files; `serve` with `edge` in `blok.json`; `blokctl edge`.
- Done: the parity suite runs against Caddy and the edge, green on both (with Pebble as the ACME server);
  at least 70% of Caddy's requests per second and a p99 at most 1.5 times Caddy's, static and proxied;
  renewal without a restart; an upgrade by one version without downtime; runbook; the Plane port runs without
  Caddy for 7 days.
- Depends on: nothing. Size: L (11 tasks).

### Phase 2 — Control plane (piece 2, CLOUD-2)

- 2a Foundations: ADR (control plane), `cloud/` app with `@blok/auth` and `@blok/teams`, tables, tokens,
  audit, the key store of §2.9, `blokctl cloud login`. M.
- 2b Hosts: `blok-cloud-core` types, `blok-agent` (ledger, reconciler, inventory, mTLS), `hosts/bootstrap`
  over SSH, WireGuard, nftables, edge on each host. L.
- 2c One host: releases (git or image), image copy by digest, app databases, connections, first deploy, routes
  and ACME through the control plane (challenge answers in every edge's config), logs passthrough. L.
- 2d Many hosts: planner and blueprints, placement, rolling update gated by `/health` and inventory,
  rollback, the zero-failed-requests test. L.
- 2e Scale and failure: autoscaling from instance metrics with cooldown, drain, host loss moving its apps. M.
- 2f Self-hosting: `blokctl cloud bootstrap`, the control plane deploying itself, `kill -9` of the control
  plane mid-deploy, Postgres high availability and point-in-time restore written down (ADR 0021,
  Consequences). M.
- Done: deploy from a git ref and from an image, rolling update, rollback, scale out and in by load, add and
  remove hosts (parity); zero failed requests during a rolling update under constant load and the time from
  deploy to serving, published (benchmark); a killed control plane resumes its deploy, a lost host's apps
  move, the control plane upgrades itself, state visible in Studio, runbook (operation); `cloud-compat` green;
  Forge runs on the cloud for 7 days.
- Depends on: P0, P1. Size: XL (about 35 PRs).

### Phase 3 — Queues (piece 3, CLOUD-3, 4, 5, 6)

- Scope: ADR of the queue model (CLOUD-3); `blok_dispatch` v2: claim under `SKIP LOCKED`, heartbeat used,
  `visible_at` for delay and backoff, priority, per-message TTL, max attempts, `blok_dispatch_dead`; topics
  with one row per subscription; push wake-ups; the `queue` trigger's new fields; Studio depth, rate, dead
  letters and reprocessing (CLOUD-6).
- Done: the parity list of ADR 0021 (publish, competing consumers, ack and nack, redelivery on lease expiry,
  dead letters reprocessed from Studio, delay, priority, TTL) green against RabbitMQ and BLOK; at least 50% of
  RabbitMQ quorum queues' durable throughput, p99 at most twice (CLOUD-5); `kill -9` of producer, consumer
  and server loses no acknowledged message; Forge's queue on it for 7 days.
- Depends on: P0 (P0-4, P0-6, P0-7, P0-13). Size: L.

### Phase 4 — Metrics, dashboards, alerting (piece 4, CLOUD-10, 12, 16, then 11, 13)

- Scope: ADR of storage (recommendation: compressed sample blocks and a write-ahead log on disk, metadata in
  Postgres; ADR 0021 left it open); `blok-tsdb` fed by BLOK's own `/metrics` (CLOUD-10); Studio dashboards on
  it, the BLOK overview first (CLOUD-12); rules with `for` and labels, silences, delivery through the mail,
  notifications and webhooks blocks, with Ubicloud's page model (deduplication by tag, suppression per root
  resource, auto-resolve) (CLOUD-16); scraping other services and the PromQL subset `rate`, `sum by`,
  `histogram_quantile` (CLOUD-11); Grafana JSON import (CLOUD-13).
- Done: the same values as Prometheus on the same scraped data; at most twice Prometheus' bytes per sample
  and query p99; retention enforced; a restart loses at most one flush interval; the overview renders in
  Studio; the Plane port's metrics on it for 7 days.
- Depends on: nothing hard. Size: XL.

### Phase 5 — Logs and outside traces (piece 5, CLOUD-14, 15)

- Scope: ADR of storage; `blok-logs` with NDJSON and OTLP/HTTP ingest, a tantivy index per day and team,
  search by label and text, retention and a disk cap (CLOUD-14); OTLP traces stored next to run spans and
  `traceparent` propagated by BLOK's HTTP server and client, so a trace through an outside service shows whole
  in Studio (CLOUD-15).
- Done: at least 50% of Loki's ingest rate, query p99 at most twice; retention and disk cap enforced; the
  Plane port's logs on it for 7 days.
- Depends on: nothing hard (shares Studio's query views with P4). Size: L.

### Phase 6 — Object storage (piece 6, CLOUD-18)

- Scope: ADR deciding replication or erasure coding before user data (recommendation: two or three replicas
  on distinct hosts placed by the control plane, erasure coding later); `blok-objects` with the S3 subset
  (put, get, head, delete, ListObjectsV2, multipart, SigV4 presigned URLs, range reads), blobs named by
  SHA-256 and verified on read, write then rename so a partial upload is never readable, per-consumer
  credentials issued by the control plane; `@blok/storage` adapter.
- Done: the parity suite green against the MinIO fork and BLOK; at least 70% of MinIO's MB/s and operations
  per second, Garage measured too; `kill -9` during upload never leaves a readable corrupt object; backup and
  restore tested; the Plane port's attachments on it for 7 days.
- Depends on: the tooling of P4 and P5 (the ADR's data-risk reason), P2 for replicas. Size: XL.

### Phase 7 — Streams (piece 7, CLOUD-7, 8, 9)

- Scope: ADR of the log (CLOUD-7); Postgres tier with partitions, consumer groups and committed offsets,
  replay from an offset or a time, retention by time and size, compaction by key, trigger `stream` (CLOUD-8);
  file-segment tier (CLOUD-9).
- Done: parity list of ADR 0021; the Postgres tier publishes its numbers, the file tier reaches at least 50%
  of Kafka's throughput at the same durability; a consumer group resumes from its committed offset after
  `kill -9`.
- Depends on: P3. Size: XL.

### Phase 8 — KV, counters, pub/sub (piece 8, CLOUD-17)

- Scope: ADR (what survives a restart); `ctx.kv` in every language's worker, gated by `effects: ["kv"]`
  (ADR 0020's pattern); get, set and delete with TTL, increment, publish and subscribe; Postgres table plus a
  per-process cache invalidated by `NOTIFY`.
- Done: p99 under 1 ms for get and set from a node on the same host, published against Redis.
- Depends on: nothing hard (P0-13's notifications help). Size: M.

### Phase 9 — OIDC provider (piece 9, CLOUD-20)

- Scope: ADR; `@blok/auth` provider mode: discovery, JWKS with ES256 keys, authorization code with PKCE,
  refresh tokens with rotation, logout, the device-authorization grant for `blokctl cloud login`.
- Done: the OpenID Foundation conformance suite's basic OP profile; single sign-on between two BLOK apps; a
  signing key rotates without logging anyone out; token endpoint throughput published.
- Depends on: nothing hard. Size: L.

### Phase 10 — Secrets (piece 10, CLOUD-21)

- Scope: ADR; the key store of phase 2a offered to apps as a connection store: versioned secrets, rotation
  without a restart (connections resolved per call instead of once at boot), a log of every read, the
  re-encryption run.
- Done: the audit log is append-only; rotation without a restart; read latency published; the procedure for
  a lost root key is written down.
- Depends on: P2a. Size: M.

## 4. Amendments to ADR 0021

This plan changes four points of the decision; they are written into the ADR, which stays Proposed:

1. Runs are scheduled from their own rows in `blok_runs`, not through `blok_dispatch`.
2. The control plane lives in this repository (`cloud/`) on the official blocks; Forge becomes its first
   tenant instead of its code base.
3. Rust nodes may depend on crates (ADR 0019's announced slice), and the cloud's shared types are the crate
   `blok-cloud-core`.
4. Hosts: SSH for bootstrap only, then `blokctl agent` and `blokctl edge`; apps run as the image
   `deploy init` builds, under Podman and systemd; hosts are joined by WireGuard. Phase 0, the durable core,
   gets its own ADR and comes before piece 2.

## 5. Open questions

1. **Podman** as the container runtime on hosts (recommended), or plain systemd units with every language's
   runtime installed on the host.
2. **Providers:** v1 takes any Linux machine reachable over SSH; provider APIs (Hetzner Cloud and Robot,
   reinstall, rescue) come later. Is that enough for the first dogfood?
3. **Where the first hosts come from** for the dogfood of phases 1 and 2 (Hetzner, Contabo, a machine at
   home), and which Postgres holds the control plane.
