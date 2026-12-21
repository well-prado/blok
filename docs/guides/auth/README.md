# Authentication

A route says who may call it with `"auth"` on its `http` trigger:

| `"auth"` | Who gets in | `${auth.*}` |
| --- | --- | --- |
| unset or `{ "mode": "public" }` | anyone | not available: `blokctl check` refuses `${auth.*}` |
| `{ "mode": "optional" }` | anyone | the caller, or null fields for an anonymous one (`${auth.subject} == null`) |
| `{ "mode": "required" }` | a signed-in caller; anyone else gets 401 `unauthenticated` | `${auth.subject}`, `${auth.tenantId}`, `${auth.roles}`, `${auth.scopes}` |

Who the caller is comes from the host, never from the workflow:

- **`blokctl serve`** accepts a JWT with an `exp`, as `Authorization: Bearer <token>` or the
  `blok_session` cookie, signed with `BLOK_JWT_SECRET` (old secrets in
  `BLOK_JWT_PREVIOUS_SECRETS` during a rotation) or verified against `BLOK_JWT_JWKS_URL`
  ([ADR 0030](../../architecture/adr-0030-jwt-for-a-payment-gateway.md)).
- **`blokctl dev`** also accepts `Authorization: Bearer dev:<subject>` (and `dev:<subject>` in the
  session cookie), so you can call any route as anyone while you build; it takes real tokens too
  when `BLOK_JWT_SECRET` is set. `serve` never accepts `dev:` tokens.

## Use `@blok/auth` for a real app

Sign-up, login, sessions, refresh, e-mail codes, magic links, API keys and TOTP are a block:

```bash
blokctl add block @blok/auth --db sql --with code,magic-link,api-keys,totp
blokctl migrate up && blokctl check
```

It ejects its workflows (`/auth/login`, `/auth/me`, ...), nodes and migrations into your app as
code you own; `blokctl upgrade` merges new versions with your edits. A blueprint with sign-in
(`blokctl new <app> --blueprint saas`) adds it for you.

## How it fits together

The [example](example/) builds the smallest version with built-in nodes only, to show each part:

- `POST /signup`: `validate/email@1`, `password/hash@1` (scrypt, the `@blok/auth` format) and
  `db/write@1` into a `users` table.
- `POST /login`: `db/query@1` reads the user (`expect: 1`, so an unknown e-mail is a 401),
  `password/verify@1` checks the password in constant time, a `fail` entry answers
  `invalid_credentials`, and `jwt/sign@1` signs a one-hour token. Its key comes from the `jwt-key`
  connection, never from the environment.
- `GET /me`: `"auth": { "mode": "required" }` and `${auth.subject}`.

Both write routes carry a `rateLimit` (ADR 0028), as any login should.

```bash
cd docs/guides/auth/example
export BLOK_JWT_SECRET='a-secret-of-at-least-32-bytes......'
blokctl connection add secret --name jwt-key --field secret="$BLOK_JWT_SECRET"
blokctl check && blokctl dev
curl -X POST localhost:3000/signup -H 'content-type: application/json' -d '{"email":"ada@example.com","password":"correct horse"}'
TOKEN=$(curl -s -X POST localhost:3000/login -H 'content-type: application/json' -d '{"email":"ada@example.com","password":"correct horse"}' | jq -r .token)
curl localhost:3000/me -H "authorization: Bearer $TOKEN"
curl localhost:3000/me -H "authorization: Bearer dev:alice"     # dev only
```

## Rules

- Never use `${auth.*}` on a route without `"auth": { "mode": "required" }` (or `optional`, reading
  null for anonymous callers): on a public route `blokctl check` refuses it.
- Keys live in connections (`blokctl connection add`), read by the step's `"connect"`; never in
  `${env.*}` or a handler's `process.env`.
- A page app signs in with the `blok_session` cookie; BLOK refuses a cross-origin write that signs
  in with a cookie (403).
- An agent tool (`"trigger": { "mcp": .. }`) takes `"auth"` the same way.
