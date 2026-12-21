# ADR 0035: A workflow as a step of another workflow

- Status: Accepted
- Date: 2026-12-19
- Scope: `blok-domain` (`contract.rs` `Span`), `blok-engine` (`engine.rs`, `layers.rs`,
  `context.rs`), `blok-server` (`otlp.rs`), `blok-cli` (`project.rs`)
- Extends: ADR 0022 (durable runs, stored plans), ADR 0031 (traces off the request path)
- Plane: BLOK-65 (station 7 of the node catalog plan)

## Context

A catalog of small, tested nodes is only half of reuse: whole flows repeat too (reserve stock,
charge, notify). Copying their steps into every workflow that needs them is the same copy-paste
the node catalog removes. The engine already ran a step whose `node` names a workflow: the
stored plan carries every workflow a run reaches (ADR 0022), the child's steps are journaled
under the calling step's key, and `blokctl check` types the step against the child's request and
result. What it lacked made it unsafe or invisible:

1. **Undo.** A child that failed undid its own finished steps at once, even when the run was
   then released for a retry, and the retry took those steps from the journal as done: the
   reservation was released but the run went on as if it held it. A child that finished handed
   nothing up, so a later failure of the parent never undid the child's steps.
2. **Trace.** A span named its workflow and step name only. A workflow called twice in one run
   (two steps, or an `each`) gave spans nobody could attach to the right call, and the OTLP
   export put every step flat under the run.
3. **Output.** A step's `output` schema was validated for a node and silently ignored for a
   workflow.
4. **Editor.** `.blok/project-workflow.schema.json` listed node ids only, so the editor flagged
   `"node": "workflows/charge@1"` as an error.

## Decision

A step calls a workflow of the project by its id in `node`:

```json
{ "name": "pay", "node": "workflows/billing/charge@1",
  "inputs": { "orderId": "${order.id}", "amount": "${order.total}" },
  "output": { "type": "object", "required": ["chargeId"],
              "properties": { "chargeId": { "type": "string" } } } }
```

- **Request.** The step's `inputs` are the child's `request.body`; the child sees the caller's
  `auth` and `env`, and no `params`, `query` or `headers`. Its `trigger` does not apply: a child
  with no trigger is only reachable as a step.
- **Result.** The step's output is the child's `result` (its `response` headers, cookies, page
  or redirect are for an http answer and are dropped). The step's `output` schema is validated
  against it, as for a node (`invalid_output`).
- **One run.** The child runs inside the caller's run, under its fence and lease, never as a run
  of its own. Its steps are keyed under the calling step: `pay:reserve`, `fan[2]:reserve`, the
  same path a handler reads in `ctx.stepKey` after the run id. A resumed run takes every child
  step it finished from the journal, at any depth. A run is durable when any workflow it reaches
  needs it (ADR 0022).
- **Undo.** A child never undoes its own steps. Whether it finishes or fails, it hands the undos
  of the steps it finished to the calling step (`SubUndos`), which takes them on as its own. The
  run's top workflow undoes them, newest first, with its own steps, only when the run fails for
  good; a retryable failure releases the run with nothing undone. An undo runs in its child's
  scope and is journaled under its path (the record `pay:reserve`, the undo's steps
  `pay:undo:reserve:release`).
- **Trace.** Every span carries `path` (its place in the run, `pay` or `pay:reserve`) and
  `within` (the path of the sub-workflow call it runs inside, absent at the top). Studio's run
  API returns them; the OTLP export makes a step with `within` a child of that call's span, whose
  id comes from the run, the execution and the path, so the trace is a tree:
  `run > pay (workflows/billing/charge@1) > reserve`. Studio's run view has a Spans tab that
  draws the same tree: a span's parent is the span whose `path` is its `within`, so two calls of
  one child are two subtrees that open and close; spans without them (older runs) stay at the top.
- **TypeScript and Rust workflows** (ADR 0023) name a workflow as a step by its path, as a
  node: `step(workflows.billing.charge, { cents })` in TypeScript, `step(workflows::billing::charge,
  ..)` in a `.rs` file under `workflows/`. `.blok/workflow.d.ts` carries a handle per workflow,
  typed by its request body and its result. blokctl loads JSON workflows first, then lowers the
  others in rounds, so one may name another whatever their file order. (The `blok` crate's
  compiled `#[workflow]`, which needs a `Node` type per step, does not take a workflow yet.)
- **Check.** `blokctl check` types the step's inputs against the child's request, references to
  the step against its `result` (or the step's `output`), and refuses workflows that call each
  other in a circle. The editor schema lists the project's workflow ids next to the node ids.

## Not now

- **A child with its own run** (own id, own retries, a parent that waits for it as for a
  signal) is a different feature: a queue job plus a `wait` for its signal does it today.
- **Auth across the call**: a child whose trigger requires auth is not refused when its caller's
  does not; the child's `${auth.*}` is then empty.

## Consequences

- A flow written once (`workflows/billing/charge@1`) is a building block for any workflow of the
  project, typed, durable and compensated with its caller.
- Spans grow two optional fields; stored traces without them still read.
- Undo journal keys of a step inside a branch, a block or a sub-workflow now carry its path
  (`pay:reserve` instead of `reserve`). The keys are a record for operators: the engine rebuilds
  undos by replaying steps, so runs started before the change undo as before.
