# One sign-in for all your apps: `@blok/auth` as an OpenID Connect provider

`@blok/auth --with provider` turns a BLOK app into an OpenID Connect provider (ADR 0054 of BLOK
Cloud, CLOUD-20). Your other apps sign their users in through it with the `--with oidc` client
they already have, so a person signs in once and opens every app: single sign-on, with no secret
shared between the apps. It replaces Keycloak or Auth0 for BLOK apps.

What it serves:

| Route | Spec |
|---|---|
| `GET /.well-known/openid-configuration` | OIDC Discovery 1.0 |
| `GET /oauth/jwks.json` | the public ES256 keys (RFC 7517) |
| `GET /oauth/authorize` | authorization code with PKCE `S256` (required for every client; `plain` refused) |
| `POST /oauth/token` | `authorization_code`, `refresh_token`, `urn:ietf:params:oauth:grant-type:device_code` |
| `POST /oauth/device_authorization`, `GET`/`POST /oauth/device` | device grant (RFC 8628) for a CLI |
| `GET /oauth/userinfo` | OIDC Core §5.3 |
| `GET /oauth/logout` | RP-initiated logout 1.0 |
| `POST /oauth/revoke` | RFC 7009 (refresh tokens) |

## The provider app

```bash guide-test
blokctl init id && cd id
blokctl add block @blok/auth --db sql --with provider
blokctl connection add oauth --name oauth --field issuer=https://id.example.com \
  --field secret="$(openssl rand -hex 32)"
```

- `issuer` is the app's public URL; every endpoint lives under it.
- `secret` (32 bytes) seals the private signing keys in the database. Keep it: a key sealed with
  another secret does not open.
- `emailsVerified=true` when every user's e-mail was checked (an invite-only app); otherwise only
  users who signed in without a password (code, link, another provider) get
  `email_verified: true`, which the client's `auth/oidc-link@1` needs to link a new identity.
- `devicePage` (default `/device`) is the page where a person types a device code; it calls
  `GET /oauth/device?user_code=` and `POST /oauth/device { userCode, decision }`.

`/oauth/authorize` sends a visitor who is not signed in to `/login?returnTo=<the request>`:
change `loginPath` in `workflows/v1/auth/oauth-authorize/oauth-authorize.json` to your sign-in
page, which must send the browser back to `returnTo` once the `blok_session` cookie is set. The
provider never makes an account: only a person already signed in to this app gets a code, so an
invite-only app stays invite-only.

Register each client app (the secret is shown once; only its SHA-256 is kept):

```bash guide-test
blokctl run workflows/auth/oauth-client-add@1 --input \
  '{"name": "Forge", "clientId": "forge", "redirectUris": ["https://forge.example.com/auth/oidc/callback"],
    "postLogoutRedirectUris": ["https://forge.example.com/"]}'
# a CLI: "public": true, "grantTypes": ["urn:ietf:params:oauth:grant-type:device_code", "refresh_token"]
# on BLOK Cloud: blokctl cloud run <app> -- blokctl run workflows/auth/oauth-client-add@1 --input '..'
```

The provider then answers its discovery document and its public keys:

```bash guide-test
blokctl check && blokctl test
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-all-errors --retry-delay 1 http://127.0.0.1:3000/health
curl -fsS http://127.0.0.1:3000/.well-known/openid-configuration | jq -e '.issuer == "https://id.example.com"'
curl -fsS http://127.0.0.1:3000/oauth/jwks.json | jq -e '.keys[0].alg == "ES256"'
kill %1
```

Redirect URIs match exactly, never by prefix; they are https, or http only on `localhost`.

## Each client app

```bash
blokctl add block @blok/auth --db sql --with oidc
blokctl connection add oidc --name oidc --field issuer=https://id.example.com \
  --field clientId=forge --field clientSecret=ocs_... \
  --field redirectUri=https://forge.example.com/auth/oidc/callback
```

`GET /auth/oidc/start` sends the browser to the provider; `/auth/oidc/callback` trades the code
and opens the client's own session. A second app's `/oauth/authorize` finds the provider's session
and answers a code at once: that is the single sign-on. To accept the provider's access tokens on
an API instead, run that app's `blokctl serve` with
`BLOK_JWT_JWKS_URL=https://id.example.com/oauth/jwks.json` (ADR 0030).

## Tokens and keys

- Access tokens (`typ: at+jwt`, RFC 9068) and id tokens are ES256 and last 15 minutes; `aud` is
  the client.
- Refresh tokens are opaque, bound to their client, last 30 days and work once: each use answers a
  new one, and a spent one presented again revokes the whole family. A code used twice revokes the
  tokens its first use gave. They live in `blok_oauth_refresh_tokens`, apart from the app's own
  sessions, so a client's token never opens a session of the provider app.
- `workflows/auth/oauth-rotate-keys@1` runs daily: a day before the signing key is 90 days old a
  `next` key is published in the JWKS; a day later it signs and the old key stays published as
  `retired` until every token it signed has ended. Nobody is signed out.
  `blokctl run workflows/auth/oauth-rotate-keys@1 --input '{"force": true}'` starts a rotation
  now (the new key still waits its day).

## Tested

`blokctl test` runs each node's cases (codes used twice, `plain` PKCE, unregistered redirect URIs,
refresh reuse, every device-grant state, rotation). `scripts/oidc-sso/run.sh` serves a provider
and two client apps, each with its own `BLOK_JWT_SECRET`, and checks single sign-on end to end,
the device grant, a key rotation under live tokens, refresh rotation and logout.

Not in v1: a consent screen (every registered client is trusted), dynamic client registration,
back-channel logout, `prompt=login` and `max_age` re-authentication. The OpenID Foundation
conformance suite has not been run against it yet.
