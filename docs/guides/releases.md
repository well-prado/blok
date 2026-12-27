# Something to do once per published version

A new version often needs one job done: sync the products with the payment provider, fill a new column, warm a cache, tell the team. A workflow
with a `release` trigger runs once for each version you publish, however many replicas start.

| Use | When |
|---|---|
| `release` | It uses your nodes, may take minutes, may fail and be tried again, and the app can answer meanwhile. |
| A [migration](database.md) | The app cannot answer without it: a table, a column. It is SQL and runs before `/ready`. |
| A `cron` | It has to happen by the clock, not by the version. |

## Example: the prices of a new version

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
mkdir -p migrations queries/plans workflows/v1/plans/{sync,list}
```

```sql file=migrations/0001_plans.sql
CREATE TABLE plans (id TEXT PRIMARY KEY, cents INTEGER NOT NULL, version TEXT NOT NULL);
```

```sql file=queries/plans/put.sql
INSERT INTO plans (id, cents, version) VALUES (:id, :cents, :version)
ON CONFLICT (id) DO UPDATE SET cents = excluded.cents, version = excluded.version
```

```sql file=queries/plans/list.sql
SELECT id, cents, version FROM plans ORDER BY id
```

```json file=workflows/v1/plans/sync/sync.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "plans/sync",
  "description": "Writes this version's plans.",
  "version": "1.0.0",
  "trigger": { "release": {} },
  "steps": [
    {
      "name": "put",
      "node": "db/write@1",
      "inputs": {
        "query": "plans/put",
        "params": { "id": "pro", "cents": 9900, "version": "${request.body.version}" }
      }
    }
  ],
  "result": { "ok": true }
}
```

```json file=workflows/v1/plans/list/list.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "plans/list",
  "description": "Lists the plans.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "GET", "path": "/plans" } },
  "steps": [{ "name": "found", "node": "db/query@1", "inputs": { "query": "plans/list" } }],
  "result": "${found.rows}"
}
```

It runs under `blokctl serve --workers`, the command of production:

```bash guide-test
blokctl check
export BLOK_JWT_SECRET=a-long-secret-only-for-this-example
serve() { blokctl serve --workers --port 3000 --db 'sqlite://shop.sqlite?mode=rwc' >> serve.log 2>&1 & }
cents() {
  for i in $(seq 100); do
    if curl -sf http://127.0.0.1:3000/plans | grep -q "\"cents\":$1"; then return 0; fi
    sleep 0.1
  done
  return 1
}

serve
cents 9900
kill $!; wait $! || true

# A new version: other files.
sed -i.bak 's/9900/12900/' workflows/v1/plans/sync/sync.json
serve
cents 12900
kill $!
```

`dev` does not run it. While you write one, run it by hand:
`blokctl run workflows/plans/sync@1 --input '{"body":{"version":"test","previous":null}}'`.

## What a version is

The files your app is made of: `blok.json`, `blok.lock`, and the folders `nodes`, `workflows`, `queries`, `schemas`, `templates`, `migrations`, `locks`
and `client`. So:

- **The same files published again run nothing**: a restart, a changed variable, one more replica.
- **Going back to an older version runs nothing** either: it ran already.
- A new README changes nothing. A new node does, even one the workflow does not use.

`${request.body}` is `{ version, previous }`: a short code of the files, and the one that ran before it (null the first time).

## Good to know

- **The app answers meanwhile.** `/ready` does not wait for it. If a request must find the work done, use a migration.
- **It is a durable run.** It is tried again as any other, survives a restart, and Studio shows it, started by `release`. If it fails for good, publishing the
  same files again does not repeat it: [run it again](running-again.md) from Studio, or fix it and publish.
- **Two replicas start it once**, and one works on it. It needs a worker: an app served without `--workers` never runs it.
- **During a rolling publish the old version still answers some requests.** Write what both can read.
- `BLOK_CRONS=off` turns it off with the crons, for a second copy of the app that must not act.
