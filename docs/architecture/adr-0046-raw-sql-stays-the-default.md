# ADR 0046: Raw SQL stays the default; types come from the database, not a query builder

- Status: Accepted (2026-12-21, Wellington)
- Date: 2026-12-21
- Scope: `ctx.sql` (ADR 0020), `db/query@1` / `db/write@1` and `queries/*.sql` (ADR 0032),
  `blok-store-sql` (`shape.rs`), `blokctl check`
- Plane: BLOK-15 (from BETA-18)

## Context

A node reaches the project database only through `ctx.sql(text, params)` (ADR 0020), and a
workflow through `db/query@1` / `db/write@1`, whose SQL lives in `queries/<name>.sql` with `:name`
parameters checked against the step before any run (ADR 0032). Both are raw SQL. The question
left open since the beta: should BLOK also offer a query builder or an ORM, or generate types for
the SQL people already write?

What BLOK is matters here:

- **Thirteen handler languages.** `ctx.sql` is one host call shared by Node.js, Bun, Python, Go,
  Rust, Java, Kotlin, C#, PHP, Ruby, Elixir, Swift and Dart. A builder would have to exist, and
  behave the same, in each of them, or the languages would stop being equal.
- **The host runs every statement.** Transactions (`ctx.sql([...])` with `expect`, ADR 0027), the
  read-only pool for `db.read`, timeouts and tracing all sit on the host side of one call. A
  builder in the handler would still end in that call, so it adds no guarantee the host lacks.
- **Two dialects, by file.** SQLite in dev and tests, Postgres in production; a statement that
  differs ships as `NNNN_name.postgres.sql` / `.sqlite.sql` for migrations, and the few such
  queries are written per database. Builders hide the dialect until the one query they render
  wrong.
- **Agents write the code.** The reuse ladder sends every CRUD read and write to
  `db/query@1` + `queries/*.sql`; SQL is the language models know best and reviewers read
  directly, and a `.sql` file is what `blokctl check` already parses and binds.
- **What hurts today is types, not syntax.** `db/query@1` answers `rows` as untyped objects, so a
  workflow can read `${orders.rows.0.totl}` and only fail at run time, and a TypeScript handler
  types `ctx.sql` rows as `any`. The host already learns each Postgres statement's columns
  (`blok-store-sql` `Shapes`, a `describe` per statement) to read types `Any` refuses.

## Decision

1. **Raw SQL stays the only way to the database.** No query builder or ORM ships in BLOK core,
   in any language. `ctx.sql` and `queries/*.sql` with `:name` parameters remain the API, and
   the authoring rules keep sending CRUD to `db/query@1` / `db/write@1`.
2. **Types come from the database, like sqlc.** A later increment adds, behind
   `blokctl check --db <url>` (or the dev SQLite with migrations applied):
   - each `queries/<name>.sql` is described against a migrated scratch database (the same
     `describe` `Shapes` uses; SQLite through `sqlite3_column_decltype`), giving its columns,
     their types and nullability;
   - a `db/query@1` step's `rows` items get that object schema, so `${orders.rows.0.totl}` is a
     check error like any other unknown field, and `.blok/queries.d.ts` /
     `.blok/types/<lang>/` give handlers a typed row per query;
   - a query whose description fails (a dialect file, a dynamic statement) stays untyped, as
     today, never an error.
3. **A project may still use its own builder inside a handler** (Kysely, jOOQ, Ecto.Query,
   SQLAlchemy Core, ...) as long as it only renders text and parameters for `ctx.sql`: it is a
   `uses.packages` dependency like any other (ADR 0042), never a driver or a connection of its own
   (ADR 0020 still holds).

## Alternatives

- **A BLOK query builder in every language.** Thirteen implementations to keep identical, a new
  surface for agents to learn, and the dialect problem moved, not solved. Rejected.
- **An ORM with models.** Hides the statements the reuse lint, the transaction block and the
  verifier reason about, and fights migrations written in SQL. Rejected.
- **Keep raw SQL with no types.** What exists now; it leaves the run-time `rows` typos BLOK-15
  was opened for. Kept as the fallback for queries that cannot be described.

## Consequences

- Nothing changes for existing apps, blocks, recipes or catalog nodes.
- Follow-up issues (Plane BLOK-211, BLOK-212, BLOK-213): (a) describe `queries/*.sql` in `blokctl check` and type
  `db/query@1` `rows`; (b) emit per-query row types for TypeScript and the typed languages;
  (c) document "your own builder through `ctx.sql`" in the guides.

## As built (BLOK-211/212, 2026-12-21)

- `blok_store_sql::describe_queries` prepares each query (`:name` numbered to `$n`) through sqlx's
  `describe` (the `offline` feature of sqlx-core/postgres/sqlite), giving column names, a JSON type
  (Postgres times, `numeric`, `uuid` and enums as `string`, as `shape.rs` reads them; JSON and
  SQLite expressions untyped) and nullability.
- `blokctl check [--db <postgres server>]` applies the app migrations to a scratch SQLite file, or
  to a fresh Postgres database dropped afterwards, describes `queries/`, and sets the `output` of
  each `db/query@1` / `db/write@1` step that names a described query, runs on the project database
  (no `connect`) and has no `output` of its own: `rows` items are a closed object of the columns;
  a column is typed only when proved never null (a nullable type would refuse the typed inputs
  those values fill today), else any value. Only the check sees it: runs are not validated against it.
- With `--db`, a read of a field inside a `jsonb` column that may be null is a warning (BLOK-741): the
  column has no type, so the read passes and the run fails on the first null. Prove it is there, or
  type the column in the step's `output`. A column that is a `coalesce(..)` or a `jsonb_build_object(..)`
  is never null. The query declares any other one its author knows of, `-- blok:not-null <column>, ..` in
  its leading comments (BLOK-747), and `blokctl test` fails a case in which it is null.
- `.blok/queries.d.ts`: `QueryRows` / `QueryRow<"name">`, nullable columns `T | null`, for
  `ctx.sql<QueryRow<"orders/get">>(text, params)`.
- Checked on HybridPay's gateway (357 workflows, Postgres migrations, `--db`): passes, 303 query
  columns typed. Without `--db` its Postgres-only migrations do not apply on SQLite: check notes it
  and leaves rows untyped.
- Compiled languages (BLOK-215): `check` also writes `.blok/queries.json`, each query's row as a
  JSON schema (every column required, a nullable one `[type, "null"]`); committed, it lets a build
  with no database type rows. A Go, Java, Kotlin, C#, Swift or Dart node whose `effects` name `db`
  or `db.read` gets a row type per query next to `Input`/`Output` (`OrdersGetRow`, nullable columns
  optional; Go `DecodeRows[T]`), so reading a column the query does not return fails the build.
  PHP, Ruby and Elixir doc types do not carry rows yet.

