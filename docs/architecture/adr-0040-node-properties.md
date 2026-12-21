# ADR 0040: Node properties, checked on generated inputs

- Status: Accepted
- Date: 2026-12-20
- Scope: `blok-domain` (`contract.rs`, `property.rs`, `property_gen.rs`), `blok-cli`
  (`commands/node_test.rs`, `commands/node_properties.rs`, `project.rs`, `lib.rs`)
- Plane: BLOK-98 (step V2 of the verification ladder; report
  <https://claude.ai/artifact/TtoqP9Sd2s8qCVGKUZXoYq>)

## Context

A node is tested only on the cases someone wrote in its `<name>.test.json` (V1). The bugs that cost
most, a cent lost in a split, a fee above the amount, a share list one item short, show up on
inputs nobody thought to write. Formal proofs (V4, BLOK-100) cover a model of a node, not the
handler that runs, and they need a prover and a person. BLOK needs a step between the two that
works for every node in all 13 handler languages, with no prover: claims about every call, checked
against the real handler on many inputs.

## Decision

1. A contract may declare `"properties"`:

   ```json
   "properties": [
     { "name": "postings add up to the gross", "holds": "sum(output.postings[*].amount) == input.grossCents" },
     { "name": "no fee when the rate is zero", "when": "input.feePercent == 0", "holds": "output.postings[1].amount == 0", "errors": "forbidden" }
   ]
   ```

   `holds` reads `input` and `output`; `when`, optional, reads `input` only and limits the inputs
   the property is checked on; `errors` is `allowed` (default: a declared error is a valid answer)
   or `forbidden` (any error breaks the property).

2. **The expression language is small, closed and evaluated in Rust** (`blok_domain::property`), so
   a property means the same whatever language the handler is in, and nothing in it can run code:
   paths (`a.b`, `a[0]`, `a["key"]`, `a[*].b` for every item of a list), integer and decimal literals,
   strings, `true`/`false`/`null`; `+ - * / %` (integer division on integers, overflow and division
   by zero are errors); `== != < <= > >=` (`1 == 1.0`); `!`, `&&`, `||`, `=>` (implication); the
   functions `sum`, `len`, `min`, `max`, `abs`, `contains`, and `all`, `any`, `count(list,
   <predicate>)` whose predicate reads the item as `it`. A missing field reads as `null`, and
   arithmetic or ordering on `null` is an evaluation error. **An evaluation error breaks the
   property**: it never passes by accident. The workflow condition language (`expr.rs`) was not
   reused: it has no arithmetic, no lists and no functions, and widening it would change what
   workflows accept.

3. **`blokctl test --properties [--seed N] [--cases N]`** runs, besides the test files, every
   property of every contract selected by the filters, on a bench of its own (the test file's
   connections and `setup` when there is one, a fresh `SQLite` database with the migrations; a node
   whose effects never touch the project database, and whose test file has no `setup`, gets no
   migrations, so it runs where they are written for Postgres only). For each node it generates
   `--cases` inputs (200) from the test file's `"generate"` schema when it has one, else from the
   contract's `input` schema
   (`blok_domain::property_gen`): `type`, `enum`, `anyOf`/`oneOf`, `required` (optional fields
   present half the time), `minimum`/`maximum` and their exclusive forms, `minLength`/`maxLength`,
   `minItems`/`maxItems`, `items`, and the formats `email`, `uuid`, `date`, `date-time`, `uri`.
   Sizes grow from small to large, and bounds are picked on purpose now and then. The generator is
   `SplitMix64` seeded with `--seed` (1) mixed with the node id, so a run repeats on every machine
   and adding a node never changes another node's inputs.

4. Each input calls the real handler in its own worker (`engine.call_with_options`), so the
   contract's input and output validation runs as in production. Verdicts:
   - `invalid_input` from the engine: the input is **discarded** (a `pattern` is not generated);
     a property whose every input was discarded fails, naming the refusal.
   - an undeclared error (`unexpected`), `invalid_output`, `timeout`, `worker_lost`: **breaks every
     property**, since the node left its contract.
   - a declared error: holds, unless the property says `"errors": "forbidden"`.
   - an output: `holds` must evaluate to `true`.
   The report counts the outputs a property held on apart from the declared errors ("held on 79
   outputs (121 declared errors, 0 discarded)"). A property that never saw an output, because its
   `when` never held or every input ended in a declared error, fails ("never checked"): the
   contract's `input` schema is often wider than the inputs that reach the code (an amount that only
   makes sense below another one), and the test file's `"generate"` schema narrows them. It must
   generate inputs the contract accepts; anything else is discarded.

5. **Shrinking.** The first input that breaks a property is shrunk: integers toward 0 (or the
   nearest bound), strings and lists shorter, optional fields dropped, enum values toward the first,
   up to 400 extra calls. The report prints the reason, the claim, the smallest input, the seed, and
   what the node answered to it; `--json` adds `seed` and `counterexample` to the case.

6. `blokctl check` (and every command that loads the project) refuses a property whose `holds` or
   `when` does not parse, or two properties with one name. With `--properties`, the report also
   lists the nodes in `nodes/` that change state (an effect other than `db.read`) and declare no
   property. The rule for authors (`AGENTS.md`, `CLAUDE.md`, the `blok-builder` skill): **a node
   that moves money or changes state declares at least one property.**

## Consequences

- A property is the bridge between a proof about a model (V4) and the code that runs: the theorems
  proved for HybridPay's `split/compute@1` in AnTT become properties its handler is checked
  against on every `blokctl test --properties` (PAG-185).
- Generated inputs reach the node's effects: a node with `db` effects writes to the bench's
  throwaway database, and a node that calls an outside service calls it with the test file's fake
  connections. Properties belong on nodes whose effects a test can run.
- Not covered yet: `pattern` (inputs are discarded), `allOf` (only its first schema),
  `additionalProperties` objects without `properties` (generated empty), and stateful sequences of
  calls. These can come later without changing the contract format.

## Addendum (2026-12-21, BLOK-162): a test fixes the clock a handler sees

**Problem.** A node whose answer depends on the time could not carry a property, and often not
even a case that reaches its output: `auth/totp-challenge@1` accepts only the code of the current
30-second step, so no static input in a test file (and no generated one) could carry it, and the
block dropped its only property. Expiries had the same gap: a case could check `expires_at -
created_at`, never the instant itself.

**Decision.**

1. **`ctx.now`.** Every handler, in every language, receives the instant its call started as
   `ctx.now`: an integer, milliseconds since 1970. It is read from the engine's `Clock` port (the
   one `time/now@1`, run timestamps and leases already use) when the handler starts, so a retry sees
   its own time (`NodeContext::now_ms`, set in the step pipeline's terminal; `WorkerCtx.now` on the
   NDJSON line). In production the engine's clock is the system clock. The six typed wrappers carry
   it too: Go `blok.CtxOf(ctx).Now` (`int64`), Java/Kotlin `Blok.ctx(ctx).now()` (`long`), C#
   `BlokCtx.Of(ctx).Now` (`long`), Swift `Ctx(ctx).now` (`Int64`), Dart `Ctx(ctx).now`, Rust
   `ctx.now` (`u64`); the map-based languages (JavaScript, TypeScript, Python, Ruby, PHP, Elixir)
   read `ctx.now` / `ctx["now"]` / `$ctx['now']`. Milliseconds rather than an ISO string: one
   integer means the same in 13 languages, needs no parser, and every standard library turns it
   into its own date type.
2. **`"clock"` in a test file.** `<name>.test.json` may say `"clock": "2026-01-01T00:00:00Z"` (RFC
   3339, any offset) for the whole file, and a case may say its own. The bench's engine then gets a
   clock fixed at that instant: the case's, else the file's, else the real time. Property calls
   (`--properties`) see the file's clock, so every generated input runs at that instant. A clock
   that does not parse refuses the file (`invalid_node_test`). Because it is the engine's clock,
   the standard library follows it as well (`time/now@1` answers the fixed instant; its test file
   has a case for it, which `blokctl test --builtin` and the engine's own case runner both honor).
3. **Handlers read the time from `ctx.now`**, never from `Date.now()`, `time.time()`,
   `System.currentTimeMillis()` and the like, when the answer depends on it. The official blocks do
   (`@blok/auth`'s `auth/lib@1` `nowMs(ctx)`/`nowSeconds(ctx)`, every auth handler and the memory
   adapter's), falling back to the real time when `ctx.now` is absent, so an ejected block still
   runs on an older host.

With the clock fixed, `auth/totp-challenge@1`'s test file seeds a known secret, lists the codes of
the steps around the fixed instant in its `"generate"` schema, and the property "a right code leaves
two-factor sign-in on for that user" holds on the outputs those codes reach (each code works once per
user, so several users are enrolled); cases check the drift window, a spent code, and a case-level
clock a minute later.

**The memory adapter's `auth/issue-session@1`.** Its property "it opens the session of the user it
was given" (`input.userId != null`) never saw an output, and the clock does not change that: the
memory adapter keeps users in its own SQLite file (`.blok/blocks.sqlite`, or the `db` connection's
`path`) with random ids, and a test's `setup` runs on the bench database, not that file, so no
generated `userId` can name a user. Making ids predictable (derived from the e-mail) would change
what the adapter stores to satisfy a test, so the memory variant states what it can check instead:
"createIfMissing with an e-mail always opens a session" (`"errors": "forbidden"`, so an
`unknown_user` breaks it), with a `"generate"` schema of a few e-mails. The `sql` adapter keeps the
user-id property, which its seeded users reach. The memory adapter's `auth/refresh@1` and
`auth/profile@1` still declare no property for the same reason (a refresh token or a user id the
bench cannot seed); its `auth/verify-credentials@1` gains the two properties of the `sql` one.

**Not covered.** Time that passes during a call (a handler reading the clock twice) sees one instant
under a fixed clock; a property over two calls at two instants is a stateful sequence, still out of
scope. gRPC sidecars and WASI packages do not receive `ctx.now` (they receive no `ctx` fields of this
kind today).
