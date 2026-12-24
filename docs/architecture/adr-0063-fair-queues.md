# ADR 0063: Fair queues with limits that change while they run

Status: accepted (2026-12-24). Issues: BLOK-270, BLOK-271. Builds on ADR 0029 (jobs in the project
database) and ADR 0051 (queue model 2).

## Context

A BLOK queue handed out jobs first in, first out, or by priority, with a `concurrency` written in the
workflow and counted per process. A system that runs work for many customers needs more:

- one customer with 100,000 jobs must not hold up another's single job;
- limits per customer, per queue and per key of a queue, changed by an operator or by the customer while
  jobs run, and true over every replica;
- workers that are not BLOK workflows (a supervisor, a machine in another region) that take several jobs at
  once, say they are still alive, and lose the job when they stop saying so.

Trigger.dev does this with Redis scripts. BLOK keeps an app on one database.

## Decision

### A job has a place

`queue/enqueue@1` takes `group` (whose job it is: an environment, a tenant), `lane` (which of the group's
queues), `key` (which of the lane's customers), `pool` (which workers may take it), `orderAt` (its place in its
lane, by default the time it was queued) and `also` (up to 4 more lanes or keys the job takes a place in while it
runs). A job with any of them is in a **fair queue**, and so is every job of a queue that has limits.
`priority` is refused there: `orderAt` in the past is how a job goes first.

### Turns

A claim goes over the groups that have a job to take, those with the fewest running first, and gives each an
equal share of what the claim may take. Inside a group it does the same over its slots (a lane, or a lane and a
key), and in a slot jobs go by `orderAt`. A tie goes to the one served longest ago by this process. The backlog of a
group changes nothing for the others.

### Limits are rows

`queue/limit@1` writes `total` and `each` for the queue, a group, a lane or a key into `blok_queue_limits`.
`total` caps that level, `each` is what a child with no `total` of its own gets, 0 pauses, null removes, and
`ttlMs` makes a limit go away by itself. A claim reads the limits in its own transaction, so a change holds from the next
claim on, on every replica, with no restart and no cache to expire. A job runs when every level above it, and every
place in `also`, has room. Lowering a limit stops nothing that already runs.

### What runs is counted from the rows

There is no counter. A claim counts the claimed rows of the group, so a worker that dies leaks nothing: its
lease ends, the row waits again, and the place is free. To make the count true while others claim, a claim on
Postgres holds an advisory lock per group for its transaction. A group another claim holds is skipped, unless
nothing else is left to take. A queue with a `total` of its own is claimed by one worker at a time. SQLite has one writer.

### Reading never grows with the backlog

Groups and slots are found by stepping down a partial index from one value to the next, and only the first jobs
of each slot are read. One look covers 200 groups and 200 slots of each, and the next goes on from there. A claim of 10
from a backlog of 200,000 is tested to stay within a fixed time.

### Two kinds of worker

| | An outside worker | A workflow of the app |
|---|---|---|
| Takes jobs | `queue/claim@1 { queue, worker, group?, pool?, max?, leaseMs? }` | `"trigger": { "queue": { "name": "..", "fair": true } }` |
| Says it is alive | `queue/renew@1` | the worker does it |
| Ends a job | `queue/complete@1`; `queue/release@1` gives it back | the run's end |
| Fails for good | the app decides | dead letters (ADR 0051): `fair` implies `deadLetter` |
| `ttl` ran out unclaimed | the claim hands it out once, in `expired` | dead letters |

Renew, complete and release act only for the worker that holds the job and answer false otherwise, so a worker that lost its job
learns so and cannot end it for the one that has it now. `queue/remove@1` takes a job out of the
queue whatever its state and names the worker that held it. `queue/stats@1` counts by group, lane or key.

All of them are database nodes, so they join a `transaction` block with the app's own tables: a job is claimed
and its row in `runs` moved, or neither.

## What is left out

- A job with `pool` is not taken by a trigger: only by `queue/claim@1` with that pool.
- Turns are remembered per process. Replicas that share a queue each keep their own, which evens out.
- Weights: a group's larger share is a larger limit.
- A queue without `group`, limits or `fair` claims as before, with the same statements.

## Checks

- `crates/blok-store-sql/tests/fair_queue.rs`, on SQLite and Postgres: three unequal customers, limits
  changed while jobs run, a worker that dies holding jobs, 4 replicas with 8 workers each that never pass a
  limit at any level, and the claim from a backlog of 200,000.
- `crates/blok-triggers/tests/fair_queue_trigger.rs`: the same turns and limits for a workflow, and dead letters.
- `blokctl test --builtin` runs the cases of each node.
