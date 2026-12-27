# ADR 0078: A database that may sleep

- Status: Accepted
- Date: 2026-12-26
- Issue: BLOK-480
- Guide: [deploy.md](../guides/deploy.md#a-database-that-sleeps-when-nobody-uses-it)

## Context

`serve --workers` asked Postgres about three times a second with nothing to do: due runs, each
queue, expired keys, stream partitions, the platform's probe of `/ready`. A database that is always
on does not notice. One that suspends when unused and is billed by the hour it runs (Neon) never
suspended, so an app nobody visited paid for a whole month of compute.

Asking less often is not enough: Neon suspends after five minutes without a query, so any poll
shorter than that keeps it up, and any poll longer than a second delays work. Listening is not
enough either. Suspending ends every session, the `LISTEN`s with them, and a process that opens its
`LISTEN` again at once has woken the database it lost.

## Decision

A process that is **alone** on its database and has **nothing to do** leaves it alone, until its
next work is due or something here uses the database again. We call that a rest.

1. **A use** is any connection taken from the pools outside a *background look* (the polls, the
   sweeps, the probes, marked with `rest().looking(..)`). Requests, steps and jobs are uses, and
   so is whatever nobody marked, so forgetting a mark costs a rest and never a piece of work.
2. **After 30 s without a use and with nothing under way**, the process looks once. It rests when
   it is alone and its next work (a run's retry, timer, timeout or deadline, a job, a cron) is at
   least a minute away.
3. **Alone** means that one session of the database has `LISTEN "blok_kv"` as its query. Every BLOK
   process on Postgres keeps one, older versions too. With two or more nobody rests, since work one
   queues must reach the other at once, and the listeners are how it does. A `serve` without
   `--workers` also leaves a mark in `blok_kv` for seven days, because it may start again and queue
   work for workers that would not hear it.
4. **While resting** the polls wait, a `LISTEN` that ends is not opened again, `/ready` answers
   without asking and `/metrics` repeats the run gauges it read last. Alert rules are still
   evaluated, on the metrics the process keeps by itself, with the silences it read last.
5. **The first use ends the rest at once.** Every loop looks right away and the `LISTEN`s come
   back, so a job a request queues runs as it always did. A timer or a cron ends the rest two
   seconds early, which is the time the database has to start.
6. **No rest is longer than `BLOK_DB_REST`** (one hour, `off` for never). Work written by something
   that is not a serving BLOK process waits at most that long.

## Consequences

- One process with no work asks nothing, and its database suspends. On Neon the first request after
  that waits for the database to start, a few hundred milliseconds by Neon's documentation.
- With the default hour the database wakes about once an hour and stays up for five minutes: around
  8% of the time, not 100%. A longer `BLOK_DB_REST` costs less.
- What still keeps a database up: two replicas or more, a `serve` split from its workers, a `channel`
  trigger, a stream with an outside `source`, a cron every few minutes, and a metric of the app's own that
  a scrape reads with SQL.
- While a process rests and its database has suspended, a write from outside (`psql`,
  `blokctl rerun`, `blokctl queue retry`, `blokctl run --db`) is not heard. It is taken at the app's
  next request or at the end of the rest.
- `/ready` does not notice, during a rest, that the database is gone. The first request does.
- SQLite is not concerned: nothing rests.

## Rejected

- **Polling every five minutes or more**, `LISTEN` for the rest: a missed notice would delay a job by minutes,
  and each poll wakes the database.
- **Counting on `next_wake` and stopping the process** (Hibernate on BLOK Cloud): that is what
  Hibernate is for. An always-on app answers at once, and only its database sleeps.
- **A row where replicas agree who watches:** the row would have to be renewed, which is a query.

## Addendum: routes and workers apart (BLOK-491, 2026-12-27)

A `serve` for the routes and a `serve --workers` could never rest: each saw the other's mark, and workers whose database sleeps hear no `NOTIFY`, since Postgres
ends every `LISTEN` when it suspends and opening one wakes it. The notice has to go outside the database.

- **`BLOK_WORKERS_URL` and `BLOK_WORKERS_TOKEN` on the routes, the same token on the workers.** Each use of the database by the routes that follows a rest
  posts to `/__blok/wake` on the workers, which ends their rest. While the routes are in use a notice goes at least every 10 s, less than the 30 s
  a worker waits before it rests.
- **What a lost notice costs.** It is sent again every 2 s while the routes live. Only if they end before one got through does a job wait for the workers' own look: at
  most `BLOK_DB_REST`. A failed notice also leaves the mark that keeps the workers from resting next time.
- **Without the two variables nothing changes**: such an app keeps its database awake, as before.
- Rejected: Redis or another broker for the notice (one more server to run and to pay for), and a request to the workers for every job (the database already tells
  them while it is awake).
- Conformance: `workers_apart_from_the_routes_rest_and_hear_of_new_work` in `resilience_db_rest.rs`.

## Addendum: routes that stay up rest too (BLOK-682, 2026-12-27)

The addendum above let the workers rest only once the routes had stopped: while both were up, each counted the other's `LISTEN "blok_kv"`, and an app on a server
of its own never let its database sleep.

- **A server that tells the workers says so in its `LISTEN`** (`LISTEN "blok_kv" /* tells the workers */`), and the workers count it out: its work reaches them over HTTP. One from beta.43 or
  before does not say it, still counts, and keeps the database awake as it did.
- **Such a server rests whoever else is there.** It takes no work from others, so it misses nothing by not listening, with two exceptions. Paused workflows are read again, not
  taken from what it last read. And a WebSocket, an SSE stream or a live route that opens ends the rest, so what the workers publish reaches it; while one is open there is no rest.
- Two servers of workers still never rest: work one queues must reach the other at once.
- **A notice that fails after one got through leaves the mark only when they fail for a minute (BLOK-693).** Azure cuts a stopping replica off from the workers about 20 s before
  it ends, measured 2026-12-27; the mark left then outlived the server and kept a Neon database awake. A server none of whose notices got through still leaves it at once.
- Conformance: `routes_and_workers_that_stay_up_both_rest`, `workers_apart_from_the_routes_rest_and_hear_of_new_work`.

## Conformance

`crates/blok-cli/tests/resilience_db_rest.rs` counts what a real Postgres hears, with every
connection and statement logged: silence with `/ready` and `/metrics` probed twice a second and alert rules on, silence after the
server ends every session, then a job, a timer and a cron on time; two replicas that never rest, and
one that does once the other is killed. `scripts/resilience/run.sh rest` runs it.
