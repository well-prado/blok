# ADR 0065: Calls from another site's page (CORS)

Status: accepted (2026-12-24). Issue: BLOK-297.

## Context

A browser asks before a page of one site calls another: it sends `OPTIONS`, and it lets the page read an
answer only when the answer says so. BLOK answered `OPTIONS` with 405, and a workflow cannot take it. A route could
set the headers itself, but not on the refusals the host writes, so a page could not read a 401 or a 429. The one
setting, the process variable `BLOK_CORS_ORIGINS`, opens every route of the server to the same sites.

## Decision

`"cors": { "origins": ["*"], "headers"?, "expose"?, "maxAge"? }` on an http trigger, or for every route under
a prefix in blok.json `"defaults": { "cors": [{ "prefix": "/api/", ... }] }`. The longest prefix wins, and a route's own `cors`
replaces it whole.

- **The host answers `OPTIONS`**, with no run, no sign-in and no count in the rate limit. It answers for the
  method asked about: another route of the same path without `cors` stays closed.
- **Every answer of the route carries the headers**, the refused ones too (401, 404, 413, 422, 429), and so does a live route's stream.
- **Cookies are never part of it.** There is no `Access-Control-Allow-Credentials`, and a write that would sign in with
  the browser's cookie is refused as before. The page sends a token.
- **`origins` names whole origins or `*`**, with no patterns: `https://*.example.com` lets in whoever gets a
  forgotten subdomain.
- **In a page app**, whose routes refuse writes from other sites, a route with `cors` takes them from the sites it names.

## Limits

- A path that no route serves answers 404 without the headers.
- The Node.js and Python embeddings add the headers to each answer, and the server around them answers `OPTIONS`.
- `BLOK_CORS_ORIGINS` stays, for a front end in development; it wins for the sites it names.

## Addendum: a route for any site (BLOK-477)

A SAML provider answers a sign-in with a form that its own page posts to the app. That is a write from another site, and the app's cookies may come along, so
the guard above refuses it. CORS does not help: it is a form, not a `fetch`, and `cors` never lifts the guard for a cookie.

An `http` trigger's `"fromAnySite": true` takes such a write. What made it dangerous is what goes: before anything of the route reads the request, BLOK takes out of it
the `Cookie` header and an `Authorization` that is not `Bearer`, all a browser adds by itself to a request another page makes. The run reads `request.cookies` empty, and nothing
signs in by them. `blokctl check` refuses the option with `auth`, with `idempotency.cookie` and on a route with only GETs.

The route cannot tell whether the person began that sign-in in this browser, since the cookie that would say so is hidden too. A session opened right there could be a
stranger's own, handed to somebody else (login CSRF). So the route checks the answer, keeps it under a code used once, and redirects to a `GET` of the app, where the cookie
set at the start arrives again (`SameSite=Lax` lets it) and the session opens only if the two belong together.
