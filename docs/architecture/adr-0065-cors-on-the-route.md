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
