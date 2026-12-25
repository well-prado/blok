# ADR 0071: Answers in pieces

Status: accepted (2026-12-25). Issue: BLOK-350. Builds on ADR 0061 (`ctx.deliver`), ADR 0064 (live routes) and ADR 0022 (durable runs).

## Context

A model takes 20 seconds to write what a person starts to read after one. A step's output exists only when its node returned, so a
BLOK route could show nothing until the end. A live route does not help: it runs a workflow that only reads, again and again, and the
text would have to go through a table piece by piece.

## Decision

- **A node writes, a step shapes, a route sends.** A contract's `writes` is the schema of one piece. The host then lends
  `ctx.write(piece)`. A step's `stream` (`data`, `event`, `id`, `if`, templates with `${chunk}`) makes an event of it, and only a
  step with `stream` sends anything. The trigger's `stream` is what lets pieces out. So a node of the catalog knows nothing of the route, and a
  reader of a workflow sees what leaves the app.
- **`ctx.write` is absent when nobody listens**: a queue's run, a run resumed by a worker, a route without `stream`, a step without
  one. The node returns its whole output either way, and so the same node works everywhere, on an older BLOK too.
- **The output is still the output.** It is validated, journaled and read by later steps. Pieces are not journaled: they are a copy for whoever
  watches. A piece that does not fit `writes` fails the step.
- **Until the first piece it is an ordinary answer**, with its status. After it, an error is an event, in the shape the route's errors have.
- **No second beginning.** Once any piece is out, a step that writes is not tried again, in the process or by a later execution. The steps after
  it are: a passing database error still retries the save. The run is always journaled when it changes something: the shortcut of ADR 0059
  runs a passing failure again from the start.
- **The caller leaves, the step stops.** The run is a task of its own, not part of the request. The writing step is cancelled with
  `client_closed`, which is never retried, and the run ends as any failed run, with its `onError` and undos. Without that, a closed tab
  would leave a run with an expired lease, and a worker would take it and pay for the model again with nobody to read it.
- **The caller's pace is the node's.** 64 pieces wait at most, and then `ctx.write` does. A caller who takes nothing for 30 seconds is gone.
- **Through a called workflow** the pieces pass each step's `stream` on the way out: the inner event's `data` is the outer `${chunk}`.
- **JavaScript, TypeScript and Python**, as `ctx.deliver`: a frame `"call": "write"`. `answer/write@1` serves the rest, and says that work began.

## Alternatives

- **The node returns a stream** (an async generator). Its output would have two shapes, and every caller in between would have to know which.
- **Publishing on a realtime channel.** The page needs a second connection, there before the first word, with rules of its own, and a word may be lost.
- **Storing the pieces and a live route.** Right for work that outlives the request (`run/start@1`), too much for one answer.
- **The run goes on when the caller leaves.** Some apps want it, and they start it as a run of its own. Paying a model for nobody should not be the default.

## Limits

A piece crosses the worker protocol as a line of JSON (at most 16 MiB). There is no way back into a stream that broke: the client asks again.
A stream lasts as long as its steps do; a contract's `timeoutMs` bounds them. MCP tools answer whole.
