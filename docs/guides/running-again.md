# Running a run again

A run failed because of a bug, and the bug is fixed. Or it ended well and somebody needs its work done once more. Running it
again makes a new run with the same input, linked to the first one.

| From | How |
|---|---|
| Studio or a script | `POST /__blok/api/runs/<id>/rerun`; this process starts the new run at once. |
| The terminal | `blokctl rerun <run id>`; a worker (`--workers`) takes it. |
| Many at once | `POST /__blok/api/runs/rerun` with a workflow, an error code, or both. |

To go on with a failed run from where it stopped, on the version it had, use `POST /__blok/api/runs/<id>/resume` instead.

## Example: fix the workflow and run it again

```bash guide-test
blokctl init notes --runtimes runtime.nodejs
cd notes
mkdir -p migrations queries/notes workflows/v1/notes/add workflows/v1/notes/list
```

```sql file=migrations/0001_notes.sql
CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL);
```

```sql file=queries/notes/add.sql
INSERT INTO notes (id, title) SELECT COALESCE(MAX(id), 0) + 1, :title FROM notes
```

```sql file=queries/notes/list.sql
SELECT id, title FROM notes ORDER BY id
```

This workflow has a bug: it writes the same title for everybody.

```json file=workflows/v1/notes/add/add.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "notes/add",
  "description": "Adds a note.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/notes",
      "idempotency": { "ttl": "24h" },
      "auth": { "mode": "required" },
      "errors": { "invalid_input": 400 },
      "body": { "type": "object", "required": ["title"], "properties": { "title": { "type": "string" } } }
    }
  },
  "steps": [
    {
      "name": "added",
      "node": "db/write@1",
      "inputs": { "query": "notes/add", "params": { "title": "untitled" } }
    }
  ],
  "result": { "ok": true }
}
```

```json file=workflows/v1/notes/list/list.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "notes/list",
  "description": "Lists the notes.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "GET", "path": "/notes" } },
  "steps": [{ "name": "found", "node": "db/query@1", "inputs": { "query": "notes/list" } }],
  "result": "${found.rows}"
}
```

```bash guide-test
blokctl check
blokctl dev --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done

curl -sf http://127.0.0.1:3000/notes -H 'authorization: Bearer dev:ana' -H 'idempotency-key: n1' \
  -H 'content-type: application/json' -d '{"title":"milk"}'
run=$(curl -sf http://127.0.0.1:3000/__blok/api/runs | jq -r '[.runs[] | select(.workflowId == "workflows/notes/add@1")][0].runId')
```

Fix the title. `dev` loads the new version by itself:

```bash guide-test
sed -i.bak 's/"untitled"/"${request.body.title}"/' workflows/v1/notes/add/add.json && rm workflows/v1/notes/add/add.json.bak
sleep 3

curl -sf -X POST http://127.0.0.1:3000/__blok/api/runs/$run/rerun -d '{}'
for i in $(seq 50); do
  title=$(curl -sf http://127.0.0.1:3000/notes | jq -r '.[1].title')
  if [ "$title" = milk ]; then break; fi
  sleep 0.1
done
test "$title" = milk
kill %1
```

## What it takes

```json
{ "version": "current", "fill": { "/body/password": "..." }, "dryRun": false }
```

Every field is optional.

| Field | |
|---|---|
| `version` | `current` runs the workflow the app has now; `original` the version the first run had. |
| `fill` | Values the first run no longer keeps, by their place in the input. |
| `dryRun` | Starts nothing. Answers `missing` (what to fill) and `repeats` (the steps that would act again). |

The answer is 201 with `runId`, `retryOf` and `repeats`. With an `Idempotency-Key` header, asking twice makes one run and the second answer is 200.

| Refusal | Why |
|---|---|
| `run_not_finished` (409) | It is still open. [Stop it](stopping-runs.md) first. |
| `input_not_kept` (409) | A secret is gone; `missing` says which. |
| `run_not_found` (404) | No such run, or one that was not stored. |
| `workflow_not_found` (409) | The app no longer has that workflow. |

## Many failed runs

```bash
curl -X POST https://app.example.com/__blok/api/runs/rerun -H "authorization: Bearer $TOKEN" \
  -d '{ "workflow": "workflows/orders/ship@1", "code": "upstream_unavailable", "limit": 50 }'
```

It looks at the 500 newest failed runs and starts up to `limit` of them (20 when unset, at most 100). `sinceMs` leaves out the older ones. Asking
again does not start the same ones twice, so repeat it until `reruns` comes back empty. `skipped` lists the ones that cannot run again, and why.

## Pitfalls

- **Every step runs again**, the e-mail and the charge too. Look at `repeats` before you confirm, and use `original` only to see what happened then.
- **Secrets are not kept.** Once a run ends, its password, token or card fields are gone, so BLOK asks for them. It never sends `[REDACTED]` in their place.
- **Only stored runs run again.** A run without effects, waits or undos is not stored, nor is a route whose only change is one commit, unless the route has `idempotency`.
- **It runs as the same caller.** `${auth}` is the one of the first run, even when that person lost access since.
- **The person who made the first request sees nothing.** The answer of the new run stays on the run.
