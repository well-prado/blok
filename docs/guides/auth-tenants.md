# Users per tenant: the same e-mail in two shops

One app can serve many shops, resellers or companies, each on its own site with its own people. Then
`ana@example.com` of one shop is not `ana@example.com` of the other: two accounts, two passwords, and
nothing of one opens anything in the other. `@blok/auth --with tenants` keeps them apart.

Without it, `@blok/auth` has one account per e-mail in the whole app. That is right when a person signs in
once and then picks a team or a company (use [`@blok/teams`](teams.md) for those).

## What you get

```bash
blokctl add block @blok/auth --db sql --with tenants
```

- **A tenant on every user**, and on every code, link and provider identity. An e-mail is unique inside its
  tenant.
- **`blok_auth_tenant_hosts`**, the table that says which site is whose (`host`, `tenant_id`). A tenant may
  have many sites. A site nobody added answers 403.
- **Three access rules** in `blok.json` ([what a rule is](auth.md#rules-the-app-decides-who-may-use-this-shop)),
  which the block's routes name:

| Rule | For | Lets in |
|---|---|---|
| `site` | Public routes: login, sign-up, codes, links, refresh | Anyone, on a site some tenant has |
| `tenant` | Signed-in routes | A user of the tenant whose site was called; anyone else gets 403 |
| `public` | A route that touches no tenant's rows | Anyone, on any site |

It works with `code`, `magic-link`, `api-keys`, `totp`, `oidc` and `passkeys`. It does not go with `provider`,
because the tokens that one gives other apps do not say the user's tenant.

## Example: two shops, one Ana

```bash guide-test
blokctl init hub --runtimes runtime.nodejs
cd hub
blokctl add block @blok/auth --db sql --with tenants
```

Once `blok.json` has rules, every route of the app names one, so a route nobody thought about does not open.
The starter's `/hello` touches nobody's data:

```bash guide-test
jq '.trigger.http.auth = { "mode": "public", "access": "public" }' workflows/v1/hello/hello.json > hello.tmp
mv hello.tmp workflows/v1/hello/hello.json
```

Sign-up is yours to add, as in the [auth guide](auth.md). It takes the tenant from the site that was called,
never from what the caller sent:

```json file=workflows/v1/auth/signup/signup.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "auth/signup",
  "description": "Creates an account in the tenant of the site and signs it in.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/auth/signup",
      "status": 201,
      "auth": { "mode": "public", "access": "site" },
      "body": {
        "type": "object",
        "properties": {
          "email": { "type": "string", "format": "email" },
          "password": { "type": "string", "minLength": 8 }
        },
        "required": ["email", "password"]
      },
      "rateLimit": { "limit": 10, "per": "1m", "by": "ip" },
      "errors": { "invalid_credentials": 409 }
    }
  },
  "steps": [
    {
      "name": "session",
      "node": "auth/verify-credentials@1",
      "inputs": {
        "tenantId": "${access.rows.0.tenantId}",
        "email": "${request.body.email}",
        "password": "${request.body.password}",
        "allowSignup": true
      },
      "connect": { "jwt": "jwt" }
    }
  ]
}
```

Two shops for development. In production, the workflow that opens a shop writes this row:

```sql file=seeds/shops.sql
INSERT INTO blok_auth_tenant_hosts (host, tenant_id)
VALUES ('shop-a.example', 'shop-a'), ('shop-b.example', 'shop-b')
ON CONFLICT (host) DO NOTHING;
```

```bash guide-test
blokctl check
blokctl test
blokctl db seed
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

call() { curl -s -H "host: $1" -H 'content-type: application/json' "${@:3}" "http://127.0.0.1:3000$2"; }

A=$(call shop-a.example /auth/signup -d '{"email": "ana@example.com", "password": "horse-of-shop-a"}')
B=$(call shop-b.example /auth/signup -d '{"email": "ana@example.com", "password": "horse-of-shop-b"}')
test "$(echo "$A" | jq -r .userId)" != "$(echo "$B" | jq -r .userId)"
```

The password of one shop is wrong in the other, and so are its session and its refresh token:

```bash guide-test
status() { call "$@" -o /dev/null -w '%{http_code}'; }
TOKEN=$(echo "$A" | jq -r .token)

test "$(status shop-b.example /auth/login -d '{"email": "ana@example.com", "password": "horse-of-shop-a"}')" = 401
test "$(status shop-a.example /auth/me -H "authorization: Bearer $TOKEN")" = 200
test "$(status shop-b.example /auth/me -H "authorization: Bearer $TOKEN")" = 403
test "$(status shop-b.example /auth/refresh -d "$(echo "$A" | jq '{refreshToken}')")" = 401
test "$(status nobody.example /auth/login -d '{"email": "ana@example.com", "password": "horse-of-shop-a"}')" = 403
kill %1
```

## Your own routes

Name the rule `tenant` and read the tenant from it:

```json
"trigger": {
  "http": { "method": "GET", "path": "/orders", "auth": { "mode": "required", "access": "tenant" } }
},
"steps": [
  {
    "name": "orders",
    "node": "db/query@1",
    "inputs": { "query": "orders/list", "params": { "tenantId": "${access.rows.0.tenantId}" } }
  }
]
```

- **Your tables need the tenant too.** The rule says who is calling and for which tenant. Which orders they
  see is your query: `WHERE tenant_id = :tenantId`.
- The signed token says the tenant as well (`${auth.tenantId}`), but the `dev:` tokens of `blokctl dev` do not.
  `${access.rows.0.tenantId}` reads the same in both.
- A public route that shows a shop's data names `site`, which gives the same `${access.rows.0.tenantId}`.
- Tenants already in a table of your own? Read it in `queries/auth/tenant.sql` and
  `queries/auth/tenant-user.sql`, instead of keeping a second list. A tenant id takes letters, digits and
  `. _ : -`.
- **An invite or a password reset of your own** finds the user by tenant and e-mail, never by e-mail alone, and
  keeps the tenant or the user id in the row of its token.

## An app that already has users

Add the feature, name a rule in each of your routes (`blokctl check` says which are left), pass `tenantId` in
the workflows of yours that call a node of the block, and run the migrations. Everyone you had goes to the
tenant `main`, with the same id and password. Give `main` its site, or nobody signs in:

```sql
INSERT INTO blok_auth_tenant_hosts (host, tenant_id) VALUES ('app.example.com', 'main');
```

- Do it with a short stop: during a deploy, the version before knows nothing of tenants, and its sign-ups fail.
- Sessions stay open: a refresh token is the user's, and the user is in `main`.
- On SQLite the users table is made again. If your app added columns, indexes, triggers or foreign keys to it,
  the migration stops with nothing changed and says so. Postgres has no such limit.

### If you put the tenant in front of the e-mail

Before this feature, an app could keep people apart by storing `shop-a/ana@example.com`. To move, put the
block's own routes back, take your rules for them out of `blok.json`, and add the feature:

```bash
cp -r .blok/blocks-base/auth/workflows/v1/auth/. workflows/v1/auth/
blokctl add block @blok/auth --db sql --with tenants
blokctl migrate new tenants_from_prefix
```

With your shops in a table `shops (id, host)`, that migration is:

```sql conversion
INSERT INTO blok_auth_tenant_hosts (host, tenant_id) SELECT lower(host), id FROM shops;

UPDATE blok_auth_users
   SET tenant_id = (SELECT s.id FROM shops s
                     WHERE substr(blok_auth_users.email, 1, length(s.id) + 1) = s.id || '/'),
       email = (SELECT substr(blok_auth_users.email, length(s.id) + 2) FROM shops s
                 WHERE substr(blok_auth_users.email, 1, length(s.id) + 1) = s.id || '/')
 WHERE EXISTS (SELECT 1 FROM shops s
                WHERE substr(blok_auth_users.email, 1, length(s.id) + 1) = s.id || '/');
```

Then pass `"tenantId": "${access.rows.0.tenantId}"` and the plain e-mail in your sign-up.

## Pitfalls

- **The site is the request's host.** Behind a proxy, BLOK reads `x-forwarded-host`, which BLOK Cloud and
  `blokctl edge` send. One API address for every tenant does not work with these rules: give each tenant a
  host, or write a rule that finds the tenant some other way.
- **Passkeys belong to one domain.** The app has one relying party id, so passkeys work on that domain and its
  subdomains (`shop-a.example.com`, `shop-b.example.com`), not on each shop's own domain.
- **An OpenID Connect sign-in ends on the site it started on.** The `oidc` connection has one `redirectUri`, so
  give each tenant a named provider of its own (`shopa.issuer`, `shopa.clientId`, `shopa.redirectUri`, ...) and
  link to `/auth/oidc/start?provider=shopa`. A sign-in that comes back to another tenant's site, or to another browser, is refused.
- **Never take `tenantId` from the body or the query.** Anyone can write another shop's name there.

## Reference

- [Auth guide](auth.md), [ADR 0044: blocks v2](../architecture/adr-0044-blocks-v2.md),
  [ADR 0060: access rules](../architecture/adr-0060-access-rules-on-the-route.md), [database guide](database.md)
