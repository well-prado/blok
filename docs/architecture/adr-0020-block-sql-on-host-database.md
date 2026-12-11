# ADR 0020: Official blocks keep their data in the project database

- Status: Accepted
- Date: 2026-12-11
- Scope: Blok 3 Rust core (`blok-engine`, `blok-store-sql`, `blok-triggers`,
  `blok-registry`, `blok-cli`)

## Context

`blokctl add block @blok/<name> --db sql` ejected Node handlers that opened
`ctx.connections.db.path`, or else `.blok/blocks.sqlite`, with `node:sqlite` /
`bun:sqlite`. The "sql" adapter therefore kept its rows in a SQLite file inside
the process's own filesystem, not in the database `blokctl serve` was given
(`--db` / `DATABASE_URL`).

Reproduced with a real SaaS app (`@blok/auth`, `@blok/teams`, Go/Python/Ruby
nodes) in Docker with two `serve` replicas on one Postgres:

- the same email logged in on replica A got `usr_94e1…` and on replica B
  `usr_81dc…`; with `allowSignup: false`, B refused A's users instead;
- a redeploy (a new container) lost every user and team.

`blokctl deploy init --target keda|cloudrun|fly` generates scalable,
replaceable deployments, so this broke the default production path.

## Options

1. **A real SQL connection per block, with a driver per language.** The
   contract declares `"db": { "provider": "postgres" | "sqlite" }` and the
   handler opens it.
2. **A host SQL capability over the worker protocol.** The handler sends a
   parameterized statement to the server process, which runs it on its own
   pool (`blok-store-sql`, the same `DATABASE_URL` as the run journal).

| | 1. Driver in the handler | 2. Host capability |
|---|---|---|
| Credentials | The database URL (with its password) is resolved into every worker process that declares `db`. | Stays in the server. The worker never sees it; `blokctl` also strips `DATABASE_URL` from the workers' environment. |
| Closed contracts | A `db` connection is just a secret: nothing ties it to `effects`. | Granted only to nodes whose contract declares `effects: ["db"]`; the engine gates it like a connection. |
| 13 languages | Bun has `Bun.sql`; Node has no Postgres client, so `pg` must ship in the image. Go, Rust, Swift, Java, Kotlin, C#, Dart, PHP, Ruby and Elixir handlers use only their standard library (ADR 0019): none has a Postgres driver, so every language needs a third-party package and its build/deploy story. | One protocol message. Each worker bootstrap gets a small helper; no package, nothing new in the image. |
| Connections to Postgres | A pool per worker process: up to `BLOK_WORKER_POOL_SIZE` × languages × replicas. | The server's one pool (10 connections), shared with the journal. |
| SQL dialect | Each handler deals with `?` vs `$1`, types, transactions per driver. | `$1, $2, …` placeholders on both SQLite and Postgres (sqlx `Any`), one result shape. |
| Dev without Postgres | Needs a second code path (`node:sqlite`) per handler. | Unchanged: `blokctl dev` and `run` use `.blok/dev.sqlite`, `--memory` an in-memory SQLite. |
| Latency | Direct. | One extra stdin/stdout round trip per statement (tens of µs on a warm worker). |

## Decision

Option 2.

### Protocol (extends ADR 0019)

While a request is in flight, the worker may write a call frame instead of the
response frame:

```
\x1e{"call": "sql", "statements": [{"sql": "SELECT … WHERE id = $1", "params": ["usr_1"]}]}\n
```

The host answers with one line on the worker's stdin:

```
{"ok": true, "results": [{"rows": [{"id": "usr_1"}], "rowsAffected": 0}]}
{"ok": false, "code": "sql_error" | "capability_denied" | "sql_unavailable", "message": "…"}
```

- One statement runs on its own; several run in order in one transaction
  (all or nothing).
- `params` are JSON values: string → text, integer → bigint, float → double,
  boolean → boolean, object/array → JSON text, `null` → a text-typed `NULL`
  (Postgres rejects that for a non-text column: write `NULL` in the SQL or cast
  `$3::bigint`).
- Rows come back as objects keyed by column name; integer, float, text and
  boolean columns map to JSON, `NULL` to `null`, blobs to byte arrays.
  Postgres types the `Any` driver does not decode (`NUMERIC`, `TIMESTAMPTZ`,
  `JSONB`, …) fail the statement: cast them in the query.
- The worker holds its slot for the whole request, so frames never interleave
  between requests. A worker writes its response only after its pending calls
  answered.

### Handler API

| Language | Call |
|---|---|
| Node.js / Bun (`.mjs`, `.js`, `.ts`) | `await ctx.sql(text, params)` → `{ rows, rowsAffected }`; `await ctx.sql([{ sql, params }, …])` → one result per statement, in one transaction |
| Python 3 (`.py`) | `ctx["sql"](text, params)` / `ctx["sql"]([{"sql": …, "params": […]}, …])` |

A failed call throws/raises an error whose `code` is the reply's code.

The host side is language-neutral (`PersistentLocalWorker`, so it already
answers polyglot workers). The helpers for Ruby, PHP, Elixir, Go, Rust, Swift,
Java, Kotlin, C# and Dart are a later slice: each is a function in that
language's bootstrap that writes the frame and reads one line.

### Gate

- `SqlGateway` is a port in `blok-engine` (no `sqlx` in Ring 2);
  `blok-store-sql` implements it on `SqlStore`.
- `EngineBuilder::sql(gateway)` adds a step layer that hands the gateway to a
  node's `NodeContext` only when its contract declares `effects: ["db"]`. A
  call from any other node answers `capability_denied`.
- The gate is a declaration check, not a sandbox: local handlers are project
  code with the server's filesystem rights. What it buys is that the database
  credential never reaches a handler process and that `effects` stays the
  truth about who touches the database.

### Where the database is

| Command | Database |
|---|---|
| `blokctl serve` | `--db` / `DATABASE_URL` (Postgres or SQLite), else `.blok/dev.sqlite` |
| `blokctl dev` | `--db`, else `.blok/dev.sqlite` |
| `blokctl run` | `.blok/dev.sqlite` |
| `--memory` | an in-memory SQLite, gone when the process exits |

### Blocks

- The `sql` adapter of `@blok/auth`, `billing`, `notifications`, `queue`,
  `webhooks` and `teams` ejects handlers that use `ctx.sql`, contracts with
  `effects` including `db` and no `db` connection, and workflows that bind
  none. Each handler creates its tables (`CREATE TABLE IF NOT EXISTS`, portable
  `TEXT`/`BIGINT`) once per worker and retries once, since two replicas
  creating the same table at once can race on Postgres. `@blok/queue` writes
  to the host's own `blok_dispatch` table, so `serve --workers` claims the jobs.
  Signup uses `INSERT … ON CONFLICT (email) DO NOTHING` and reads the row back,
  so two replicas signing up one email agree on one user.
- The `memory` adapter is unchanged (a SQLite file in `.blok/`). `drizzle`
  (auth, teams) and `nats` (queue) eject the same files as `sql`: they named
  a driver the handlers never used, so they now share the project database
  too.
- These six blocks move to `2.0.0`. `blokctl upgrade block @blok/<name>`
  rewrites an ejected `sql` block with the existing 3-way merge, keeping the
  project's own edits (for example `allowSignup: true`). Rows already in
  `.blok/blocks.sqlite` are not copied; the command says so when that file
  exists.

## Consequences

- Two `serve` replicas on one Postgres share users, teams, invoices,
  notifications, webhook deliveries and jobs; a replaced container keeps them.
- `blokctl dev` without Postgres works as before, now in `.blok/dev.sqlite`.
- A node that declares `effects: ["db"]` can read and write every table of the
  project database, the run journal included. Table names are the only
  namespace (`blok_auth_users`, `blok_teams`, …).
- gRPC sidecars and WASI components do not get `ctx.sql` yet.
