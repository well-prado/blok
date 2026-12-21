# Your own query builder, through `ctx.sql`

BLOK keeps SQL raw (ADR 0046): there is no query builder or ORM in core. Most database work needs
none either: a fixed statement goes in `queries/<name>.sql` and runs with `db/query@1` or
`db/write@1`, and `blokctl check` types its rows from the migrated database, so a step that reads
a column the query does not return fails the check.

A builder earns its place when the statement itself depends on the input: filters the caller
may or may not send, an `IN` list of any length, a sort column picked from a list. Then write a
node, and use any builder that **only renders text and parameters**: Kysely, Knex (`toSQL()`),
jOOQ (`getSQL()` / `getBindValues()`), Ecto.Query (`Repo.to_sql`), SQLAlchemy Core
(`compile()`), sea-query. The node hands what it rendered to `ctx.sql`, and the host runs it
on the project database, in the run's transaction, with its retries and its redaction. The
builder never opens a connection, a pool or a driver of its own (ADR 0020).

## An example in TypeScript with Kysely

Start an app and add the table:

```bash guide-test
blokctl init shop --runtimes runtime.bun && cd shop
```

```sql file=migrations/0001_orders.sql
CREATE TABLE orders (id TEXT PRIMARY KEY NOT NULL, merchant TEXT NOT NULL, total INTEGER NOT NULL, created_at INTEGER NOT NULL);
```

```bash guide-test requires=bun
bun add kysely@^0.29
```

Then the node. Its contract declares the package in `uses.packages` (`blokctl
check` warns about an import it does not declare) and says in `reuse` why a fixed query was not
enough:

```json file=nodes/v1/recent/recent.contract.json
{
  "id": "orders/recent@1",
  "description": "A merchant's orders over a minimum total, newest first, with a filter list built at run time.",
  "effects": [
    "db.read"
  ],
  "errors": [],
  "input": {
    "type": "object",
    "properties": {
      "merchant": {
        "type": "string"
      },
      "minTotal": {
        "type": "integer"
      },
      "ids": {
        "type": "array",
        "items": {
          "type": "string"
        }
      }
    },
    "required": [
      "merchant"
    ],
    "additionalProperties": false
  },
  "output": {
    "type": "object",
    "properties": {
      "orders": {
        "type": "array",
        "items": {
          "type": "object",
          "properties": {
            "id": {
              "type": "string"
            },
            "total": {
              "type": "integer"
            }
          },
          "required": [
            "id",
            "total"
          ],
          "additionalProperties": false
        }
      }
    },
    "required": [
      "orders"
    ],
    "additionalProperties": false
  },
  "reuse": {
    "checked": [
      "db/query@1"
    ],
    "why": "the WHERE clause depends on which filters the caller sends, which one fixed queries/*.sql cannot express"
  },
  "uses": {
    "packages": {
      "kysely": "^0.29"
    }
  }
}
```

The handler builds the query on a Kysely whose driver is `DummyDriver`, which renders and never
connects, and passes the compiled text and parameters to `ctx.sql`; `ctx.sql<Row>` types the rows:

```ts file=nodes/v1/recent/recent.ts
import { Kysely, DummyDriver, SqliteAdapter, SqliteIntrospector, SqliteQueryCompiler } from "kysely";
import type { Handler } from "../../../.blok/node";

// The builder only renders SQL text and parameters: it never connects (ADR 0020, ADR 0046).
interface Db { orders: { id: string; merchant: string; total: number; created_at: number } }
const db = new Kysely<Db>({
  dialect: {
    createAdapter: () => new SqliteAdapter(),
    createDriver: () => new DummyDriver(),
    createIntrospector: (k) => new SqliteIntrospector(k),
    createQueryCompiler: () => new SqliteQueryCompiler(),
  },
});

const execute: Handler<"orders/recent@1"> = async (input, ctx) => {
  let query = db.selectFrom("orders").select(["id", "total"]).where("merchant", "=", input.merchant);
  if (input.minTotal !== undefined) query = query.where("total", ">=", input.minTotal);
  if (input.ids?.length) query = query.where("id", "in", input.ids);
  const { sql, parameters } = query.orderBy("created_at", "desc").compile();
  const { rows } = await ctx.sql<{ id: string; total: number }>(sql, [...parameters]);
  return { orders: rows };
};
export default execute;
```

Its test runs the real handler on a fresh SQLite database with the migrations applied:

```json file=nodes/v1/recent/recent.test.json
{
  "node": "orders/recent@1",
  "setup": [
    { "sql": "INSERT INTO orders (id, merchant, total, created_at) VALUES ('o1', 'm1', 500, 1), ('o2', 'm1', 1500, 2), ('o3', 'm2', 900, 3)" }
  ],
  "cases": [
    { "name": "every order of the merchant, newest first", "input": { "merchant": "m1" }, "expect": { "output": { "orders": [{ "id": "o2", "total": 1500 }, { "id": "o1", "total": 500 }] } } },
    { "name": "a filter added at run time", "input": { "merchant": "m1", "minTotal": 1000 }, "expect": { "output": { "orders": [{ "id": "o2", "total": 1500 }] } } },
    { "name": "an IN list of any length", "input": { "merchant": "m1", "ids": ["o1", "o3"] }, "expect": { "output": { "orders": [{ "id": "o1", "total": 500 }] } } }
  ]
}
```

```bash guide-test requires=bun
blokctl check && blokctl test orders/recent
# orders/recent@1 (nodes/v1/recent/recent.test.json)
#   ok   every order of the merchant, newest first
#   ok   a filter added at run time
#   ok   an IN list of any length
# 3 passed, 0 failed, 1 test files.
```

## Rules

- Render with the dialect of the database the app runs on: `SqliteQueryCompiler` above for the
  dev database, `PostgresQueryCompiler` under `serve --db postgres://...`. A node that runs on
  both keeps to SQL both accept (as this one does), or renders with each dialect's compiler.
- Pass the rendered parameters as they are: never paste input into the text.
- A row type in a handler is yours to keep true. For a fixed statement, prefer `queries/*.sql`:
  `.blok/queries.d.ts` gives its row (`QueryRow<"orders/get">`) from the database itself.
- In Go, Rust, Java, Kotlin, Elixir, C# and the other languages that lock packages, add the
  builder with `blokctl deps add <node id> <package>` (ADR 0042).
