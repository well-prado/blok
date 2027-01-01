# Auth: sign-up, login and protected routes

`@blok/auth` gives an app users, password login, short-lived access tokens, refresh
tokens and a `GET /auth/me` route. You eject it into your project as ordinary
files (nodes, workflows and migrations) that you own and can read and change.
Any workflow can then require a signed-in caller with one line.

## What you get

```bash
blokctl add block @blok/auth --db sql
```

This writes:

| Path | What it is |
|---|---|
| `nodes/v1/auth/verify-credentials/` | Checks an e-mail and password (scrypt), opens a session. |
| `nodes/v1/auth/issue-session/` | Opens a session for a user verified some other way (a code, a link, a provider). |
| `nodes/v1/auth/profile/`, `nodes/v1/auth/refresh/` | The current user; trade a refresh token for a new session. |
| `nodes/v1/auth/lib/` | A module the auth nodes share (`module.json`). |
| `workflows/v1/auth/{login,me,refresh}/` | `POST /auth/login`, `GET /auth/me`, `POST /auth/refresh`. |
| `migrations/0001_blok_auth.sql` to `0007_blok_auth_3_5.sql` | The users, the refresh tokens and the rest the block keeps. |
| `blocks/auth.block.json` | What was ejected, so `blokctl upgrade` can merge a newer version. |

Every node comes with its `<name>.test.json`. `--with code,magic-link,api-keys,totp`
adds sign-in by e-mailed code, magic link, API keys or an authenticator app
(`blokctl blocks list` describes each).

A sign-up with a password proves nothing about the e-mail, so anyone can open an account with somebody else's.
The first time the e-mail is proved (a code, a link, a provider), the block ends the password, the sessions, the API
keys and the passkeys that were there before, and for 20 minutes the account takes no new API key, passkey or second
factor. An account with two-factor sign-in on is left as it is. So give `auth/issue-session@1` an `email` only when
the workflow proved it, and a `userId` otherwise. If your sign-up proves the e-mail in a flow of its own, delete the
user's row of `blok_auth_unproven_emails` there, and the password stays.

A workflow of your own that calls these nodes passes what the block's own workflows pass:

| Node | Input | Without it |
|---|---|---|
| `auth/issue-session@1`, after `auth/passkey-verify@1` | `"credentialId": "${verified.credentialId}"` | The sign-in does not check that the person still has the passkey: always pass it. |
| `auth/oauth-authorize@1`, `auth/oauth-device-approve@1` | `"sessionId": "${auth.claims.sid}"` | For those 20 minutes the person is sent to sign in, and signing in again does not help. |

`sid` is the session an access token belongs to. The `dev:` sessions of `blokctl dev` have none: to try single sign-on
right after an e-mail is proved, run it with `BLOK_JWT_SECRET` set. An app that issues access tokens of its own,
without `sid`, must not have its sign-in page send a person already signed in straight back during those 20 minutes: the
browser would go back and forth.

"Continue with Google", "GitHub" and "Apple" are `--with social`: [sign in with Google, GitHub and Apple](social-sign-in.md).

An e-mail is one account in the whole app. When the app serves many shops or resellers, each with its own
people, add `--with tenants`: [users per tenant](auth-tenants.md).

## Example: sign up, log in, call a protected route

Start a project and add the block:

```bash guide-test
blokctl init shop --runtimes runtime.nodejs
cd shop
blokctl add block @blok/auth --db sql
```

The block ships login but no sign-up route, because apps differ on who may sign
up. Add one: the same `auth/verify-credentials@1` node with `allowSignup: true`
creates the account the first time it sees an e-mail.

```json file=workflows/v1/auth/signup/signup.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "auth/signup",
  "description": "Creates an account with e-mail and password and signs it in.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/auth/signup",
      "status": 201,
      "rateLimit": { "limit": 10, "per": "1m", "by": "ip" },
      "errors": { "invalid_credentials": 400, "totp_required": 401, "invalid_totp": 401 }
    }
  },
  "steps": [
    {
      "name": "session",
      "node": "auth/verify-credentials@1",
      "inputs": {
        "email": "${request.body.email}",
        "password": "${request.body.password}",
        "allowSignup": true
      },
      "connect": { "jwt": "jwt" }
    }
  ]
}
```

`errors` maps each error the node can raise to an HTTP status. If you leave one
out, `blokctl check` refuses the workflow, since a caller would get a 500.

Check the project and run the tests the block brought:

```bash guide-test
blokctl check
blokctl test
blokctl doctor
```

Now run it. `blokctl dev` serves every workflow, applies the migrations to
`.blok/dev.sqlite` and reloads when you edit a file:

```bash guide-test
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

curl -s -X POST http://127.0.0.1:3000/auth/signup \
  -H 'content-type: application/json' \
  -d '{"email": "ana@example.com", "password": "correct-horse"}'

TOKEN=$(curl -s -X POST http://127.0.0.1:3000/auth/login \
  -H 'content-type: application/json' \
  -d '{"email": "ana@example.com", "password": "correct-horse"}' | jq -r .token)

curl -s http://127.0.0.1:3000/auth/me -H "authorization: Bearer $TOKEN" | grep '"subject"'
```

Without a token, or with a wrong password, the routes answer 401:

```bash guide-test
test "$(curl -s -o /dev/null -w '%{http_code}' http://127.0.0.1:3000/auth/me)" = 401
test "$(curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:3000/auth/login \
  -H 'content-type: application/json' \
  -d '{"email": "ana@example.com", "password": "wrong-horse"}')" = 401
kill %1
```

## Protecting your own routes

Any http trigger takes an `auth` policy. With `"mode": "required"` the route
answers 401 to a caller without a valid token, and the workflow can read the
caller as `${auth.subject}` (and `${auth.roles}`):

```json
"trigger": {
  "http": { "method": "GET", "path": "/orders", "auth": { "mode": "required" } }
}
```

`"roles": ["admin"]` also requires a role. `"mode": "optional"` lets anonymous
callers in, with `${auth}` null. `blokctl check` refuses a workflow that reads
`${auth.*}` on a route without `"mode": "required"` or `"optional"`.

### Rules the app decides: who may use this shop

`auth` says who is calling. Whether that person may touch *this* shop is a question for your own
tables, and nearly every route asks it. Write it once in `blok.json`:

```json
"access": {
  "member": {
    "node": "db/query@1",
    "inputs": {
      "query": "access/member",
      "params": { "shop": "${request.params.shop}", "person": "${auth.subject}" }
    },
    "allow": "${access.rows.0.role} != null"
  },
  "own": { "open": "Reads only the caller's own rows, by ${auth.subject}." }
}
```

and name it on the route:

```json
"auth": { "mode": "required", "access": "member" }
```

- The rule's node runs as the workflow's first step, and it only reads. What it returns reads as
  `${access.<field>}` (`${access.rows.0.role}` here).
- `allow` is the condition that lets the caller in; anything else answers 403 `forbidden`. A node
  of yours that fails by itself needs no `allow`: its own errors say why.
- **A route nobody thought about does not open.** Once `blok.json` has a rule, an http route or MCP
  tool that names none is refused by `blokctl check`, `dev` and `serve`.
- A route that needs no check names an `open` rule, and its text says why. Reading `blok.json` then
  shows every reason a route of the app is not checked.

### Callers with an API key

A program that calls your app has a key, not a session. Write a node that looks the key up, and name it in the route's
`auth`:

```json
"auth": { "mode": "required", "verify": "keys/verify@1", "header": "x-api-key" }
```

- The node gets `{ "credential": "<the key>" }`, may only read, and returns `{ "subject": ".." }`, which is `${auth}` in the
  workflow. An error it declares answers 401, and nothing runs.
- `header` is the header the key comes in. A request that carries it signs in by it alone, even beside a session. Without
  `header`, and on a request that does not carry it, the key is the Bearer token.
- For a client that writes a scheme of its own, such as `Authorization: ApiKey <key>`, set `"header": "authorization"`: the
  node gets the whole header, scheme included (`Bearer <token>` too).
- BLOK hides that header's value from logs, Studio and stored runs. A step that reads it after a retry or a `wait` gets
  `"[REDACTED]"`.
- When the key says who calls and a header says for which project, name that header too:
  `"verify": { "node": "keys/verify@1", "headers": ["x-project"] }`. The node then gets
  `{ "credential": "..", "headers": { "x-project": ".." } }` (lowercase names; one the request does not carry is absent), so
  the subject it returns, and with it `access`, `rateLimit` and `idempotency`, can be the project's.
- When a key works from some addresses only, add `"ip": true`: the node gets `{ "credential": "..", "ip": "203.0.113.9" }`,
  the same address `${request.ip}` reads. If the host cannot tell the address, the call answers 503 and the node is not asked.
- The node may also say whose request allowance the call spends, `"rateLimit": { "key": "<environment>" }` beside `subject`, for the
  [limits of blok.json](request-limits.md).
- An error of the node answers another status when the route's `errorBody` says so:
  `"errorBody": { "codes": { "project_required": { "status": 400 }, "project_not_found": { "status": 404 } } }`.
  A code may answer with `"headers"` of its own there, such as `{ "x-should-retry": "false" }`.
- A route a browser opens can answer an error with a page or send the browser on. A `body` that is a text goes out as it is when
  its `contentType` is not JSON, and a status such as 303 goes with the header `location`, where values are percent-encoded:

  ```json
  "errorBody": {
    "contentType": "text/html; charset=utf-8",
    "body": "<h1>This did not work</h1>",
    "codes": { "unauthenticated": { "status": 303, "headers": { "location": "/login?returnTo=${path}" } } }
  }
  ```

  The text is written with no escaping, so do not put `${message}`, `${path}` or `${details}` in a page of HTML: what a visitor
  sent may be in them.

## Tokens in development and production

- **`blokctl dev`** accepts `Bearer dev:<user id>` for any user, with the roles
  `user` and `admin`, so you can call protected routes without logging in. When
  the `jwt` connection is missing, login answers such a `dev:` token too.
- **`blokctl serve`** (production) accepts only signed JWTs. Give the server the
  secret and nothing else: it makes the `jwt` connection the login step signs with from
  that same secret.

  ```bash
  BLOK_JWT_SECRET=a-long-random-secret-for-tests blokctl serve --port 8080 --db postgres://...
  ```

  Do not add a `jwt` connection of your own (`BLOK_CONN_JWT__SECRET`,
  `BLOK_CONNECTIONS_JSON`): it replaces that one, and with another secret every login
  succeeds and every page after it asks to log in again. `serve` refuses to start then,
  with `session_keys_differ`, and `blokctl doctor` warns.

  `BLOK_JWT_PREVIOUS_SECRETS` keeps old secrets valid while you rotate, and
  `BLOK_JWT_JWKS_URL` verifies tokens from an outside identity provider instead
  ([ADR 0030](../architecture/adr-0030-jwt-for-a-payment-gateway.md)).

### When a session is refused

On a page app, a visitor who is not signed in goes to blok.json `inertia.login`. When they did
send a session, the sign-in page reads why it was refused in `flash.session`: `expired`, or
`refused` when it can never work (signed with another key, another issuer). Renew by yourself
only on `expired`; on `refused` show the form.

### Back to the page they asked for

The sign-in page gets the path the visitor asked for in its query, as `returnTo`
(`/login?returnTo=/orders/7%3Ftab%3Ditems`). It is always a path of this site. It is missing for `/`, and for anything but a GET.
Carry it through the form and end there:

```json
{
  "trigger": { "http": { "method": "GET", "path": "/login" } },
  "steps": [{ "name": "props", "node": "data/map@1", "inputs": { "returnTo": "${request.query.returnTo}" } }],
  "result": "${props}",
  "response": { "page": "Auth/Login" }
}
```

```json
"body": {
  "type": "object",
  "properties": { "returnTo": { "type": "string", "default": "/app", "pattern": "^/([^/\\\\].*)?$" } }
},
"response": { "redirect": "${request.body.returnTo}" }
```

- The page puts `returnTo` in a hidden field of the form, and in its link to the sign-up page. The apps of
  `blokctl new --blueprint saas` and `internal-tool` come this way.
- `default` is where a visitor who asked for nothing goes. A `redirect` to another site is refused with 400,
  so a forged `returnTo` leads nowhere.
- **Signing in by e-mail link:** the visitor comes back in a new page, maybe in another browser. Put the path in the link
  you send (`https://app.example/login/verify?code=${code.value}&returnTo=...`, built with `url/build@1`, which escapes it). The route behind it
  opens the session and ends with `"redirect": "${request.query.returnTo}"`, with the same `default` in its trigger's `"query"` schema.

A sign-in page that renews and goes back anyway cannot go on for ever: after 5 trips, each within
10 seconds of the last, the page answers 401 `sign_in_loop` with a link to the sign-in page (your
`inertia.errorPage` gets the path as `login`). The server's log says why each kind of session was
refused, at most once a minute, and never shows the token.

### Sign a person out everywhere

A session is a family of refresh tokens in `blok_auth_refresh_tokens`. To end every session of a person, mark their
tokens, in a query run by `db/write@1`:

```sql
UPDATE blok_auth_refresh_tokens SET revoked_at = :now WHERE user_id = :user AND revoked_at IS NULL
```

Add `AND family_id = :session` to end one session. Never end a session by `token_hash` alone: that is one token of it, not
the session. When the password changes, change `password_hash` first and then end the sessions, in the same `transaction`
block. Keep `@blok/auth` at 3.6.1 or newer. The 15-minute access tokens already given out work until they expire, unless
you revoke them:

### Revoke a token before it expires

A signed token works until its `exp`. To cut one off sooner (a deleted API token, a stolen
session), run `jwt/revoke@1` in the workflow that deletes it:

```json
{ "name": "revoked", "node": "jwt/revoke@1", "inputs": { "jwtId": "${row.id}", "expiresAt": "${row.exp}" } }
```

`jwtId` is the `jwtId` you gave `jwt/sign@1`. For a token issued without one, pass the token itself as
`token`. From then on every route with `auth` answers it with 401, on every replica, as do MCP tools,
Studio and new realtime connections. What the token already holds open ends too: a WebSocket closes with code 1008 and
the reason `session_revoked` and an SSE stream ends, at once on every replica (within a minute if a replica misses the
notice); a [live route](live-routes.md) sends nothing more, and a [two-way request](two-way-requests.md) is cut at its
next message. A [Socket.IO](socketio.md) session is the app's own: it ends at the `expiresAt` its `connect` node gave. The server looks tokens up only
while a workflow of the app uses `jwt/revoke@1`: removing the last one makes revoked tokens work
again until they expire. When the database cannot be read, a signed-in request gets 503
`auth_unavailable`. Pass only an id or token your app stored or verified, since the node does not
check the signature.

Connections live in `.blok/connections.secret.json`, which `blokctl init` puts in
`.gitignore`. Node tests never read it: each test file declares fake connections.

### An answer another site posts

A SAML provider ends a sign-in with a form its own page posts to your app. BLOK refuses a write from another site that brings
your cookies (403 `cross_origin_request`), because anybody's page can send one. `"fromAnySite": true` takes it for one route:

```json
"trigger": { "http": { "method": "POST", "path": "/saml/answer", "fromAnySite": true } }
```

- The run gets none of what a browser sends by itself: `${request.cookies}` is empty, and so are the `Cookie` header and an
  `Authorization` that is not `Bearer`. The route takes no `auth`, and `blokctl check` refuses one.
- Anybody can post anything there. Check the answer itself: its signature, its audience, its time, and that it answers a
  sign-in your app started and has not finished.
- Do not open the session in this route. It cannot see in which browser the sign-in began, and a stranger could sign
  somebody else into the stranger's account. Keep the checked answer under a code used once and redirect to a `GET` of
  yours, such as `/saml/done?code=...`. There the cookie you set when the sign-in began is back: open the session only when
  the code belongs to it.

### Caches between you and the caller

Every answer of a route with `"mode": "required"` or `"optional"`, its errors and pages too, leaves with
`Cache-Control: private, no-store`, so that no CDN or proxy keeps one person's answer and gives it to another. So does any
answer that sets a cookie. To let the person's own browser keep an answer, say it in the route, and BLOK leaves it as it is:

```json
"response": { "headers": { "Cache-Control": "private, max-age=60" } }
```

Never write `public` or `s-maxage` there. A `Cache-Control` in blok.json `"defaults": { "response": { "headers": {..} } }`
counts as said by every route, these included.

## Pitfalls

- **Never read `${auth.*}` on a public route.** `blokctl check` stops it; set the
  route's `auth` mode.
- **Map every error.** A step that can fail with a code the trigger's `errors`
  table lacks is refused by `blokctl check`.
- **Do not edit the block's migrations** once they ran. Put a schema change in a
  new file (`blokctl migrate new <name>`); see the [database guide](database.md).
- **Keep `rateLimit` on login and sign-up**, or a script can guess passwords.
- **`dev:` tokens work only under `blokctl dev`.** In production they are refused.

## Reference

- [ADR 0030: JWT for a payment gateway](../architecture/adr-0030-jwt-for-a-payment-gateway.md),
  [ADR 0044: blocks v2](../architecture/adr-0044-blocks-v2.md),
  [ADR 0028: idempotency and rate limits](../architecture/adr-0028-http-idempotency-and-rate-limits.md)
- [CLI reference](../reference/cli.md), [workflow reference](../reference/workflow.md),
  [node test files](../reference/node-test.md), [versioning](../releases/versioning.md)
