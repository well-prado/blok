# BLOK Cloud: the first two phases as PRs

Companion of [plan.md](plan.md). Phase 0 (the durable core) and phase 1 (the router) start together: neither
needs the other. Each task below is one PR that passes `./scripts/ci-rust-local.sh` on its own (fmt, clippy
with `-D warnings`, tests, the Postgres stage), keeps the core rules (no `reqwest`, `axum`, `sqlx`, `wasmtime`
or `tonic` in `blok-domain` and `blok-engine`; no `unwrap`, `expect` or `panic` in `src/`; at most 65 lines per
function; no `process::exit` in commands) and updates `AGENTS.md`, `CLAUDE.md` and the skill when an authoring
rule changes.

Size per task: **S** about a day or two, **M** most of a week.

Backlog (Plane project CLOUD): phase 0 is CLOUD-22, with P0-0 to P0-16 as CLOUD-23 to CLOUD-39; phase 1 is
CLOUD-19, with P1-1 to P1-11 as CLOUD-40 to CLOUD-50; phases 2a to 2f are CLOUD-51 to CLOUD-56 under CLOUD-2; the
per-piece ADRs are CLOUD-57 (metrics), 58 (logs and traces), 59 (object storage), 60 (KV), 61 (OIDC) and 62
(secrets). P0-2 is delivered by BETA-15.

## Phase 0

Order: P0-0 first; then P0-1 → P0-3 → P0-4 → P0-5 → (P0-6, P0-7, P0-8) → P0-9 → P0-10 → (P0-11, P0-12,
P0-13); P0-14 grows with each task from P0-5 on; P0-2, P0-15 and P0-16 are independent of the rest.

### P0-0 ADR: durable runs v2 — S

- Records §1 of the plan as decisions: runs schedule themselves from `blok_runs` (lease, generation,
  next time); fencing on every write; stored plans; signals and child runs as system nodes, not IR entries;
  run keys with one open run per key; statuses `queued`, `unwinding`, `stuck`, `abandoned`; deadlines.
- Fixes the defaults the later tasks use: lease 30 s, renewal every 10 s, stop margin 5 s, backoff
  `min(2^attempt, 600) s × random(0.5..1)`, default max attempts 5 for a run, chaos test parameters.
- Done: ADR merged as Proposed and linked from ADR 0021.

### P0-1 Versioned migrations for host tables — S

- `crates/blok-store-sql/src/schema.rs` becomes an ordered list of migrations (version, name, statements);
  `blok_schema_migrations (scope, version, name, applied_at_ms)` records them with scope `host`.
- Applied at connect, inside the advisory lock the host's migrate already takes on Postgres (ADR 0020); on
  SQLite inside one transaction. Version 1 is today's DDL, so existing databases upgrade by recording it.
- Tests: fresh SQLite and Postgres; a database created by today's code upgrades and keeps its rows; two
  processes migrating at once.
- Done: every later schema change in Phase 0 is a new migration.

### P0-2 App migrations (`blokctl migrate`) — S

- The backlog already has this item in project BETA: BETA-15, "blokctl migrate: migrations versionadas da
  app" (a `migrations/` folder, a control table, applied at `serve` boot under the schema lock,
  `blokctl migrate status|up|new`). This task follows that design and only adds two things: the control table
  is `blok_schema_migrations` with scope = the app's name (P0-1's table), and `blokctl check` refuses gaps and
  edited files (a checksum column).
- Handlers keep `CREATE TABLE IF NOT EXISTS` working (ADR 0020); migrations are for changes.
- Tests: apply, re-apply (no-op), edited file refused, two replicas.
- Done: documented in `AGENTS.md`; the control plane (phase 2a) will use it.

### P0-3 Stored plans — M

- Migration: `blok_workflow_plans (plan_hash, workflow_id, ir_json, created_at_ms)`, `blok_runs.plan_hash`.
- `blok-engine`: the hash is a SHA-256 of the canonical IR JSON (computed once when the engine is built);
  `record_run_start` (`engine.rs:536-564`) stores the plan insert-or-ignore and the hash; `resume_run` and the
  wake-up path load the run's plan by hash instead of `self.workflows.get(id)` (`engine.rs:341`), keeping a
  small cache. A run with no hash (written before this task) uses the current workflow, as today.
- `RunJournal`: `put_plan`, `get_plan`; memory and SQL stores.
- `blokctl check`: warns when a workflow changes while the journal holds unfinished runs of the old hash.
- Tests (conformance): start a run that suspends, change the workflow, resume: the old plan runs; a plan
  whose node no longer exists ends `stuck` (after P0-12; until then `failed` with `plan_node_missing`).

### P0-4 Run leases and the claim — M

- Migration: `owner`, `generation`, `lease_until_ms`, `next_at_ms`, `attempt` on `blok_runs`; backfill
  `next_at_ms` from `wakeup_at_ms`; index on `next_at_ms` for claimable statuses.
- `RunJournal::claim_runs(worker, now, lease_ms, limit) -> Vec<Claim { record, generation }>`: one statement
  that picks claimable rows (`next_at_ms <= now`, lease expired or empty, status `running`, `waiting` or
  later `unwinding`), sets owner, lease, `generation + 1`, `attempt + 1`, and writes the backoff of the next
  attempt into `next_at_ms`. Postgres uses `FOR UPDATE SKIP LOCKED` inside the statement; SQLite runs the same
  logic in one transaction (one writer).
- A run started by a caller (HTTP, cron, queue) takes the lease at `create_run` time, so a crash of the
  caller leaves a row the claim will pick up when the lease expires. This closes "running forever".
- `serve --workers` (`dev.rs:351-391`): claimed runs execute concurrently, bounded by a new `--max-runs`
  (default 32), instead of one after another (`engine.rs:421-437`); `process_due_wakeups` becomes
  `process_claimed`.
- Tests: kill an engine mid-step (drop its future), advance the clock past the lease, another engine claims
  and finishes the run; two engines claiming in a loop never execute the same generation.
- Done with the renewal of P0-6's first bullet (`RunJournal::renew_lease(run_id, owner, until)`, every third
  of the lease): once a `running` run is claimable, a run longer than its lease would otherwise run twice.
  P0-5 moves the renewal onto the fence.

### P0-5 Fencing, first-write-wins steps, append-only events, durable journal writes — M

- Every write of a run takes a `Fence { run_id, generation }` and is conditional on it
  (`… WHERE run_id = $1 AND generation = $2`, or an `INSERT … SELECT … WHERE EXISTS` for step rows); a stale
  writer gets the error code `lease_lost` and stops.
- `blok_run_steps`: `ON CONFLICT DO NOTHING` instead of `DO UPDATE` (`journal.rs:448-451`); the duplicate
  handling in `step_rows` (`journal.rs:420-435`) stays for batches.
- Migration: `blok_run_events`; the journal layer writes `started` before a step with effects runs and
  `succeeded` or `failed` after; undo writes `undo_started`, `undo_finished`, `undo_failed`. Effect-free steps
  write no `started` (they ride the deferred write, `deferred.rs`).
- Journal writes retry with jittered backoff until they land or the lease is lost; `record_run_finish` no
  longer drops a failed end write (`engine.rs:587-601`).
- Studio's run view reads the events for its timeline (the API returns them with the run).
- Tests: a stale engine's step write is rejected; a duplicated step write keeps the first output; a store
  that fails the end write twice still records the end.
- Done, with two changes: a step's `succeeded` is its step row (which now records the generation and time of
  its first write), so a step costs no extra write; `list_events` returns those rows as `succeeded` events.
  The API returns the events with the run (`GET /__blok/runs/:id`); Studio's run view does not read them
  yet, because it still expects the TypeScript runner's run shape.

### P0-6 Lease renewal and the watchdog — S

- The engine renews each running run's lease every third of it (`RunJournal::renew(fence, until)`); done in
  P0-4, by owner until P0-5 adds the fence.
- When a renewal fails, or the lease is within the stop margin of expiry with no successful renewal, the
  engine cancels the run's future; a local worker already kills the process of a cancelled call
  (`crates/blok-triggers/src/local_worker.rs:391-392`). Nothing calls `process::exit`.
- The queue worker starts using `DispatchStore::heartbeat` (`dispatch.rs:104-123`) for long jobs.
- Tests: a store that stops answering renewals makes the run stop before its lease expires (fixed clock);
  a queue job longer than its lease is not claimed twice.
- Done: the stop margin is a sixth of the lease (5 s of 30 s), so short test leases keep the same shape; the
  watchdog races each renewal against it, so a renewal that never answers stops the run too. A queue job
  that loses its claim stops with `lease_lost`; a heartbeat that errors is retried at the next beat.

### P0-7 Durable retries with backoff; one run per queue job — M

- A step error that is retryable, after the in-process retries of its contract (`layers.rs:436-480`), no
  longer fails the run: the run releases its lease and the pre-written `next_at_ms` is the retry. The run
  fails (and unwinds) after its max attempts (contract `retries` for that step, else the workflow's
  `maxAttempts`, else the ADR default).
- Queue jobs: `run_id` becomes `job:<id>` for every attempt (`queue.rs:90`), so finished steps are not run
  again; the dispatch item's attempts and the run's attempts agree.
- Tests: a node failing twice then succeeding finishes with three attempts and backoff gaps that grow; a
  queue job whose second step fails once runs its first step once.
- Done, except the workflow's `maxAttempts`: the IR has no such field yet, so a run's attempts are the
  failing node's contract `retries` + 1, else 5. The caller of the failed attempt still gets its error.
  A queue job's run (`job:<id>`) is retried by the queue alone: it carries no `next_at_ms`, so the claim
  never takes it, and the queue's `max_attempts` bounds it.

### P0-8 Suspension points that re-check on replay — M

- `wait: {for}` and `wait: {until}` record their target time as a `suspended` event the first time; on
  replay they complete when the clock passed it, otherwise suspend again. A run's `next_at_ms` is the
  earliest target among its pending suspensions, computed when it suspends.
- Remove `wakeup_step_key` and the `{resumed: true}` write before replay (`engine.rs:395-398,423-426`);
  Studio's resume becomes "wake now" (sets `next_at_ms` to now).
- `WaitEntry` gains an optional `name` (`ir.rs:249-253`); a named wait's key is its name, not `__wait:{idx}`;
  the checker requires unique names and keeps refusing a wait inside a transaction (`checker.rs:445`).
- `each`: a suspended item no longer stops its siblings from starting (`engine.rs:855-869`); the step
  suspends once every item has either finished or suspended.
- Tests: two parallel branches waiting different durations both resume at their own time; an `each` of
  five items that all suspend starts all five.
- Done. A wait's target is its step row (`{"until": ms}`), not a separate event. The `wakeup_step_key`
  column stays: a run suspended before this change gets its old target from it on resume, and no
  migration is needed. A manual resume (Studio, `resume_run`) runs the run at once and re-checks its
  waits, so it no longer skips a pending wait. In `parallel`, a branch's wait is keyed by the branch's
  position. The generated `project-workflow.schema.json` still does not describe `wait`.

### P0-9 Run keys, signals and event waits — M

- Migration: `run_key` with a partial unique index among unfinished runs; `blok_run_signals`.
- `RunJournal::signal(target, name, payload, dedupe_key)`: inserts the signal and sets `next_at_ms` to now
  in one statement; `target` is a run id or a key (resolved to the open run in the same statement).
  `take_signal(fence, name)` consumes the oldest unconsumed one.
- Suspending becomes a compare-and-set: it fails, and the run continues, when a matching signal arrived.
- `wait: {event: "<name>", timeout?: "10m"}` takes the signal; its output is `{payload, at}`, readable as
  `${<waitName>.payload}`; a timeout fails the wait with `wait_timeout`, which `onError` can handle.
- System node `run/signal@1` (in `blok-engine`, written against the port): input `{run | key, name, payload}`,
  effect `run`; its dedupe key is the calling run and step, so a replay never signals twice.
- HTTP: `POST /__blok/api/runs/:id/signals/:name` and `POST /__blok/api/keys/:key/signals/:name` (auth
  required in `serve`).
- Tests: a signal sent mid-step is not lost; a duplicated signal from a replayed step is ignored; a signal by
  key reaches the open run.
- Done, with these differences:
  - `signal` and the suspension's compare-and-set are short transactions, not single statements.
    `signal` holds the run's row while it inserts, so a suspension in flight sees it.
  - When a suspension finds its signal already there, the run wakes at once through the claim
    (`next_at_ms` = now) rather than continuing in the same call: the caller still gets `202 suspended`.
  - The signal a wait took is marked with the wait's key (`taken_by`), so a replay reads the same one;
    no `signal_consumed` event is written.
  - A run gets its key from `CallOptions.run_key`; no trigger sets it yet (P0-10 brings `run/start@1`).
    A second unfinished run on a key fails with `run_key_busy`.
  - `wait_timeout` fails the run (a parent step's `onError` sees it when the wait is in a child
    workflow); a wait has no `onError` of its own.

### P0-10 Child runs and per-key queueing — M

- Migration: `parent_run_id`, `parent_step_key`; status `queued`.
- System node `run/start@1`: input `{workflow, key?, input, wait: true|false, onBusy: "queue"|"skip"|"fail"}`.
  It creates the child insert-or-ignore (its id derives from the parent run and step, so a replay finds it);
  with `wait: false` it returns `{runId, status}` at once; with `wait: true` it returns the child's output
  when the child completed, fails with the child's error when it failed, and otherwise suspends the parent.
- A child's end, in the same transaction, sets the parent's `next_at_ms` to now when the parent waits on it.
- A run created on a busy key with `onBusy: queue` is `queued`; the end of the open run on that key wakes the
  oldest queued one in the same transaction.
- The checker validates `run/start@1` inputs against the target workflow's request shape.
- Tests: fan out ten children with `each` and `concurrency: 10`, crash the parent's engine, everything ends
  once; a second deploy on the same key waits for the first.

### P0-11 Deadlines — S

- `Step.deadline` (`ir.rs:204-223`): a duration. Reaching the step records `blok_run_deadlines` with its due
  time; finishing it clears the row.
- The worker loop scans overdue rows (`alerted_at_ms IS NULL`), marks them and emits `run.deadline_missed`
  (a span and a log line now; a notification when the project has `@blok/notifications`). A late finish
  records a `deadline_resolved` event.
- Tests: an overdue step alerts once, its completion resolves it.

### P0-12 Stuck, abandon, resumable unwinding — S

- Status `unwinding` while undo steps run, so a crash mid-unwind is claimed and resumed; a failing undo ends
  the run `stuck` with the step in `error_text` and an `undo_failed` event (instead of `compensated`,
  `engine.rs:513-518`).
- `POST /__blok/api/runs/:id/abandon {reason}` and a Studio button: status `abandoned`, `abandon_reason`,
  `abandoned_by` (the principal), time; only `stuck` or `failed` runs.
- Tests: crash during the second of three undos, the claim finishes the unwind; a failing undo yields
  `stuck`; abandon records the reason.

### P0-13 Push wake-ups — S

- Port `WakeSource` in `blok-engine`; Postgres implementation in `blok-store-sql` with `LISTEN blok_wake`, and
  `pg_notify` from `create_run`, `signal`, child ends and suspends with a near target; SQLite implementation
  in process.
- The worker loop waits on the wake source or the poll period, whichever comes first.
- Benchmark: signal-to-resume p50 and p99 on Postgres, before and after, in `docs/benchmarks/engine-durable.md`.

### P0-14 Fault-injection kit and chaos test — M

- `blok_engine::testkit::FaultPlan`: fail after step *k*; run step *k* twice; run undo *k* twice; lose the
  lease before step *k*. `run_with_faults(engine, workflow, input)` runs every plan against a memory store and
  asserts each run ends once, effectful steps never re-run after a later step started (an effects ledger node
  records calls), and no `undo_failed` exists (omicron's three harnesses, written for BLOK).
- `blokctl test faults <workflow-id> --input '{…}'` runs it on a project's workflow (a mode of the
  `blokctl test` that BETA-19 brings).
- `crates/blok-cli/tests/chaos_durable.rs` (opt-in, stage 7 of the local CI): three `serve --workers` on one
  Postgres, 1,000 runs mixing waits, signals and child runs, one process killed with `SIGKILL` every few
  seconds and restarted.

### P0-15 Crates in Rust handlers — M

- The slice ADR 0019 announced: `blok.json` `runtimes.enabled["runtime.rust"].dependencies` (Cargo syntax,
  path dependencies allowed) is merged into the generated worker's `Cargo.toml` under `.blok/build/rust/`;
  `nodes/rust.lock` is the committed lockfile; the build fingerprint includes both.
- `blokctl deploy init` vendors the crates in the Rust build stage, so the image builds offline in CI.
- Tests: a handler using `ureq` builds and runs in `polyglot_e2e`; a changed lockfile rebuilds; an unchanged
  project does not.

### P0-16 Six-field cron — S

- `crates/blok-domain/src/cron.rs` accepts an optional seconds field (six fields); five-field expressions keep
  their meaning; the scheduler's window logic (`cron.rs` in `blok-triggers`) handles sub-minute ticks without
  firing twice across replicas (the lease key includes the second).
- Tests: `*/15 * * * * *` fires four times a minute across two replicas sharing a store.

## Phase 1

Order: P1-1, then P1-2 → P1-3 → P1-4 → P1-7; P1-5 and P1-6 after P1-2; P1-8 to P1-11 at the end.

### P1-1 ADR: the router — S

- Decides: `hyper` 1 with `hyper-util` for the proxy and `axum`'s existing stack for `serve`; `rustls` with a
  `ResolvesServerCert` over an `ArcSwap` table (omicron's external endpoints design, our own code); the ACME
  client (`instant-acme`, Apache-2.0, or our own over `reqwest` and `rcgen`); how certificates are stored
  (files with 0600 keys, or `blok_edge_certs` when the edge has a database); the config file format; whether
  omicron's `certificates/src/lib.rs` is reused (it is built on openssl, so the recommendation is to write
  the same checks on `rustls-pki-types` and `x509-parser`).
- Restates the bar of ADR 0021 for piece 1 and may raise it.

### P1-2 `blok-router`: proxy by host — M

- New crate `crates/blok-router` (an adapter; nothing from it enters the engine). A route table
  (`hostname → upstreams, options`) behind `ArcSwap`; HTTP/1.1 and HTTP/2 to clients; upstream pool with
  connect and idle timeouts, round robin, passive health (an upstream that refuses is skipped for a few
  seconds); `X-Forwarded-For`, `-Proto`, `-Host`; WebSocket upgrade passed through; SSE and other streamed
  bodies never buffered; request size limits.
- Tests: three apps routed by `Host`; a WebSocket echo; an SSE stream delivers events as they come; an
  unknown host gets 421 or a configured default.

### P1-3 TLS termination — M

- `rustls` server with the SNI resolver reading the swapped table; ALPN `h2` and `http/1.1`; an uploaded
  certificate is validated (key matches, names cover the host, not expired, server-auth purpose) before it
  enters the table; keys stored 0600.
- `:80` redirects to `:443` except ACME challenges.
- Tests: two hostnames with two certificates on one port; a bad certificate is refused at load with the
  reason; swapping the table mid-connection keeps existing connections.

### P1-4 ACME: HTTP-01 and TLS-ALPN-01, renewal without restart — M

- Account key created once; an order per hostname set; HTTP-01 answered by the proxy, TLS-ALPN-01 by the TLS
  resolver; a challenge store trait (in memory for one process; the control plane later gives one backed by
  its database and pushed to every edge).
- Renewal at two thirds of the lifetime (ARI when the CA offers it), with backoff on errors; the new
  certificate enters the table without a restart.
- The local CI runs Pebble (Let's Encrypt's test CA) in Docker with short-lived certificates.
- Tests: issue, forced renewal, CA down then back.

### P1-5 Compression — S

- gzip and brotli (zstd if cheap) on proxied and static responses, by `Accept-Encoding`, skipping bodies that
  are already compressed, small, or `text/event-stream`.
- Tests: each encoding, the skips, a streamed body stays streamed.

### P1-6 Static files — S

- A directory per route: `ETag` and `Last-Modified`, `Range`, precompressed `.br` and `.gz` siblings, an
  optional SPA fallback to `index.html` (the Plane web app needs it), no directory listing.
- Tests: range reads, 304s, the fallback, path traversal refused.

### P1-7 Into `blokctl`: `edge` in `blok.json` and `blokctl edge` — M

- `blok.json` `"edge": {"domains": [...], "acme": {"email": ..., "directory": ...}, "static": {...}}` makes
  `serve` listen on `:443` and `:80` in front of itself.
- `blokctl edge --config edge.json` serves several apps from one process (the Plane port's web and API);
  the file is watched and swapped atomically; invalid files are refused with the reason and the old table
  kept.
- Studio panel: routes, upstream health, certificates and their expiry.
- `blokctl check` validates the `edge` section; `AGENTS.md` and `CLAUDE.md` document it.

### P1-8 Parity suite against Caddy — M

- `tests/edge_parity/`: one scenario run against Caddy and against `blokctl edge`, in Docker, as a stage of
  `./scripts/ci-rust-local.sh`: three apps by host, TLS through Pebble, a forced renewal, gzip and brotli,
  HTTP/2, a WebSocket echo, an SSE stream, static files with ranges.
- Done: green on both.

### P1-9 Benchmark against Caddy — S

- `scripts/bench/edge-vs-caddy.sh` with `oha`, on one Linux machine, static and proxied, HTTP/1.1 and
  HTTP/2, same TLS settings; the table in `docs/benchmarks/edge-vs-caddy.md`.
- Done: at least 70% of Caddy's requests per second and a p99 at most 1.5 times Caddy's, or a written reason
  and a follow-up before the piece counts.

### P1-10 Operation — M

- Upgrade without downtime: the new process binds with `SO_REUSEPORT`, the old one stops accepting and drains;
  a test runs a constant load across the swap with zero failed requests.
- `kill -9` loses nothing acknowledged: certificates and the account key are written (and fsynced) before
  they are used; restart serves from disk.
- Backup and restore: the certificate store and config, tested.
- Runbook `docs/runbooks/edge.md`.

### P1-11 Dogfood: the Plane port without Caddy — S

- Replace Caddy in front of the Plane port with `blokctl edge`; run 7 days; record incidents and numbers on
  CLOUD-19. The adapter back to Caddy stays documented.
