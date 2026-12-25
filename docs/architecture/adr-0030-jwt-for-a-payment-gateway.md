# ADR 0030: JWT fit for a payment gateway — exp, key rotation, JWKS, short sessions

- Status: Accepted
- Date: 2026-12-13
- Scope: `blok-http` (`jwt.rs`, `jwt/jwks.rs`), `blok-cli` (`commands/auth_config.rs`), `@blok/auth`
  (`blok-registry`)

## Context

`blokctl serve` checked JWTs with one HS256 secret, and `exp` was optional: a token without `exp` never
expired. Rotating `BLOK_JWT_SECRET` logged everyone out. A login from an external provider (Auth0, Cognito,
Keycloak, Google) could not be accepted, since those sign with RS256 or ES256 and publish their keys as a
JWKS. `@blok/auth` issued 7-day tokens with no way to end a session early. A payment gateway built on
BLOK asks for the opposite on every point: nothing accepted forever, nothing lost on a rotation, nothing
hidden.

## Decision

**Claims.** Every token carries `exp` and is refused from `exp + leeway` on. `nbf` and `iat` are checked when
present (`iat` in the future is refused). Optional checks: `iss`, `aud` (a string, or one entry of an
array) and a maximum age measured from `iat` (a token without `iat` is then refused). The leeway is 0 in the
library (`JwtPolicy::default()`) and 30 s in `blokctl serve`, at most 300 s. Claims are checked before the
signature, so a refused token costs no signature and no key fetch; nothing is trusted until the signature
verifies.

**Algorithms.** HS256, RS256 and ES256. `none`, `HS384`, `PS256` and everything else are refused, and so is
a header with `crit`. A key serves exactly one algorithm: HS256 uses only the configured secrets, RS256 only
RSA keys of 2048 bits or more, ES256 only P-256 keys. An HS256 token "signed" with a provider's public key
(the classic `alg` confusion) therefore never verifies.

**HS256 rotation.** One current secret signs; up to 8 previous ones verify only
(`BLOK_JWT_PREVIOUS_SECRETS`). Each secret has a `kid`, derived rather than configured: the first 16 hex
characters of `HMAC-SHA256(secret, "blok-kid")`. An issuer that holds the secret (`@blok/auth`) derives it
with no setting, and it reveals nothing a token signed with the secret does not. A token's `kid` picks its
secret; a token with no `kid` (issued before this ADR) or a foreign one is tried against each secret.
Rotation: move the old secret to `BLOK_JWT_PREVIOUS_SECRETS`, set the new one, and drop the old one once the
longest-lived token it signed has expired (15 minutes for `@blok/auth` access tokens).

**JWKS** (`BLOK_JWT_JWKS_URL`). Fetched through a `JwksFetcher` the host supplies, so `blok-http` (also used
by `blok-napi` and `blok-pyo3`) does no I/O. `blokctl serve` fetches over HTTPS (plain HTTP only on
loopback), with a 5 s timeout, no redirects and a 64 KiB cap. The cache keeps at most 16 usable keys and is
fetched again:

- when older than 10 minutes: the request that takes the gate refetches, the others keep verifying with the
  keys held, so a key the provider withdrew stops verifying within 10 minutes;
- when a token names a `kid` the set lacks (the provider rotated): requests wait for the one fetch in
  flight, and at most one fetch starts per 30 s cooldown. 500 concurrent tokens with made-up `kid`s cost
  the provider 1 request (500 without the cooldown).

A failed fetch keeps the keys held (the provider being down logs no one out), is retried at most once per
cooldown, and is logged by the host (`[blok] JWKS fetch from … failed`). If a provider starts signing with a
key less than 30 s after BLOK last fetched, tokens with the new `kid` are refused until the cooldown ends;
providers publish keys well before they sign with them, so this window is not reached in practice.

**`@blok/auth` sessions.** Sign-in returns a 15-minute access token (`kid`, `iat`, `exp`, and `iss`/`aud` when
the `jwt` connection carries `issuer`/`audience`) and a refresh token: 32 random bytes, stored only as its
SHA-256 in `blok_auth_refresh_tokens`. `POST /auth/refresh` (`auth/refresh@1`) spends the token with one
conditional `UPDATE` (of two refreshes racing on any replicas, one wins) and issues a new pair in the same
session. A session ends 30 days after sign-in, however often it is refreshed. A spent token presented again
more than 10 s after its use is taken as stolen or replayed and revokes the whole session; within 10 s (two
tabs refreshing at once) it is only refused, so a race does not log the user out.

**Configuration** (`blokctl serve`, `commands/auth_config.rs`): `BLOK_JWT_SECRET` (or `--jwt-secret`),
`BLOK_JWT_PREVIOUS_SECRETS`, `BLOK_JWT_JWKS_URL`, `BLOK_JWT_ISSUER`, `BLOK_JWT_AUDIENCE`,
`BLOK_JWT_MAX_AGE_SECONDS`, `BLOK_JWT_LEEWAY_SECONDS`. A value that does not parse, a leeway over 300 s, a
max age of 0, more than 8 previous secrets, previous secrets without a current one, or a JWKS URL that is
not HTTPS refuses to boot. A secret shorter than 32 bytes boots with a warning: one token is enough to guess
it offline.

**Redaction: what people read, not what replay reads** (`blok-engine/src/redact.rs`). Passwords, tokens and
card data reach the engine in run input and step output. A `Redactor` hides them wherever a person or a tool
reads: every Studio route that reads runs (`/__blok/api/runs*` and `/__blok/runs*`: run lists, a run with its
input, output and events, spans, the resume and replay answers, and a node's error message on resume) and
every log line, handlers' lines included (the engine wraps its logger; the HTTP layer's logger goes through
`Engine::redact_log`). It
matches key names at any depth, ignoring case, `_` and `-`: `password`, `secret`, `token`, `accessToken`,
`refreshToken`, `apiKey`, `authorization`, `cardNumber`, `pan`, `cvv`, `cvc`, plus the project's
`blok.json` `"redact": [..]`. Names of five letters or more also match as a suffix (`newPassword`,
`clientSecret`, `x-api-key`); shorter ones only whole, so `span` and `company` stay visible. A matched
value becomes `"[REDACTED]"`, objects and arrays included; `null` stays `null`. A log line is redacted
when it carries JSON (`login input: {..}`); free text is left as it is.

Spans, the OTLP export and run events need nothing: they carry the step id, key, timing and an error
code, never input or output. No route returns a step's output or a signal's payload on its own; they reach
people only inside a run's output, which is redacted. Left as they are, on purpose: a workflow's own answer
to its caller (HTTP, an MCP `tools/call`, an `Idempotency-Key` replay), since a login must hand over its
token; MCP has no method that reads runs. Studio metadata (webhooks, dashboards, samples) is what the user
typed, not run data, and the UI saves what it reads: hiding a webhook secret there would overwrite it.

The run journal keeps the real values. A resumed run reads its input and each finished step's output from
the journal, and a step that charges with `${issue.token}` must get the token, not `"[REDACTED]"`. So
`blok_runs.input_json` and `blok_run_steps` hold secrets in the clear, protected only by access to the
database (credential headers and cookies are still dropped before storage, as before). Encrypting those
columns at rest, with a key outside the database, is the follow-up. (Since the addendum below, an ended
run's input loses its secrets; an open run's input and step outputs keep them.)

## Cost

One verification, release build, Apple Silicon. The machine was shared with other builds (load average
28–95), so each figure is the fastest of 18 rounds, run in turns with a binary built from the commit
before this change (`ff4a70d4`). Medians under that load were about twice as high, before and after alike.

| | Before | After |
|---|---|---|
| HS256 | 1.4–1.5 µs | 1.6 µs |
| RS256 (2048-bit) | — | 13 µs |
| ES256 (P-256) | — | 32 µs |

HS256 pays about 0.1 µs more for the `kid` lookup and the claim checks. RS256 verification is cheaper than
ES256 with `ring` (the public exponent is small). Keys are parsed once per fetch; the RSA modulus is still
set up on each verification, which is part of the 13 µs. A refused token costs no signature check: claims
are checked first.

Redaction, release build: the Studio view of a login run (run and events) takes 4.2–4.6 µs, once per
opened run. A log line costs 62 ns without JSON and 0.62–0.69 µs with it. A request that logs nothing pays
nothing: the request path does no redaction work.

## Consequences

- `JwtHs256Authenticator` stays as an alias of `JwtAuthenticator`; `verify_token` (sync) verifies HS256
  only, `verify` (async) every algorithm. `sign_jwt_hs256` adds the `kid` and, when the payload lacks one,
  an `exp` an hour ahead.
- `ring` becomes a dependency of `blok-http` (it was already in `Cargo.lock` through rustls).
- A durable refresh run that crashes between spending the token and issuing the next one ends that
  session: the user signs in again. That is the safe direction.
- Not done: revoking a session on logout (`auth/logout`) and per-tenant secrets. (Encrypting the
  journal at rest: done, see the CORE-11 addendum.) Lines that local workers print to stderr
  (`console.log`, `print`) do not go through the `Logger` port and are not redacted.

## Addendum (2026-12, CORE-39): an ended run's input forgets its secrets

`redact_run_input` dropped credential headers and cookies before storage, but the body was kept as
sent, so a login's `password` (or a payment's `cardNumber`) stayed in `blok_runs.input_json` until
retention deleted the run, 30 days later.

Redacting the body at the start of a run is not safe. A durable run replays its input whenever it
resumes: after a crash, after a `wait`, and on every retry of a retryable step error, which a
worker runs from the journal. Effect-free steps are written with the run's next durable write, so
even a step that already ran may run again from the stored input. A signup that hashes
`${request.body.password}` would store the hash of `"[REDACTED]"`; a charge would send it to the
PSP. Narrowing redaction to fields no step reads does not help either: a login reads its password.

Decision: the input keeps its real values while the run is open (running or waiting), and loses
them once the run has ended. After the engine records the end of a top-level journaled run
(completed, failed or compensated), it applies the same `Redactor` the logs and Studio use
(`password`, `token`, `cardNumber`, ..., plus blok.json `"redact"`) to the stored input, at any
depth (body, query, params), and writes it back with `RunJournal::redact_finished_input`. The store
changes the row only when its status is one of the three ended ones, so an open run can never
lose what its replay reads. A run whose input hides nothing writes nothing: the cost is one walk
of the input per ended durable run, plus one `UPDATE` for the runs that carried a secret.

Order and failure: the end is written first, then the input. A crash between the two leaves the
secret at rest (as before this change), never a resumable run without it. A failed write is logged
and does not change the run's answer.

What it costs: an ended run is not resumed on its own, and `resume_run` already refuses a
completed or compensated one. A failed run could still be replayed by hand (Studio "replay");
when its stored input lost values (a value outside `headers` and `cookies` reads `"[REDACTED]"`),
`resume_run` now refuses it with `run_input_redacted` instead of replaying placeholders. The client
sends the request again. (Since BLOK-310 they lose them too: see its addendum.) Step outputs (`blok_run_steps`) and the run's output are unchanged: a
resumed run reads them, and they are hidden from people by the `Redactor` as before. Encrypting
the journal at rest remains the follow-up for secrets of open runs and step outputs.

## Addendum (2026-12, BLOK-148, BLOK-142): cookies, credential headers and the raw body follow the same rule

The rule above did not reach `headers` and `cookies`: the run header stored them already redacted
(`redact_run_input`), since the `Principal` is stored on its own. A workflow that reads
`${request.cookies.state}` (an OIDC callback comparing its `state` cookie) or
`${request.headers.x-api-key}` (an agent tool resolving its own key) then read `"[REDACTED]"` on
every retry and resume, and failed a check the first attempt had passed.

Decision: while the run is open, its stored input keeps credential headers and cookies only when
its workflow reads them (`request.cookies`, `request.headers` named anywhere in it); a workflow
that never reads them never stores them. When the run ends, `Redactor::finished_input` redacts them
with everything else it hides. The Studio run API shows an open run's input with them redacted,
as before. `input_lost_secrets` still ignores `headers` and `cookies`, so a failed run is replayed
by hand as before.

`${request.rawBody}` (BLOK-142), the body's exact bytes as text for a webhook signature check,
enters the run only when the workflow reads it, like `${request.ip}`, and `rawBody` is one of the
default hidden keys: it carries every field of the body as text (a `password` included), so
observers see `"[REDACTED]"` and an ended run's stored input drops it. A failed run that read it
cannot be replayed by hand (`run_input_redacted`): its signature could not be checked again.

## Addendum (2026-12, BLOK-222): revoking a token

Decision: `jwt/revoke@1` marks a token as revoked in `ctx.kv` (ADR 0050) until its `exp` plus the
longest leeway, and `blok_http::RevocationCheck`, around the app's authenticator, refuses a marked one.
One central check, so no workflow or node checks for itself and none can forget to.

- The mark's key is a hash of the `jti`, or of all the claims when the token has none, so tokens
  issued before an app gave them an id can be revoked too.
- `ctx.kv`'s per-process cache answers a token seen before without a query, and `NOTIFY` drops it on
  every replica when the token is revoked. A replica that lost its `LISTEN` reads the table.
- Only an app with a workflow that uses the node pays for the lookup. The price: removing the last such
  workflow makes revoked tokens valid again until they expire.
- It fails closed. A route answers 503 `auth_unavailable`, not 401, so a client does not take a
  database outage for a sign-out.

Rejected: a check in each node (hundreds of workflows, and one that forgets is a hole) and only
shorter tokens (a personal API token lives for months by design).

## Addendum (2026-12, CORE-11): the journal sealed at rest

`BLOK_JOURNAL_KEY` (32 bytes in base64, `openssl rand -base64 32`) seals what the run journal keeps of a
run: its input, output and caller, each step's output, its undos and its signals' payloads. Each value is
AES-256-GCM under a random nonce, bound to its run, column and step, so one copied to another row does not
open. The store seals and opens at its edge: replay, claims, `transaction` blocks (whose journal rows commit
with the block, ADR 0027) and Studio read the values as before.

- **Turning it on** needs no migration: rows written before stay readable, and go with retention.
- **Rotation:** the new key in `BLOK_JOURNAL_KEY`, the old one in `BLOK_JOURNAL_PREVIOUS_KEYS`
  (comma-separated) until the runs it sealed are past retention.
- **A lost key:** `serve` refuses to boot (`journal_sealed`, naming the key's id) while a run that has not
  ended is sealed under a key it was not given; every replica would otherwise claim it and fail.
- **While the old and the new process share the journal** (a rollout that sets or changes the key), a claim
  leaves out the runs whose input, steps or signals are sealed under a key the process lacks (BLOK-331).
- The keys never reach a worker's environment.
- Not sealed: `error_text`, queue payloads (`blok_dispatch`, `queue/enqueue@1` writes them through the
  app's own transaction), stored http answers (`blok_idempotency`), `blok_kv` and the app's tables. Lines a
  worker prints to stderr are still not redacted.

## Addendum (2026-12, BLOK-310): an ended run forgets the secrets it answered

CORE-39 left step outputs and the run's output as they were. A login that answers a token, or a route that
hands a runner its environment, kept them in `blok_runs.output_json` and `blok_run_steps` until retention,
30 days later. Sealing hides them from a reader of the database, not from a holder of the key.

Decision: at the end of a top-level journaled run (completed, failed, compensated or abandoned) the engine
passes its output, step outputs, undo payloads and signals through the same `Redactor`, and stores those that
change (`RunJournal::stored_values`, `redact_finished`). The store refuses it for a run that is not over. A
run that stored nothing hidden is not read again: the engine sees each value as it stores it. A run that was
resumed is always read, since an earlier process stored part of it.

`set-cookie` joins the hidden names: a sign-in route's stored answer held the session it handed out.

Whoever still reads a real value keeps it until then:

- **A parent waiting for its child** (`run/start@1`). The child's output stays while the parent is open. The
  parent's end takes it away, or the child's own end when the parent ended first; whichever ends last sees
  the other.
- **An `Idempotency-Key` or an idempotent MCP tool.** The run's output is the answer of the next call. The
  http trigger takes it away once the key's record holds the answer (`Engine::forget_answer`); that record
  keeps it for the key's `ttl`, since it must answer again. A tool's run keeps its output until retention, and
  so does a run that answered 202 and whose caller never asked again.
- **A queue job or a stream record that failed.** A dead letter put back starts the same run again and goes on
  from the steps it did, so they stay. Its input does not: the job carries it.

A run started again under its id after it completed and forgot (a job delivered twice) ends at once with its
stored output, and runs no step. One that failed is refused (`run_input_redacted`), by hand too: no step ever
reads `"[REDACTED]"` in place of a value.

`serve` without `BLOK_JOURNAL_KEY` logs `journal_unsealed` once, at the first run that stored such a value: it
is in clear while the run is open. A crash between a run's end and this write leaves the values, as before.

Rejected: a field that says a route's answer is never stored. The names already say which values are secret,
and a field someone forgets is a hole.

## Addendum (2026-12, BLOK-238): headers no run ever stores

The BLOK-148 addendum keeps credential headers in an open run when its workflow reads `request.headers`,
so a retry reads them. A payment page that sends the card in `X-Card-Secret`, so that it is never stored,
then had the number and the CVV in `blok_runs.input_json` until the run ended, and longer after a crash or
while it retried. A CVV may not be kept at all, sealed or not, so `BLOK_JOURNAL_KEY` is not the answer.

Decision: `blok.json` `"neverStore": ["x-card-secret"]` names request headers (whole names, any case) that
the run row never holds, whatever the workflow reads. The other credential headers are kept as before.
`cookie` in the list covers the parsed `cookies` too. The names join `"redact"`, so logs and the Studio
hide a value under them.

- The first attempt reads the header, since it runs on the request itself. A retry, a resume after a crash
  and a step after a `wait` read `"[REDACTED]"`. The step that sends the value sets `"retries": 0`, so its
  error answers the caller, who sends the request again; a node behind it refuses the placeholder.
- It covers the run's input. A step that returns the value stores it as its output, and an undo whose
  inputs name it stores it too: neither may carry one.
- Runs opened before the setting keep what they stored until they end.

Rejected: never storing any `*-secret` header (an agent tool's own key would fail its retries again, which
is BLOK-148), and refusing a run whose retry reads a blanked header (a workflow may check for it itself).
