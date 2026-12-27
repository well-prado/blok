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
{"ok": false, "code": "sql_error" | "sql_expect_failed" | "capability_denied" | "sql_unavailable", "message": "…"}
```

- A list whose `expect` fails answers `sql_expect_failed` (ADR 0027), in every
  language; pass `expect` in the list form (`ctx.sql([{sql, params, expect: {rows: n}}])`,
  `sql([]map[string]any{...})` in Go, `Blok.Sql(JsonArray)` in C#). Every other
  database failure stays `sql_error`.

- One statement runs on its own; several run in order in one transaction
  (all or nothing).
- `params` are JSON values: string → text, integer → bigint, float → double,
  boolean → boolean, object/array → JSON text, `null` → a text-typed `NULL`
  (Postgres rejects that for a non-text column: write `NULL` in the SQL or cast
  `$3::bigint`). On Postgres a statement is prepared once per connection for
  each list of those types (they lead its text as a `/* blok:it */` comment),
  so the same text takes any JSON type in any position on a later call; before
  that (CORE-26) it kept the types of its first call and read 2.5 after 100 as
  a wrong integer.
- Rows come back as objects keyed by column name; integer, float, text and
  boolean columns map to JSON, `NULL` to `null`, blobs to byte arrays.
  On Postgres the other types arrive too: `timestamptz`, `timestamp`, `date`
  and `time` as ISO 8601 text (`"2026-12-17T12:34:56.789+00:00"`,
  `"2026-12-17"`), `numeric`, `uuid`, enums and the rest as their exact text
  (`"1234.50"`), `json`, `jsonb`, arrays and composites as JSON values. The
  `Any` driver refuses those columns, and only after the statement ran, so the
  host describes each statement once (on a connection of its own, giving up
  after 50 ms on a lock) and runs one that returns such a column as a CTE that
  casts them; a statement whose columns the driver reads runs as written. Not
  covered: a statement whose own `WITH` holds a write cannot be nested, and one
  that only a still-open transaction can see (a table it just created) cannot be
  described; both fail as before, so cast those columns in the query.
- The worker holds its slot for the whole request, so frames never interleave
  between requests. A worker writes its response only after its pending calls
  answered.

### Handler API

| Language | Call |
|---|---|
| Node.js / Bun (`.mjs`, `.js`, `.ts`) | `await ctx.sql(text, params)` → `{ rows, rowsAffected }`; `await ctx.sql([{ sql, params }, …])` → one result per statement, in one transaction |
| Python 3 (`.py`) | `ctx["sql"](text, params)` / `ctx["sql"]([{"sql": …, "params": […]}, …])` |
| Ruby (`.rb`) | `ctx["sql"].call(text, params)` / `ctx["sql"].call([{ "sql" => …, "params" => […] }, …])` |
| PHP (`.php`) | `$ctx['sql']($text, $params)` / `$ctx['sql']([['sql' => …, 'params' => […]], …])` |
| Elixir (`.ex`, `.exs`) | `Blok.sql(ctx, text, params)` / `Blok.sql(ctx, [%{"sql" => …, "params" => […]}, …])` (the older `ctx["sql"].(text, params)` works too) |
| Go (`.go`) | `blok.Sql(ctx, text, p1, p2)` → `blok.Result{Rows, RowsAffected}` / `blok.SqlBatch(ctx, []blok.Statement{{Sql: …, Params: []any{…}, Expect: …}, …})`, from `import "blokworker/blok"` (the older `ctx["sql"].(func(any, ...any) (any, error))` works too) |
| Rust (`.rs`) | `sql(text, json!([…]))` / `sql(json!([{"sql": …, "params": […]}, …]), Value::Null)`, or `sql_rows::<Row>(text, json!([…]))` for rows decoded into a serde struct (ADR 0024), from `crate::blok` |
| Swift (`.swift`) | `try sql(ctx, text, [p])` → `SqlResult` (`rows`, `rowsAffected`) / `try sqlBatch(ctx, [["sql": …, "params": […]], …])`, from `import Blok` (the older `ctx["sql"] as! (Any, [Any]) throws -> Any` works too) |
| Java / Kotlin (`.java`, `.kt`) | `Blok.sql(ctx, text, p1, p2)` → `Blok.Result` (`rows()`, `rowsAffected()`) / `Blok.sqlBatch(ctx, List.of(Blok.statement(text, p), …))`, from `import blok.Blok;` (`ctx.get("sql")`, a `BiFunction<Object, Object, Object>`, works too) |
| C# (`.cs`) | `Blok.Sql(text, p1, p2)` → `JsonNode`; `Blok.Sql(new JsonArray(new JsonObject { ["sql"] = …, ["params"] = … }, …))` → one result per statement |
| Dart (`.dart`) | `await sql(ctx, text, [p])` → `SqlResult` (`rows`, `rowsAffected`) / `await sqlBatch(ctx, [{'sql': …, 'params': […]}, …])`, from `import 'package:blok/blok.dart';` (`await ctx['sql'](text, [p])` works too) |

A failed call throws/raises the language's coded error (`BlokError`,
`Blok.Error`, `NodeError`, `BlokSqlException`, `*blok.Error`, or an error whose `code` /
`Code()` / `getCode()` is the reply's code). Left uncaught it fails the node as
an unexpected error (HTTP 500, with the database's message in the server log),
like the official blocks do; a handler that wants a business answer (a unique
email, say) catches it and fails with a code its contract declares.

The host side is language-neutral: `PersistentLocalWorker` answers the call
frame for every runtime. Each language's helper lives in its worker bootstrap
(`crates/blok-triggers/src/polyglot/shims/`), writes the frame and reads one
line; `polyglot_e2e` proves it in all ten.

### Gate

- `SqlGateway` is a port in `blok-engine` (no `sqlx` in Ring 2);
  `blok-store-sql` implements it on `SqlStore`.
- `EngineBuilder::sql(gateway)` adds a step layer that hands the gateway to a
  node's `NodeContext` only when its contract declares `effects: ["db"]`. A
  call from any other node answers `capability_denied`.
- `effects: ["db.read"]` lends the same database read-only: Postgres runs the
  node's statements on connections that start with
  `default_transaction_read_only = on`, SQLite under `PRAGMA query_only`, and a
  write fails with `sql_error`. Such a node changes nothing, so a run whose
  nodes only read needs no journal (ADR 0022).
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

On Postgres, a call with a statement that starts with `CREATE`, `ALTER` or
`DROP` runs in a transaction that first takes the advisory lock the host's own
migrate holds. Replicas creating the same table at once take turns instead of
one failing with a duplicate key in Postgres' catalog, so a handler creates
its tables with no retry.

### Blocks

- The `sql` adapter of `@blok/auth`, `billing`, `notifications`, `queue`,
  `webhooks` and `teams` ejects handlers that use `ctx.sql`, contracts with
  `effects` including `db` and no `db` connection, and workflows that bind
  none. Each handler creates its tables (`CREATE TABLE IF NOT EXISTS`, portable
  `TEXT`/`BIGINT`) once per worker (superseded by ADR 0044: blocks eject their tables as
  migrations and handlers run no DDL). `@blok/queue` writes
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
  `.blok/blocks.sqlite` are not copied; the command says so when the upgrade
  starts from a `1.x` block and that file exists. `2.1.0` drops the handlers'
  retry of that `CREATE TABLE`, which the host's lock made unneeded.
  `@blok/auth` `2.2.0`: `GET /auth/me` answers `401 unknown_user` when no user
  matches the token's subject (deleted, or a token signed elsewhere), so a
  client signs in again instead of trusting a profile that is gone.

## Consequences

- Two `serve` replicas on one Postgres share users, teams, invoices,
  notifications, webhook deliveries and jobs; a replaced container keeps them.
- `blokctl dev` without Postgres works as before, now in `.blok/dev.sqlite`.
- A node that declares `effects: ["db"]` can read and write every table of the
  project database, the run journal included. Table names are the only
  namespace (`blok_auth_users`, `blok_teams`, …).
- gRPC sidecars and WASI components do not get `ctx.sql` yet.

## Addendum (2026-12-21): `ctx.kv` on the same call frame (CLOUD-17)

ADR 0050 (BLOK Cloud repository) adds a second host capability on this protocol. A node whose
contract declares `effects: ["kv"]` (`["kv.read"]`: `get` only) may write

```
\x1e{"id": 7, "call": "kv", "op": "get" | "set" | "del" | "incr" | "publish", "key": "…", "value": …, "ttlMs": 60000, "by": 1, "fresh": false, "channel": "…", "payload": …}\n
```

and the host answers `{"id": 7, "ok": true, "value": …}` or `{"ok": false, "code": "kv_invalid" |
"kv_not_a_number" | "kv_unavailable" | "capability_denied", "message": "…"}`. The fields sit at
the frame's top level, beside `statements`, so a response frame is still read in one pass.
`EngineBuilder::kv` adds `KvCapabilityLayer`, which lends the store only to those nodes, as
`SqlCapabilityLayer` does for `db`; `blok-store-sql`'s `SqlKv` keeps the values in `blok_kv`.
Every language has the helper (Node.js, Bun and Python since CLOUD-17, the other ten since BLOK-681):
`get`, `set`, `delete`, `incr` and `publish`, in the forms of the
[languages guide](../guides/languages.md#the-key-value-store-in-each-language). A field a handler gave
in the wrong shape (`ttlMs: 1.5`) is refused with `kv_invalid`. `polyglot_kv.rs` tests the 13 languages.
