# ADR 0057: `serve` survives being frozen and restored

Status: accepted (2026-12-23). Issue: BLOK-241. Used by: CLOUD-262, CLOUD-263.

## Context

A host can put an idle app to sleep by saving its memory (gVisor `checkpoint`, a microVM snapshot)
or by stopping it in place (the cgroup freezer), and bring it back in a fraction of a second instead
of starting it. Nothing inside the process is told. When it comes back:

- its database connections may be gone, with a reset or without a word (the peer never answers);
- the monotonic clock may have stood still, so "idle for more than a minute" is not noticed;
- the leases of its runs and jobs have run out by the wall clock, and another replica may have taken
  them, or this process may be about to take its own again;
- what it cached (`ctx.kv`, a revoked token, a cron's last tick) may have been changed by another
  replica, and the `NOTIFY` that said so is lost;
- random numbers seeded at the start are the same in every process restored from one snapshot.

## Decision

`blok_engine::freeze()` holds what the process knows of its freezes; the stores, the engine and the
worker loops ask it.

**Noticing.** `serve` beats twice a second. Three seconds of wall clock without a beat are a *thaw*. It
is also checked at each request, connection and claim, so the first request after a restore is not
served before the thaw is known. Taking a starved process or a corrected clock for a thaw costs new
connections and an empty cache, nothing else.

**At a thaw:**

| What | How |
| --- | --- |
| Postgres pools | A connection opened before the thaw is closed, never pinged: a ping may hang. |
| `LISTEN` connections | Opened again, and the wake-up they carry is sent once for what was missed. |
| `ctx.kv` cache | Serves nothing read before the thaw. |
| `http/request@1` | A new client, with no kept connection. |
| Runs and jobs under way here | Their leases are renewed before this process claims anything. The renewal is fenced by the run's generation (ADR 0022): a run another replica took is stopped here. |
| Crons | Each cron's last tick is read again from the database; one missed tick fires. |
| Run ids | A new random part. |
| A claim waiting for an answer | Given up after 5 s; what it took comes back when its lease runs out. |

**Asking first.** With `BLOK_FREEZE_TOKEN` set, `POST /__blok/freeze` (that bearer token) answers `200
{"frozen": true, "nextAt", "nextCronAt"}` once no request, run or job is under way and every database connection is
closed. Then background work waits. `409 {"frozen": false, "busy"}` changes nothing. `nextAt` is when a
run or a job next falls due, `nextCronAt` the next tick of the crons this process fires. Any request but `GET /health` ends it,
and so does `POST /__blok/thaw`, or 15 seconds without a freeze. Without the token the routes do not
exist: behind a proxy on the same machine a loopback address proves nothing.

## What a host must do

- Ask first. A process frozen without asking recovers too, but a step that was waiting for an answer
  from a peer that is gone waits until its own `timeoutMs`.
- Restore one snapshot into one running process at a time. Two would hold the same worker names.
- Give the restored process the right wall clock. With a clock still at the freeze, only the asked freeze
  is safe: it leaves no connection to go stale.

## Evidence

`crates/blok-cli/tests/resilience_freeze.rs` (in CI) stops `serve` with `SIGSTOP` behind a proxy whose
connections go silent: the first request is served, and reads what was written meanwhile. A run and a
job frozen for longer than their leases end with each step started once, alone and with a second
replica that takes them over.

By hand, with gVisor (`runsc checkpoint` and `restore`, 2026-12-23) and Postgres outside the sandbox, its
sessions killed during the freeze: 6 of 6 first requests answered 200 with both writes made once, 0.38 to
0.50 s from the start of the restore to the answer, in a 21 to 23 MB image (a debug build, 4 CPUs).

## Alternatives

- **Ping every connection before use.** A round trip on every statement, and a ping to a silent peer
  hangs until TCP gives up, about 15 minutes.
- **Replace the pools at a thaw.** The same effect with a lock on every statement's path.
- **Only the route, no noticing.** A platform that suspends by itself never asks.
