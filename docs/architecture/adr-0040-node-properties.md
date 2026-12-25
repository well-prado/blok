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
   lists the nodes in `nodes/` that change state (an effect that does more than read:
   not `db.read`, `http.read`, `db.touch`, ...) and declare no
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

## Addendum: a fixed clock (BLOK-162)

A node whose answer depends on the time (a TOTP code, an expiry) could only declare properties
that held on refusals, since the generated inputs could not know the code of the moment. The test
file's `"now"` (an RFC 3339 time, or a case's own) fixes the instant of every call the bench
makes, the property calls included: the host passes it to the handler as `ctx.now` (unix ms; the
host clock when unset) and the standard library reads it instead of the engine clock. With it,
`auth/totp-challenge@1` declares that a right code answers its user and that only a code of the
current step (or one either side) passes, on generated codes that are right at that instant.
Every handler reads it: `ctx.now` in Node.js and Bun, `ctx["now"]` in Python, Ruby, PHP and
Elixir, and the typed ctx of the compiled languages (BLOK-189): Go `blok.CtxOf(ctx).Now`, Rust
`ctx.now`, Java/Kotlin `Blok.ctx(ctx).now()`, C# `BlokCtx.Of(ctx).Now`, Swift and Dart
`Ctx(ctx).now`.

## Addendum: balanced lines (BLOK-164)

A double-entry node refuses lines that do not add up to zero, so inputs generated field by field
almost never reached a posting. A test file's `"balance": { "list": "entries", "amount": "amount",
"by": "currency" }` rewrites four generated inputs in five so each group's lines add up to zero
(the last line of a group takes minus the sum of the others, never zero); a line alone in its
group stays as generated, and so does the fifth input, so refusals are still checked. The shrinker
keeps each group's sum, so a shrunk counterexample is still balanced.

## Addendum: a fake HTTP service (BLOK-209)

A node that calls an outside service (an identity provider's token endpoint, a PSP) only reached
an output in its tests when that service answered, so its properties could only hold on
refusals. A test file's `"http": [{ "method": "POST", "path": "/token", "status": 200, "body":
{..} }]` lists answers that the bench serves on a loopback port of its own, for the file's cases
and its property calls (one service per file, stopped when the file is done). Every `{{http}}` in
the file, in its connections, setup, inputs, expectations and the answers themselves, becomes the
service's base URL, so a connection points the node at it the way a real one points it at the
provider. The node makes real HTTP calls through its own code; a request no entry matches gets 404
`{"error": "not_found"}`. The answers are fixed: a property that needs the service to change its
answer between calls stays a case. `auth/oidc-exchange@1` (`@blok/auth` 3.4) is the first user.
