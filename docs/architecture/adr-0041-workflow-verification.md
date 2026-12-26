# ADR 0041: Workflow verification over every path of the IR

- Status: Accepted
- Date: 2026-12-20
- Scope: `blok-domain` (`verify.rs`), `blok-cli` (`commands/workflow.rs` `cmd_check`, `project.rs`
  `verify` and `verifyAllow`)
- Plane: BLOK-99 (step V3 of the verification ladder; report
  <https://claude.ai/artifact/TtoqP9Sd2s8qCVGKUZXoYq>)

## Context

Nodes are written in 13 languages, but every workflow is one data format that BLOK owns, and its
IR is finite: steps, `if`/`else` branches, `parallel`, `transaction`, `fail`, `wait`, `onError`
and `undo`. The checker already refuses what is wrong on any single step (types, auth, a declared
error with no HTTP status, a non-database node inside a `transaction`). What it did not see is what
goes wrong **between** steps on some path: money charged at a PSP, then a later step fails and the
run ends with nothing to give it back. Those are the bugs a payment gateway pays for, and they can
be found exactly, at no cost to a node's author, by walking the IR.

## Decision

1. `blok_domain::verify_workflows(workflows, contracts)` walks every workflow forward. Each branch of
   a `conditions` entry is walked on its own (with the path that led to it); where branches meet,
   their states are joined. This is exact for the rules below without enumerating every
   combination of branches, and it has no I/O (Ring 1). A workflow used as a step brings its
   effects (those its steps leave without an `undo`) and the errors it can end with.

2. Rules, each with an id:
   - **`no-undo`**: a step with an outside effect runs, then a later step on the same path can fail
     with a declared error that is not `retryable` (a retryable one retries the durable run instead
     of ending it), or a `fail` entry fails, or a `wait` times out, nothing handles it with
     `onError`, and the effect step has no `undo`. Outside effects are every effect but `db`, `read`
     and any `<kind>.read` (`db.read`, `http.read`, `network.read`); an `http/request@1` step whose
     `method` is a literal `GET`/`HEAD` (or unset) has none. A `fail` whose `if` reads the effect
     step's own output (`${charge.status} != 'paid'`) is that step's outcome, not a failure after it.
     One finding per effect step: the first failure point after it in full, the rest counted.
   - **`money-guard`**: a workflow that moves money (a node with effect `payment` or `money`,
     directly or through a workflow it calls) is served by an `http` trigger without
     `"idempotency": { "required": true }` and `"rateLimit"`, or an `mcp` trigger without
     `"idempotent": true` and `"rateLimit"` (ADR 0028).
     So is one whose `body` has an optional number and no `"accept": "application/json"` (BLOK-345):
     a form's empty input counts as not sent, and "this amount" could become "all of it". For this
     part a route whose `idempotency` is `required` counts as one that moves money whatever its
     nodes' effects, and so does a number that takes null, required or not; one with a `default`
     does not (BLOK-347).
   - **`wait-forever`**: a `wait` for an event with no `timeout`, in a workflow whose own `timeout` does not count its waits: that path may never end.
   - **`blocked-stream`** (BLOK-251): a `stream` trigger with no `maxAttempts`: a record that always
     fails holds every record after it in its partition.
   - **`unreachable`**: entries after a `fail` with no `if`.
   - **`kept-writes`**: a step in a `transaction` block whose node keeps its writes on an error
     (contract `keepsWrites`, ADR 0027 §6): the error rolls the block back, and those writes too.

3. Each finding names its path in the workflow's own words, for example
   `if ${arm.method} == 'card' -> step "charge" (network, payment) -> step "apply": step "apply" can
   fail with "amount_mismatch" (or 4 more) after step "charge" did network, payment, and "charge" has
   no undo`.

4. `blokctl check` prints the findings as warnings under `Verify:`. blok.json `"verify": "strict"`
   makes them errors (`workflow_check_failed`), `"off"` skips them, and
   `"verifyAllow": { "workflows/notify@1": ["no-undo"] }` accepts a rule for one workflow on purpose
   (a reconciliation job that is the undo, a notification that cannot be taken back).

## Consequences

- Run on HybridPay's gateway (290 workflows) it reports 74 `no-undo` findings and nothing else. Most
  are the pattern it was built to find, a PSP call (`charge`, `pix`, `checkout`, `send`) before a
  database step that can end the run with a non-retryable error (`amount_mismatch`,
  `insufficient_balance`); the others come from nodes that only read Asaas but declare the effect
  `http` (`get`, `look`, `read`, `fetch`): those should declare `http.read`. The Forge reports two,
  both from reads declared as `http` and `network`.
- An honest `effects` list now pays off at check time: a read declared as a write produces findings.
- Not covered: effects inside a node a step calls more than once (`each`) are treated as one; a
  `parallel` block is walked in written order (an effect in a later branch is not counted against a
  failure in an earlier one).
