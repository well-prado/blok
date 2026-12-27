# Finding a run

A customer asks about order 1042. You have the order's number, not a run's id. Say in the workflow what its runs are about, and every
run can be found by it, by its state, by when it started and by who started it.

## Tags: what a run is about

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
mkdir -p workflows/v1/orders/pay
```

```json file=workflows/v1/orders/pay/pay.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "orders/pay",
  "description": "Takes an order and waits for its payment.",
  "tags": { "order": "${request.body.order}", "city": "${request.body.city}" },
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/orders",
      "auth": { "mode": "public" },
      "body": {
        "type": "object",
        "required": ["order"],
        "properties": { "order": { "type": "integer" }, "city": { "type": "string" } }
      }
    }
  },
  "steps": [{ "name": "payment", "wait": { "event": "paid", "timeout": "2d" } }],
  "result": { "order": "${request.body.order}" }
}
```

```bash guide-test
blokctl check
blokctl dev --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done
api=http://127.0.0.1:3000/__blok/api/v1

for order in 1041 1042 1043; do
  curl -s -X POST http://127.0.0.1:3000/orders -H 'content-type: application/json' -d "{\"order\": $order, \"city\": \"Recife\"}"
done
# The history is written in the background, a moment after the answer.
sleep 1

curl -s "$api/runs?tag=order:1042&include=path" > found.json
cat found.json
grep -q '"tags":{"city":"Recife","order":"1042"}' found.json
grep -q '"number":2' found.json                 # the second run of this workflow
grep -q '"status":"waiting"' found.json         # it waits: that is no failure

curl -s "$api/runs/count?tag=city:Recife" | grep -q '"total":3'
curl -s "$api/runs?status=failed" | grep -q '"runs":\[\]'

# A filter BLOK does not know is an error, never a list of every run.
test "$(curl -s -o /dev/null -w '%{http_code}' "$api/runs?statu=failed")" = 400
kill %1
```

- A workflow has up to 8 tags. A name starts with a letter and has letters, digits, `_` and `-`.
- A tag that reads `${request.*}`, `${auth.*}` and `${env.*}` is kept when the run starts.
- A tag may read a step or a wait too: `"invoice": "${invoice.id}"`. It is kept once every step it reads ended, so a run that still works or
  waits is found by it. A run that skipped the step goes without the tag, and so does one whose `transaction` block was rolled back.
- A text, a number or a boolean is kept, up to 200 characters. A tag that reads nothing, a list or an object is left out of that run.
- **A tag is stored in clear, and people see it.** One that reads a name of blok.json `"redact"`, or `password`, `token` and the like, is
  never written, and `blokctl check` says so. Use the order's number, not the customer's document.
- Tags go away with the run. A run without a journal has them too, for as long as its history is kept.

## The list

`GET /__blok/api/v1/runs` answers `{ "runs": [..], "next": ".." }`, newest first.

| Filter | Finds the runs |
|---|---|
| `workflow` | Of this workflow id. |
| `status` | In one of these states, with commas: `status=failed,stuck`. They are the ones of [a run](studio-api.md#what-a-run-answers). |
| `sinceMs`, `untilMs` | That started at or after, and before, a time in ms since 1970. |
| `minMs` | That took at least this long, waits included. |
| `startedBy` | Started by `http`, `cron`, `queue`, `stream`, `channel`, `mcp`, `run` (another run), `runs` (a workflow that hears of failed runs), `release` (a published version), `rerun` or `cli`. With `!` before it, by anything else: `startedBy=!cron`. |
| `subject` | Started by this person: the caller's `${auth.subject}`, or who asked to run it again. |
| `parentRunId`, `retryOf` | That a run started, and that run it again. |
| `errorCode` | That ended with this error code. |
| `tag` | With this tag: `tag=order:1042`. Write it more than once to ask for several. |
| `q` | By number (`#2`), run id or the value of any tag: one box for a person to type in. |

`limit` is 50, up to 100. For the next page send `next` back as `after`: a run that starts meanwhile neither repeats nor hides another.
`include=path` adds the steps each run did, for a small drawing: `path`, `state` and `kind` (`step` or `wait`). `GET /runs/count` takes the same filters and says how many runs there are of each state.

**A schedule of every second would fill the list by itself.** `GET /runs/schedules` answers each schedule's newest `run` with how many `times` it ran
and how many `failed`, in the last `hour`, or in the `day` when that was once or never (`window`). `dayMs` is when the caller's day began. Studio shows
these beside `startedBy=!cron`.

Each run has `id`, `workflow`, `status`, `number` (its place among the runs of its workflow), `startedAtMs`, `endedAtMs`, `durationMs`,
`error`, `errorCode`, `startedBy`, `subject`, `tags`, `key`, `parentRunId`, `retryOf` and `traceId`.

A page takes a few milliseconds among a million runs, by tag, state, workflow or time, on SQLite and on Postgres. A `subject`, a `startedBy` or
an `errorCode` that few runs have is looked for run by run: add a `sinceMs` or a `workflow` on a big database.

## Many runs at once

| Request | What it does |
|---|---|
| `GET /runs/compare?a=<id>&b=<id>` | The two runs step by step, whether each step ended the same, and `partsAt`: the first step where they part. |
| `POST /runs/rerun` | Runs up to 100 ended runs again: `{ "runs": [..] }` or `{ "filter": { "status": ["failed"], .. } }`. |
| `GET /runs/rerun/<batch>` | How they went: `passed`, `failed`, `cancelled` and `open`. |
| `GET /runs/export?format=csv` | Every run the filters find, as a file (`csv` or `ndjson`). Not what they were given or returned. |
| `POST /runs/delete` | Deletes ended runs for good: `{ "runs" or "filter", "reason": ".." }`. |
| `GET /runs/deletions` | Who deleted runs, when, which, how many and why. |

In a body, `filter` takes the names of the table above, with `"status": [..]` as a list and `"tags": { "order": "1042" }`.

**Running again acts again**: a run that failed after it charged a card charges it once more, unless the step takes an idempotency key
([Running a run again](running-again.md)). A run goes again once, however often you ask; another `Idempotency-Key` header asks for one more time.

**Deleting cannot be undone.** Send `"dryRun": true` first to see how many. A run that is still open stays, and so does one whose
parent still runs, one in the dead letters of a queue, and one that answered an `Idempotency-Key` in the last 24 hours: the answer's `kept` says how
many and why. When `more` is true, ask again for the rest. To delete old runs by themselves, set `retention` in blok.json instead.

With `BLOK_JOURNAL_KEY` set, who started a run is sealed with the rest of it, so `subject` finds none. Tags are not sealed.

Under `blokctl serve` all of this asks for a token with the `blok:studio` scope.
