# The project database: `ctx.sql`, `db/query@1` and `db/write@1`

Every BLOK app has one database: SQLite at `.blok/dev.sqlite` under `blokctl dev` and in
`blokctl test`, Postgres under `blokctl serve --db postgres://...` (or `DATABASE_URL`). Your tables
come from numbered migrations; your steps reach them in one of three ways, in this order of
preference:

1. **`db/query@1`** (read) and **`db/write@1`** (write): a named query in `queries/<name>.sql` with
   `:name` parameters. No code at all; `blokctl check` refuses a missing query or a parameter the
   query does not have.
2. **A node with `"effects": ["db"]`** whose handler calls `ctx.sql(text, params)`, when a step must
   read and decide before it writes, or answer its own business error.
3. Never a database driver in a handler, and never `CREATE TABLE` outside a migration (ADR 0020,
   ADR 0029).

The example is in [example/](example/): `POST /notes` adds a note through a `ctx.sql` node that
refuses a duplicate title, `GET /notes` lists them through `db/query@1`.

## Tables: migrations

```bash
blokctl migrate new notes          # migrations/0001_notes.sql
blokctl migrate up                 # applies what is not applied yet (dev and serve do it at boot)
blokctl migrate status
```

```sql
-- migrations/0001_notes.sql
CREATE TABLE notes (
  id TEXT PRIMARY KEY,
  title TEXT NOT NULL,
  body TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL
);
```

Never edit a migration once it has been applied anywhere: add the next one.

## Reading with `db/query@1`

```sql
-- queries/notes/list.sql
SELECT id, title, body FROM notes ORDER BY created_at DESC LIMIT :limit
```

```json
{
  "name": "notes",
  "node": "db/query@1",
  "inputs": { "query": "notes/list", "params": { "limit": "${request.query.limit}" } },
  "output": { "type": "object", "properties": { "rows": { "type": "array", "items": { ... } } } }
}
```

The step's `"output"` types `rows`, so later steps and the `result` are checked against real
columns. `"expect": 1` reads exactly one row or fails with `sql_expect_failed` (map it to 404).

## Writing with `db/write@1`

The same, with a statement that writes. `"expect": 1` rolls the statement back and fails with
`sql_expect_failed` when another number of rows changed; a broken constraint fails with
`sql_constraint_failed` (map it to 409). Several writes that must commit together go in a
`transaction` block:

```json
{ "transaction": "order", "steps": [ { "name": "order", "node": "db/write@1", ... }, { "name": "job", "node": "queue/enqueue@1", ... } ] }
```

## `ctx.sql` in a handler

```js
// nodes/v1/add-note/add-note.mjs
export default async function execute(input, ctx) {
  const taken = await ctx.sql("SELECT id FROM notes WHERE lower(title) = lower($1)", [input.title]);
  if (taken.rows.length > 0) {
    throw Object.assign(new Error("Title taken"), { code: "title_taken" });
  }
  await ctx.sql([
    { sql: "INSERT INTO notes (id, title, body, created_at) VALUES ($1, $2, $3, $4)",
      params: [input.id, input.title, input.body ?? "", new Date().toISOString()],
      expect: { rows: 1 } },
  ]);
  return { id: input.id, title: input.title };
}
```

- Its contract declares `"effects": ["db"]` (`"db.read"` for a node that only reads: it then runs
  read-only and needs no journal) and every business error in `"errors"`.
- Parameters are `$1, $2, ...` and always bound; never build SQL from input text.
- A list of statements is one transaction; `expect: { rows: N }` on one rolls back all of them.
- Python is `ctx["sql"](...)`; every language's call is in
  [ADR 0020](../../architecture/adr-0020-block-sql-on-host-database.md).

## Testing it

`<name>.test.json` beside the contract runs the handler on a fresh SQLite with the migrations
applied. `setup` seeds rows, `expect.sql` checks what the node wrote:

```json
{ "name": "refuses a title already taken",
  "setup": [{ "sql": "INSERT INTO notes (id, title, body, created_at) VALUES ('n0', 'groceries', '', '2026-01-01')" }],
  "input": { "id": "n2", "title": "Groceries" },
  "expect": { "error": "title_taken" } }
```

```bash
cd docs/guides/ctx-sql/example
blokctl check && blokctl test && blokctl dev
curl -X POST localhost:3000/notes -H 'content-type: application/json' -d '{"title":"Groceries"}'
curl localhost:3000/notes
```

`blokctl test --db postgres://...` runs the same tests on Postgres. Another Postgres database
(a warehouse) is reached by `db/query@1` with `"connect": { "db": "<connection>" }`
([ADR 0032](../../architecture/adr-0032-other-databases-through-db-query.md)).
