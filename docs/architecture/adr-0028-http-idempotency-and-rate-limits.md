# ADR 0028: `Idempotency-Key` and rate limits on http triggers

- Status: Accepted
- Date: 2026-12-13
- Scope: `blok-domain` (`HttpTrigger`, its JSON Schema), `blok-http` (`answer`, `idempotency`,
  `rate_limit`, OpenAPI), `blok-store-sql` (`blok_idempotency`), `blok-triggers` (axum adapter),
  `blok-server` (builder)

## Context

A payment gateway on BLOK (`~/Projects/blok-pagamentos`, PAG-4) needs two things from an http route:

- A double click, a client retry after a timeout, or a mobile app resending on reconnect must not charge
  twice. The engine already keeps a run per key (`run_key`, ADR 0022), but no trigger set one, and a key
  only blocked a second run *while* the first was open: after it ended, the same key started a new run.
- A card-testing bot or a buggy client must get 429, not the PSP.

## Decision

### Configuration

```json
"trigger": { "http": {
  "method": "POST", "path": "/checkout/:session/pay",
  "auth": { "mode": "required" },
  "idempotency": { "required": true, "ttl": "24h" },
  "rateLimit": { "limit": 10, "per": "1m", "by": "subject" }
} }
```

- `idempotency.required`: a request without `Idempotency-Key` gets 400 `idempotency_key_required`. When
  false, a request with the header is idempotent and one without runs as before.
- `idempotency.ttl` (default `24h`): how long an answer is kept for replay, counted from the end of the
  request. A key reused after that is a new request.
- `rateLimit.by`: `subject` (default; the client's address when the caller is anonymous) or `ip`.
- Both objects refuse unknown fields; the workflow JSON Schema now describes `trigger.http` with
  `additionalProperties: false`, so an editor flags `"idempotncy"` instead of silently dropping the guard.
  A bad duration or a zero limit stops `serve`/`dev` at boot.

### Idempotency: one record per key, the run journal as the truth

The key's scope is the route (`POST /checkout/:session/pay`) and the caller (tenant and subject; empty for
anonymous callers). Its record is one row of the existing `blok_idempotency` table (`runtime_kind =
'http.trigger'`, `step_id` = the route), so no migration. The record holds the SHA-256 of the request's
params, query and body (parsed JSON, keys sorted, so a client that reorders fields sends the same request),
a run id, and, once the request is over, the answer: status, headers, body.

1. **Claim.** One `INSERT … ON CONFLICT DO UPDATE … WHERE expired`. A new key costs this one statement. A
   pending record has no expiry, so only a settled answer can run out.
2. **Run.** The claimant runs the workflow with that run id and `run_key` = `"<route> <key> <tenant>/<subject>"`
   (visible in Studio, and usable by `/__blok/api/keys/:key/signals/:name`). A run with a key is always
   journaled (ADR 0022), whatever its effects.
3. **Settle.** The answer is written with `UPDATE … WHERE value_json = <the pending record>` (compare and set)
   and kept for `ttl`.

A request that finds the key taken:

| The record | The answer |
|---|---|
| another hash | 422 `idempotency_key_reused` |
| settled | the stored answer, with `Idempotent-Replayed: true` |
| pending, its run open, the first request answered 202 (suspended or retrying) | that 202 again, with `Idempotent-Replayed: true` |
| pending, its run open, no answer yet (the first request is still in it) | 409 `idempotency_key_in_use`, `Retry-After: 1`, `runId` |
| pending, its run over | the answer the run gives (output, or its error mapped through the trigger's `errors`); settled now |
| pending, no run after 60 s (`CLAIM_GRACE_MS`) | the claimant died before starting: this request runs it, **with the same run id** |

Why 409 and not wait: a waiting request holds a connection and a worker slot per retry, and a client retry
storm would pile up behind one slow PSP call; the IETF draft (`draft-ietf-httpapi-idempotency-key-header`)
answers 409 too. The body carries the `runId`, so a client that lost a 202 can still follow its run.

When is an answer final? When the run is over. A business error (402 `card_declined`) is final and replayed;
a client must send a new key to try again, which is what keeps an ambiguous failure from becoming a second
charge. A suspended run (202) and a run released for a retry (ADR 0022) are not over: the 202 is kept
in the record as an interim answer, never as the final one. Until the run ends a retry gets that 202
again; once it ends, the run's own outcome, which is then settled. A request that ran nothing
(the run never started, for example the database refused `start_run`) frees the key.

### A run released for a retry answers 202, not 500

With Postgres down for 40 s, 8 of 1,028 clients got a 500 while their payment completed later: the
engine had released the durable run for a retry (ADR 0022), and `answer()` turned that error into a 500,
which a client retries, maybe with a new key. The engine now says so with the code `run_retrying` and
the run id in its details; `answer()` maps exactly that code to `202 {"status": "retrying", "runId"}`,
like a suspended run, and every other error keeps its status. With an `Idempotency-Key`, the key stays
pending: a retry gets the same 202 while the run goes on, then the run's own answer (a test: the first
answer is `run_retrying`, a worker completes the run, the same key returns 200 with its output).

Why the journal and not only the record: a process can die after its run ended and before it wrote the
answer, or in the middle of the run (a worker then finishes it, ADR 0022). The record still says pending,
and the journal says how the run ended, so the retry answers from it instead of running again. Reusing the
run id on takeover makes the lease (ADR 0022) arbitrate a claimant that was only slow: two executions that
start the same run cannot both hold it (`lease_lost`, answered 409).

What is left:

- A claimant stalled more than 60 s between its claim and `start_run` (a frozen process) whose takeover
  finished first would resume the finished run: its steps come from the journal, so a completed run repeats
  nothing; a failed one retries its failed step once more.
- A run released for a retry needs `serve --workers` to finish; without workers its key answers 202 until
  someone runs it.
- An engine without a journal (`blok-ffi`, embedded uses) has no run to look at: a failed request's answer
  is settled at once, and a key whose request died is taken over after the grace.
- On a public route all anonymous callers share one scope: keys must be unguessable (a UUID v4). A guessed
  key with a different body gets 422; with the same body, the same answer.

### A step that must not retry: `"retries"` on the step (addendum, 2026-12, BLOK-149)

A route whose answer is only useful now, such as an OIDC callback that sets the session cookie and
clears the `state` one, cannot use the 202: the browser is left without cookies and a retry later
cannot reach it. The node's contract `retries` cannot say so (`0` there means "not set", so 5
attempts), and it belongs to the node, which other workflows run with retries.

Decision: a workflow step takes `"retries": n` (an integer, 0 or more, typed in the editor schema).
When that step fails with a retryable error and the run has already made `n` + 1 attempts, the
engine makes the error final (not retryable) before `onError` and `will_retry` look at it: the
run ends (undos run, the run is failed) and the caller gets the error with its `errors` status.
`"retries": 0` therefore answers at once, never 202. The count is the run's attempt, the same one
a contract's `retries` is checked against, and a step's `retries` only lowers the limit: a
retryable error with attempts left is still checked against the contract's `retries` + 1 (else 5).
A trigger-level switch was not taken: it would stop retries of every step of the route, including
an outbox step that must finish.

### Rate limits: GCRA in memory, per replica

Each route keeps, per caller, one integer: the time its allowance is full again (GCRA, the generic cell
rate algorithm). A caller gets a burst of `limit`, then one request every `per / limit`; the next gets 429
`rate_limited` with `Retry-After` in whole seconds. A refused request spends nothing. No timer and no task:
callers whose allowance is full are swept when the map doubles (amortized O(1)).

The caller is the authenticated subject (`by: "subject"`), else the client's address: the TCP peer, or,
when the peer is a proxy on a private, loopback or link-local network (or unknown), the **last**
`X-Forwarded-For` entry, the one that proxy appended; a client cannot pick it. IPv6 callers count by /64.

**Several replicas.** Each replica counts on its own, so N replicas behind a load balancer let a caller
through up to N × `limit`. Divide the limit by the replica count, or put the global limit at the edge.
A shared counter would cost a database round trip on every request of the route; the limiter costs
about 0.1 µs (see the numbers below). Restarting a replica resets its counters.

### Wiring

- `AnswerOptions` gains `idempotency` (the `IdempotencyKeys` port), `runs` (the run journal) and
  `client_ip`; `HttpBinding` gains the parsed policy and the route's limiter. `answer()` checks the
  signature, then auth, then the rate limit, then the key.
- `IdempotencyKeys` (claim, settle, release by compare and set) lives in `blok-http`; `SqlStore` implements
  it, so `blok-store-sql` now depends on `blok-http`. It also sweeps expired `blok_idempotency` rows, the
  engine's step results included, in a background task once a minute per process.
- `BlokServerBuilder::http_idempotency(keys)`; `build()` refuses to boot when a route has `idempotency` and
  no store was given (`missing_idempotency_store`).
- The OpenAPI document lists the `Idempotency-Key` header and the 409, 422 and 429 answers.

## Numbers

`BLOK_BENCH=1 cargo test --release -p blok-triggers --test http_guards bench -- --nocapture`: 2,000
sequential requests through the axum router in process (no TCP), best of three interleaved rounds. One
step with `effects: ["network"]` and the store as journal and trace store, as `dev` and `serve` wire them,
so the plain route's run is journaled too and the difference is what the key adds. Apple M-series,
SQLite file (WAL) and Postgres on localhost.

| Per request | SQLite file | Postgres |
|---|---|---|
| the route, no guard (a journaled run) | 509 µs | 1,171 µs |
| with `rateLimit` | 530 µs (+21, noise) | 1,107 µs (−64, noise) |
| with `idempotency`, a new key | 907 µs (+398) | 1,595 µs (+424) |
| with `idempotency`, a replay | 48 µs | 247 µs |

- The rate limiter's check is 56 to 132 ns (1,000 callers, a tight loop), below the noise of a request.
- A new key adds two writes, the claim and the settle, about 0.4 ms in all. A replay answers from one
  claim attempt and a read: 10 times cheaper than running the route on SQLite, 5 times on Postgres.
- An engine without a trace store (`blok-ffi`, embedded uses) gives an HTTP call no run id, so it does
  not journal an unkeyed run; a keyed run is always journaled, so there the key also pays for the
  journal (the first row's cost).

## Consequences

- A payment route opts in with two lines and gets exactly-once answers per key across restarts and
  replicas, with the run journal as the record of what happened.
- `blokctl dev`/`serve` must pass the store (`.http_idempotency(sql)`) and serve with connect info
  (`into_make_service_with_connect_info::<SocketAddr>()`), or a direct client could pick its rate-limit
  address with `X-Forwarded-For`.
- `trigger.mcp` takes the same `rateLimit`, counted per tool; a call over it gets JSON-RPC error
  `-32029` with `data.retryAfter` (seconds) instead of a 429.
- `trigger.mcp.idempotent: true` is the agent's Idempotency-Key: a tool call's run id is a hash of
  the tool, the caller (tenant and subject), the arguments and an `Idempotency-Key` header when the
  client sends one, so an agent that calls again gets the same run, and its answer once it ended,
  never a second charge. A run that waits or is retried later answers `isError: false` with
  `{"status": "suspended" | "retrying" | "running", "runId"}`, as an http route answers 202.
- Workflows written in TypeScript or Rust (ADR 0023) set them too: `http.post("/pay", { idempotency:
  { required: true }, rateLimit: { limit: 10, per: "1m" } })` and `mcp({ rateLimit: { .. } })`, or
  `#[workflow(http = "POST /pay", idempotency(required = true), rate_limit(limit = 10, per = "1m"))]`
  and `mcp(rate_limit(..), idempotent = true)` (TypeScript: `mcp({ rateLimit: { .. }, idempotent: true })`).
- What a guard answers without a new run is counted in `blok_http_guards_total{route, outcome}`
  (`replayed`, `key_in_use`, `key_reused`, `key_missing`, `rate_limited`, `invalid_signature`, `credential_refused`); it is not
  logged, so an attack does not flood the log.
- The 202 of an open run holds its key until the run ends, however long that takes: `ttl` counts from the
  end. Before, a run open for longer than `ttl` lost its key and a retry started a second one.
- `idempotency.cookie: "sid"` scopes an anonymous caller's keys by a hash of that cookie, for an app that
  opens its own session: without it every anonymous caller shares one scope, and a stored answer goes to
  whoever sends the same key and body.
- `idempotency.retryOn: ["refund_unavailable"]` frees the key when the run fails with one of those codes, so
  "try again later" does not need a new key. Only for errors that mean nothing was done.
- `rateLimit.shared: true` counts over every replica (CORE-10): one `limit/check@1` call per request on
  `blok_limits`, in a sliding window instead of an evenly refilled burst, under a hash of the caller, so no
  address or subject is stored. While the database does not answer, each replica counts alone and logs it
  once: a limit never takes its route down. It costs a database round trip, so it stays opt-in.
- `auth.verify: "<node>"` (http and mcp) makes the app's own credential a principal before the guards
  (CORE-48, CORE-49). A Bearer token the host's sign-in does not know goes to the node as
  `{ "credential": ".." }`; the `subject` it returns is `${auth.subject}`, and `rateLimit` and
  `idempotency` count by it, so sellers behind one address no longer share an allowance. An error the node
  declares answers 401 (JSON-RPC `-32001`), in `optional` mode too, and a check that could not run answers
  503 (`auth_unavailable`, `-32004`); neither starts a run nor leaves a trace. `blokctl check` refuses a
  verifier that writes (`db.read`, `db.touch`, `kv.read`, `http.read` and `network.read` are allowed),
  returns no `subject` or needs a connection.
- `"verify": { "node", "headers": ["x-project"] }` (BLOK-316) gives the node those request headers too, as
  `{ credential, headers }`, for a client whose key says who it is and whose headers say for which project.
  The caller is then known before the run, so `access`, `rateLimit` and `idempotency` count by the project
  and not by the person. Only named headers are given. A node's error still answers 401 unless `errorBody`
  gives its code another status (a project nobody named: 400; one that is not there: 404).
- blok.json `"budgets": { "asaas": { "limit": 25000, "per": "12h" } }` limits the other direction (CORE-14):
  the calls all replicas together make with a connection, in a sliding window on `blok_limits`, counted by
  the innermost step layer, so each try of a step counts and a refused one is never sent. The step fails
  with the retryable `rate_limited` (503 over http: the app is out of calls, not the caller), whatever its
  contract declares, and a durable run backs off. A node that sends several requests in one call counts one.
  While the database does not answer, calls pass uncounted and it is logged once. `sql` connections are not
  counted. `blokctl check` refuses a budget of a connection no step binds.
- Not done: `RateLimit-*` headers; `verify` in the TypeScript and Rust workflow syntax.
