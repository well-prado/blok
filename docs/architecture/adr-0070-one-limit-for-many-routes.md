# ADR 0070: One limit for many routes

Status: accepted (2026-12-25). Issue: BLOK-342. Builds on ADR 0028 (`rateLimit` on a trigger).

## Context

A public API usually promises one number: this key may call us so many times, whatever it calls, and every answer says how many
are left. A trigger's `rateLimit` counts one route. Copied into 90 routes, it gives a caller 90 allowances. It is also
silent: it says nothing until it refuses, and nothing about a path that does not exist or a key that is wrong.

## Decision

blok.json `"rateLimits"` holds limits by name:

```json
"rateLimits": {
  "api": { "paths": ["/api/*"], "except": ["/api/time"], "limit": 750, "refill": 250, "per": "10s", "headers": "x-ratelimit", "shared": true },
  "public-token": { "limit": 60, "per": "1m", "headers": "x-ratelimit", "shared": true }
}
```

- **A request spends one limit, never two.** The pattern that names its path most closely counts. A route's own `rateLimit`
  replaces it. Two limits with the same pattern do not load.
- **Two ways to come back.** With `refill`, that many every `per`, all together, up to `limit`: a burst, then a steady pace. Without
  it, the whole `limit` at each `per` of the clock, so every client of a `1m` limit sees the same reset.
- **Whose allowance.** The `key` the `auth.verify` node gives, else the caller's subject, else a hash of the credential that was
  refused (or sent to a path no route has, where no node is asked), else the address. The node knows that two keys belong to one environment, and that a token is of the
  public kind (`name` picks that limit). No key is stored, only its hash.
- **What counts.** Every answer that knows whose request it is: 200, 403, a 401 for a wrong key, a 404 for a path no route has.
  When the allowance is spent, all of them become 429. So guessing keys and paths costs what calling does.
- **What does not.** A 401 with no credential: it costs nothing to answer, and counted by address it would lock out an
  office for one broken client. A 503 because the check itself was down. A file of `public/`. A 405.
- **`headers` is the start of the three names**, and `reset` is unix ms. `remaining` never goes below 0, `Retry-After` is
  in whole seconds, rounded up.
- **`shared` counts in the project database**, one statement per request, with `limit/check@1`, which learned `refill`. When the
  database does not answer, each replica counts alone and says so once in its log: a limit protects the app, so it must not be what
  stops it.
- **The body of the 429 is the app's.** `errorBody` reads `${limit}`, `${remaining}` and `${reset}`, and takes a `contentType`.
- **`check` knows the route has a limit**, so `money-guard` (ADR 0041) does not ask for another.

## Alternatives

- **A name in each route's `rateLimit`.** Every new route would have to remember it, and a path without a route cannot.
- **All the limits that match, each counted.** Which of them do the headers speak of?
- **A sliding window**, as `limit/check@1` has. It has no moment at which a client may come back for good, so `reset` would lie.
- **Counting a 401 with no credential by address.** See above; a proxy in front of the app is the place for that.

## Limits

MCP tools keep their own `rateLimit`. A path pattern has no wildcard in the middle but `:name`.

## Measured

A route that does nothing else, called in the process in a release build on 4 cores: 11 to 12 µs per request without a limit, 11 to 12 µs with
a trigger's `rateLimit`, 12 to 16 µs with a named one and its three headers. Shared, on a local Postgres, one request after the other: 290 to
400 µs with either (three rounds; the difference between the two is smaller than between rounds).

## Addendum: many requests of one key at once (2026-12-25, BLOK-353)

A caller's shared count is one row. Each request updated it in a commit of its own, so the requests of one key waited in line for one
write to the disk each: 32 clients of a key got about 2,800 requests per second, and 390 on a disk 2 ms slower.

- **What arrives during a count is counted together by the next one.** One request of a process counts a key at a time. Those that come
  meanwhile wait, and the first of them counts for all, with `cost`. If they do not all fit, it counts as many as there is room
  for, in the order they came, and the rest get their 429. Each is still told a number of its own. A client that
  leaves in the middle hands its turn over.
- **The count of the host does not wait for the disk** (`synchronous_commit` off for that commit alone). A crash of Postgres may forget the
  last fraction of a second of counts, which gives a caller those requests back. `limit/check@1` in a workflow, and a connection's
  budget, wait as before.
- **One statement for a request that passes**: `RETURNING` says what is left. A refused one still reads the row after it.

The limit stays exact over all replicas, as each count is still one statement on the row. A trigger's `rateLimit` with `shared` counts the
same way.

Measured with `blokctl serve` (release) and Postgres 16 with `fsync` on, both on 4 cores with the load generator, 32 connections of one address, 5 s a
round, requests per second:

| Route | beta.33, each replica alone | beta.33, `shared` | now, `shared` |
|---|---|---|---|
| does nothing | 51,300 to 52,200 | 2,700 to 2,800 | 35,600 to 37,200 |
| one `db/query@1` | 29,000 | 2,800 | 22,700 |
| the same, each write to the disk 2 ms slower (`commit_delay`) | 27,800 | 390 | 23,600 |
