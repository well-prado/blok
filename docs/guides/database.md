# The project database: migrations, queries, `ctx.sql` and transactions

Every BLOK app has one SQL database. In development it is SQLite at
`.blok/dev.sqlite`; in production it is the database you give `blokctl serve`
(`--db postgres://...` or `DATABASE_URL`). Your tables come from migration
files, your workflows read and write them with the built-in `db/query@1` and
`db/write@1` nodes, and a node of your own reaches the same database through
`ctx.sql`. Handlers never open a database driver or a SQLite file themselves.

To change a row by hand while `blokctl dev` runs, tell the `sqlite3` program to
wait its turn: `sqlite3 -cmd '.timeout 5000' .blok/dev.sqlite "UPDATE ..."`. By
itself it does not wait: when the app is writing at that moment it answers
`database is locked`, changes nothing, and the app goes on reading the old row.

## Commands

```bash
blokctl migrate new <name>     # writes migrations/NNNN_<name>.sql
blokctl migrate status         # applied and pending files
blokctl migrate up             # applies pending files (dev and serve also do it at boot)
blokctl test                   # node tests run on a fresh SQLite with every migration applied
```

## Files

| Path | What it is |
|---|---|
| `migrations/0001_<name>.sql` | One schema change. Applied once, in order, each in its own transaction. |
| `queries/<group>/<name>.sql` | One SQL statement with `:name` parameters, run by `db/query@1` (read) or `db/write@1` (write). |
| `nodes/v1/<node>/` | A node of your own that declares `"effects": ["db"]` and calls `ctx.sql`. |

## Example: a notes API

```bash guide-test
blokctl init notes --runtimes runtime.nodejs
cd notes
blokctl migrate new notes
```

`migrate new` writes an empty file with a comment. Put the tables in it:

```sql file=migrations/0001_notes.sql
CREATE TABLE notes (
  id TEXT PRIMARY KEY,
  title TEXT NOT NULL,
  folder TEXT NOT NULL DEFAULT 'inbox',
  created_at TEXT NOT NULL
);

CREATE TABLE note_moves (
  note_id TEXT NOT NULL,
  from_folder TEXT NOT NULL,
  to_folder TEXT NOT NULL
);
```

The SQL you write should run on both SQLite and Postgres (`TEXT`, `BIGINT`,
`CAST(CURRENT_TIMESTAMP AS TEXT)`), since dev and production differ.

### Reading and writing with built-in nodes

Most data access needs no code: write the statement in `queries/` and call it.

```sql file=queries/notes/create.sql
INSERT INTO notes (id, title, created_at)
VALUES (:id, :title, CAST(CURRENT_TIMESTAMP AS TEXT))
RETURNING id, title, folder
```

```sql file=queries/notes/list.sql
SELECT id, title, folder FROM notes ORDER BY created_at, id
```

```json file=workflows/v1/create-note/create-note.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "create-note",
  "description": "Creates a note under an id the server picks.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/notes",
      "status": 201,
      "body": {
        "type": "object",
        "properties": { "title": { "type": "string", "minLength": 1 } },
        "required": ["title"],
        "additionalProperties": false
      },
      "errors": { "sql_constraint_failed": 409, "sql_expect_failed": 409, "random_unavailable": 503 }
    }
  },
  "steps": [
    { "name": "id", "node": "id/uuid@1", "inputs": { "prefix": "note_" } },
    {
      "name": "note",
      "node": "db/write@1",
      "inputs": { "query": "notes/create", "params": { "id": "${id.id}", "title": "${request.body.title}" }, "expect": 1 }
    }
  ],
  "result": "${note.rows.0}"
}
```

```json file=workflows/v1/list-notes/list-notes.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "list-notes",
  "description": "Lists every note, oldest first.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "GET", "path": "/notes" } },
  "steps": [
    { "name": "notes", "node": "db/query@1", "inputs": { "query": "notes/list" } }
  ],
  "result": { "notes": "${notes.rows}" }
}
```

The `body` schema checks the request before any step runs (422 with an error per
field), and `"expect": 1` makes `db/write@1` roll back and fail with
`sql_expect_failed` when another number of rows changes.

### A node of your own with `ctx.sql`

When a step needs logic between statements, write a node. This one moves a note
to another folder and records the move. A list given to `ctx.sql` runs as one
transaction, and `expect: { rows: 1 }` rolls the whole list back when the note
does not exist.

```bash guide-test
blokctl new node notes/move@1 --runtime nodejs
```

```json file=nodes/v1/move/move.contract.json
{
  "id": "notes/move@1",
  "description": "Moves a note to another folder and records the move, in one transaction.",
  "input": {
    "type": "object",
    "properties": { "id": { "type": "string" }, "folder": { "type": "string", "minLength": 1 } },
    "required": ["id", "folder"]
  },
  "output": {
    "type": "object",
    "properties": { "id": { "type": "string" }, "from": { "type": "string" }, "to": { "type": "string" } },
    "required": ["id", "from", "to"],
    "additionalProperties": false
  },
  "errors": ["note_not_found"],
  "effects": ["db"],
  "reuse": {
    "checked": ["db/write@1", "node search: move note folder"],
    "why": "It reads the old folder and writes two rows that must change together; db/write@1 runs one statement."
  }
}
```

```js file=nodes/v1/move/move.mjs
export default async function execute(input, ctx) {
  const { rows } = await ctx.sql("SELECT folder FROM notes WHERE id = ?", [input.id]);
  if (rows.length === 0) {
    throw Object.assign(new Error(`no note ${input.id}`), { code: "note_not_found" });
  }
  const from = rows[0].folder;
  await ctx.sql([
    { sql: "UPDATE notes SET folder = ? WHERE id = ?", params: [input.folder, input.id], expect: { rows: 1 } },
    { sql: "INSERT INTO note_moves (note_id, from_folder, to_folder) VALUES (?, ?, ?)", params: [input.id, from, input.folder] },
  ]);
  return { id: input.id, from, to: input.folder };
}
```

Its test runs on a fresh database with the migrations applied. `setup` inserts
rows first, and `expect.sql` checks what the node left behind:

```json file=nodes/v1/move/move.test.json
{
  "node": "notes/move@1",
  "setup": [
    { "sql": "INSERT INTO notes (id, title, created_at) VALUES (?, ?, ?)", "params": ["n1", "Groceries", "2026-01-01"] }
  ],
  "cases": [
    {
      "name": "moves a note and records it",
      "input": { "id": "n1", "folder": "archive" },
      "expect": {
        "output": { "id": "n1", "from": "inbox", "to": "archive" },
        "sql": [
          { "sql": "SELECT folder FROM notes WHERE id = ?", "params": ["n1"], "rows": [{ "folder": "archive" }] },
          { "sql": "SELECT to_folder FROM note_moves", "params": [], "rows": [{ "to_folder": "archive" }] }
        ]
      }
    },
    { "name": "refuses a note that does not exist", "input": { "id": "nope", "folder": "x" }, "expect": { "error": "note_not_found" } }
  ]
}
```

Wire it to a route (`blokctl init` also wrote a starter `hello` workflow and
`greet` node; you can delete them):

```json file=workflows/v1/move-note/move-note.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "move-note",
  "description": "Moves a note to another folder.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/notes/:id/move",
      "body": { "type": "object", "properties": { "folder": { "type": "string" } }, "required": ["folder"], "additionalProperties": false },
      "errors": { "note_not_found": 404 }
    }
  },
  "steps": [
    { "name": "move", "node": "notes/move@1", "inputs": { "id": "${request.params.id}", "folder": "${request.body.folder}" } }
  ],
  "result": "${move}"
}
```

Check it, run the tests, apply the migration and call the routes. `blokctl doctor
--reuse` points out that this node only runs SQL and accepts it, because the
contract's `reuse.why` says why a built-in does not fit; without a `why` it fails.

```bash guide-test
blokctl check
blokctl doctor --reuse
blokctl test
blokctl migrate up
blokctl migrate status | grep '0001_notes.sql *applied'

blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

ID=$(curl -s -X POST http://127.0.0.1:3000/notes -H 'content-type: application/json' \
  -d '{"title": "Groceries"}' | jq -r .id)
curl -s -X POST "http://127.0.0.1:3000/notes/$ID/move" -H 'content-type: application/json' \
  -d '{"folder": "archive"}' | grep '"to":"archive"'
curl -s http://127.0.0.1:3000/notes | grep '"folder":"archive"'
test "$(curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:3000/notes/nope/move \
  -H 'content-type: application/json' -d '{"folder": "x"}')" = 404
test "$(curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:3000/notes \
  -H 'content-type: application/json' -d '{}')" = 422
kill %1
```

## Transactions in a workflow

A `transaction` block runs its steps as one database transaction: either every
step's writes commit, or none do.

```json
"steps": [
  {
    "transaction": "claim",
    "steps": [
      { "name": "due", "node": "db/write@1", "inputs": { "query": "billing/claim-due" } },
      { "name": "queued", "node": "queue/enqueue@1", "each": "${due.rows}",
        "inputs": { "queue": "charge", "id": "charge:${item.id}", "payload": { "id": "${item.id}" } } }
    ]
  }
]
```

Only nodes whose `effects` are `db` or `db.read` may sit inside one, and no
`wait`: a rollback cannot take back an e-mail or an HTTP call. `blokctl check`
refuses anything else
([ADR 0027](../architecture/adr-0027-transaction-block-is-a-database-transaction.md)).
`queue/enqueue@1` writes to the same database, so a job queued inside the block
is queued only if the block commits (see the [queues guide](queues.md)).

## Pitfalls

- **Never edit a migration that ran.** `dev` and `serve` refuse to boot when an
  applied file changed. Add a new one with `blokctl migrate new`.
- **Never `CREATE TABLE` from a handler**, and never open SQLite or a Postgres
  driver in one: other replicas would not see it.
- **Declare `"effects": ["db"]`** on a node that writes (`["db.read"]` when it only
  reads). An undeclared write fails, and the effect is what makes a run durable.
- **Use `:name` parameters in `queries/`** (not `$1`), and `?` in `ctx.sql` from
  Node.js; never build SQL from strings.
- **Map `sql_constraint_failed` and `sql_expect_failed`** to a 4xx in the trigger's
  `errors`, or a duplicate key becomes a 500.
- Another Postgres database is read with `db/query@1` and a `"connect": { "db": "<name>" }`
  connection, never a driver in a handler
  ([ADR 0032](../architecture/adr-0032-other-databases-through-db-query.md)).

## Functions in Postgres

A query may call a function of your migrations. Postgres before 18 plans the body of a
`LANGUAGE sql` function again on every call, unless it can put the body in the place of the call
(inline it). For a function called often this can be most of the database's CPU: moving 22 of them to
PL/pgSQL took the route that starts an app's jobs from 236 to 618 requests per second. Postgres inlines:

- a function of one value whose body is a single `SELECT` of an expression, with no `FROM` and no
  subquery;
- a function that returns a set (`SETOF`, `TABLE`), called in a `FROM`, whose body is one `SELECT`,
  and which is `STABLE` or `IMMUTABLE` and not `STRICT`.

Neither when it has a `SET` or is `SECURITY DEFINER`, nor when its body does something its
declaration does not allow, such as an `IMMUTABLE` function that calls a `STABLE` one. Write the
others in `LANGUAGE plpgsql`, which keeps the plans of its statements for the connection:

```sql
CREATE OR REPLACE FUNCTION open_total(who text) RETURNS bigint LANGUAGE plpgsql STABLE AS $$
BEGIN
  RETURN (SELECT coalesce(sum(cents), 0) FROM orders WHERE customer_id = who AND paid_at IS NULL);
END $$;
```

`blokctl check` lists the functions your queries reach that cannot be inlined, under `SQL functions`.
It reads the text of the migrations, so it does not see the case of the declaration. One called a few
times a minute can stay as it is.

## Reference

- [ADR 0020: block SQL on the host database](../architecture/adr-0020-block-sql-on-host-database.md),
  [ADR 0027: transaction blocks](../architecture/adr-0027-transaction-block-is-a-database-transaction.md),
  [ADR 0029: app migrations and retention](../architecture/adr-0029-app-migrations-and-retention.md),
  [ADR 0032: other databases](../architecture/adr-0032-other-databases-through-db-query.md)
- [CLI reference](../reference/cli.md), [workflow reference](../reference/workflow.md),
  [contract reference](../reference/contract.md), [node test files](../reference/node-test.md),
  [versioning](../releases/versioning.md)
