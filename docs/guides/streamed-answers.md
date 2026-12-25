# Answers that arrive in pieces

A route with `stream` sends its answer while its workflow still works: the text of a model as it is written, the parts of
a long export, what the server is doing now. The browser reads `text/event-stream` or lines of JSON.

It is for the answer to one request. For news about things that change later, use a [live route](live-routes.md).

Three things make it work:

1. a node declares `writes` in its contract, the shape of one piece, and calls `ctx.write(piece)` while it works;
2. its step has a `stream`, which says what each piece is on the wire;
3. the route's trigger has a `stream`.

## Example: a text word by word

```bash guide-test
blokctl init answers --runtimes runtime.nodejs
cd answers
mkdir -p nodes/v1/text/tell workflows/v1/answers/tell
```

```json file=nodes/v1/text/tell/tell.contract.json
{
  "id": "text/tell@1",
  "description": "Tells a text one word after the other, the way a model does.",
  "input": {
    "type": "object",
    "additionalProperties": false,
    "required": ["about"],
    "properties": { "about": { "type": "string", "minLength": 1 } }
  },
  "output": {
    "type": "object",
    "additionalProperties": false,
    "required": ["text"],
    "properties": { "text": { "type": "string" } }
  },
  "writes": {
    "type": "object",
    "additionalProperties": false,
    "required": ["text"],
    "properties": { "text": { "type": "string" } }
  },
  "errors": ["too_busy"],
  "errorMeanings": { "too_busy": "The teller takes no more questions now." },
  "effects": [],
  "reuse": { "checked": ["ai/generate@1"], "why": "An example that needs no account." }
}
```

`ctx.write` is there only while a caller listens, so test for it, and return the whole output either way: the same node then
works in a queue, in a test and behind an ordinary route.

```js file=nodes/v1/text/tell/tell.mjs
export default async function execute({ about }, ctx) {
  if (about === "everything") throw Object.assign(new Error("Too many questions."), { code: "too_busy" });
  const words = ["All", "about", `${about}.`];
  for (const [i, word] of words.entries()) {
    await ctx.write?.({ text: i ? ` ${word}` : word });
  }
  return { text: words.join(" ") };
}
```

In Python it is `ctx["write"]`, which is `None` when nobody listens. The other languages have no `ctx.write`: put an
`answer/write@1` step before and after theirs.

```json file=nodes/v1/text/tell/tell.test.json
{
  "node": "text/tell@1",
  "cases": [
    {
      "name": "writes each word, then returns the whole text",
      "input": { "about": "tea" },
      "expect": {
        "written": [{ "text": "All" }, { "text": " about" }, { "text": " tea." }],
        "output": { "text": "All about tea." }
      }
    },
    { "name": "works when nobody listens", "input": { "about": "tea" }, "expect": { "output": { "text": "All about tea." } } },
    { "name": "says when it is busy", "input": { "about": "everything" }, "expect": { "error": "too_busy" } }
  ]
}
```

```json file=workflows/v1/answers/tell/tell.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "answers/tell",
  "description": "Tells the caller about something, word by word.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/answers",
      "stream": { "as": "sse" },
      "errors": { "too_busy": 429 },
      "body": {
        "type": "object",
        "required": ["about"],
        "properties": { "about": { "type": "string", "minLength": 1 } }
      }
    }
  },
  "steps": [
    {
      "name": "told",
      "node": "text/tell@1",
      "inputs": { "about": "${request.body.about}" },
      "stream": { "event": "delta", "data": { "text": "${chunk.text}" } }
    }
  ],
  "result": { "events": [{ "event": "done", "data": { "text": "${told.text}" } }] }
}
```

```bash guide-test
blokctl check
blokctl test
blokctl dev --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done

ask() { curl -sN http://127.0.0.1:3000/answers -H 'content-type: application/json' -d "$1"; }
ask '{"about": "tea"}' > answer.txt
cat answer.txt
test "$(grep -c '^event: delta' answer.txt)" = 3
grep -q '^data: {"text":"All about tea."}' answer.txt

# It failed before the first piece, so it is an ordinary answer: 429 with a JSON body.
ask '{"about": "everything"}' | grep '"too_busy"'
kill %1
```

## What a step sends

`stream` on a step, each field optional (`"stream": {}` sends the pieces as they are):

| Field | What it is |
|---|---|
| `data` | The event's data: any JSON with `${}`. `${chunk}` is the piece; what the step reads is there too. |
| `event`, `id` | The event's name and id. |
| `if` | Sends only the pieces this holds for: `"${chunk.text} != null"`. |

- **A step without `stream` sends nothing**, whatever its node writes.
- **A workflow called as a step** sends too: its own steps have a `stream`, and so does the step that calls it. There
  `${chunk}` is the `data` the inner step made.
- **`answer/write@1`** (`{ "data": .. }`) sends one piece by itself: `{ "state": "searching" }` before a slow step.
- The workflow's `result`, `{ "events": [..] }`, is sent last. Write `[]` when there is nothing left to say.
- With `"as": "ndjson"` each event's `data` is a line, and names and ids are left out.

## In the browser

`EventSource` only makes GET requests. For a POST, read the body of `fetch`:

```js
const res = await fetch("/answers", { method: "POST", headers: { "content-type": "application/json" }, body });
if (!res.ok) throw new Error((await res.json()).message);
const reader = res.body.pipeThrough(new TextDecoderStream()).getReader();
let rest = "";
for (let part = await reader.read(); !part.done; part = await reader.read()) {
  const events = (rest + part.value).split("\n\n");
  rest = events.pop();
  for (const event of events) show(event);
}
```

## When something goes wrong

- **Before the first piece** the answer is an ordinary one: the status of `errors`, a JSON body, 202 for a run that is tried again.
- **After it** the status is gone, so the error is the last event, `event: error`, with the body the answer would have had.
- **A step is not tried again once a piece went out**, since the caller would read the beginning twice.
- **The caller leaves:** the step that writes is stopped, and fails with `client_closed`. Its `onError` runs, the `undo` of the steps
  before it too, and the run ends as failed. The node's next `ctx.write` fails, so a loop around a model's answer ends by itself. A caller who
  reads nothing for 30 seconds counts as gone.
- A step after the one that writes, like the one that saves the text, is a step as any other: it runs to its end even if the
  caller leaves meanwhile.

## Pitfalls

- **Open the stream early when the first piece takes long.** Nothing is sent until it comes, and a proxy may give up on a silent
  request after a minute. An `answer/write@1` step before the slow one solves it. From then on BLOK sends a comment every 15 seconds.
- **`response` gives the status, headers and cookies when the first streaming step begins**, so they read the request, `auth` or a
  step before it. `blokctl check` refuses anything later.
- **No `idempotency`, `live`, `lines` or `frames` on the same route, and no `wait` in its steps.** Work that must go on without
  the caller is a run of its own: `run/start@1`, and a live route to watch it.
- **A proxy that collects the answer before it sends it** defeats the purpose. BLOK sends `cache-control: no-transform` and
  `x-accel-buffering: no`, which nginx and most platforms follow.

## Reference

- [ADR 0071: Answers in pieces](../architecture/adr-0071-streamed-answers.md)
- [Workflow reference](../reference/workflow.md), [node contracts](../reference/contract.md), [node test files](../reference/node-test.md)
