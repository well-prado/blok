# ADR 0025: One worker, many requests — a worker waiting on the host holds no process

- Status: Accepted
- Date: 2026-12-12
- Scope: `blok-triggers` (the local worker pool), the JavaScript and Rust worker shims, docs

## Context

A persistent worker (ADR 0019) serves one request at a time. While its handler waits for `ctx.sql`, the
worker waits too, so the pool size caps how many requests can wait on the database at once. With the
database 1 ms away (`pg_sleep(0.001)` before each of the feed's 3 statements), BLOK at `b536ccb9` on 1 vCPU:

| Offered | 2 workers | 8 workers |
|---|---|---|
| 400 req/s | 15.8–18.6% served | 100%, p95 14 ms |
| 1,600 req/s | 6.8–7.2% | 51.9–53.8% (830–861 req/s) |

The CPU was not the limit: 8 workers each held for ~9 ms. Laravel Rust has no such ceiling: a request
waiting on its database pool (20 connections) is a parked future, not a parked process.

Running nodes inside the server, as Laravel Rust does, removes the ceiling and the crossing, but an abort,
a stack overflow or an endless loop in one node then takes down every request on that server. Workers keep
that isolation; what they lack is concurrency.

## Decision

A worker that can take many requests at once says so, and the host sends it as many as it can take.

**Protocol** (every addition is ignored by a worker that does not know it):

- Each request line carries `"id"`, a number unique on that worker. The host's reply to a `ctx.sql` call
  carries the `"id"` of the request that made it.
- A concurrent worker writes the request's `"id"` in every frame it writes: the response and each call.
- The probe (ADR 0019) is a request with `"id": 0`. A worker whose answer carries `"id": 0` is concurrent
  and takes up to 64 requests at once; any other worker takes one, as before, and its frames belong to the
  one request it holds.
- A concurrent worker whose answer also carries `"yields": "calls"` takes another request only while each
  request it holds waits on the host's answer to a call. Its handlers hold their thread while they run
  (a synchronous HTTP client, a sleep), so it has no thread free to read a request at any other time.

**Host:** each worker has a writer task (it owns stdin and writes whole lines, so a cancelled request can
never leave half a line) and a reader task (it owns stdout and hands each frame to the request whose id it
carries). A request reserves a unit of a worker's capacity, which the reader gives back when that request's
response comes in. The host also counts the requests a worker is running, that is not waiting on a call:
a `"yields": "calls"` worker has room only while that count is zero. The pool prefers an idle worker,
starts another when none is idle and the pool can grow (eight per CPU for workers whose requests hold
them, one at a time or at calls; one per CPU for event loops), and otherwise sends the request to a
worker with room or waits for room.

**Cancellation** (a client gone, a `timeoutMs` passed) no longer kills the worker. The request is dropped
from its routes: a `ctx.sql` call it makes after that is refused with `cancelled`, and its response is
discarded. A worker that 2 s later has answered neither that request nor any other is stuck, and is
killed: a stuck handler would otherwise hold its capacity for good. A concurrent worker that keeps
answering its other requests is left to finish the cancelled one.

**Shims:** the JavaScript bootstrap (Node.js and Bun) runs requests concurrently on its event loop. The Rust
shim runs each request on the thread that read it, and answers the probe with `"yields": "calls"`. While a
request waits on a call, its thread reads stdin itself when no other thread is reading: a reply for
another request is handed to that request's thread, and a request goes to an idle thread or a new one.
A request alone therefore never changes threads; a first version that read stdin on one thread and ran
each request on another cost the worker 0.05–0.07 ms more CPU per request than one at a time, and this
one 0.01 ms (see Consequences). A reply wakes only its own thread: waking every waiting thread, up to 64 a
worker, cost the worker up to 1 ms per request under overload.
Python and the other ten shims stay one at a time (Go, Java, Kotlin, C# and Elixir no longer: see the addendum): their handlers were written for that, and threads
would change what they may assume about shared state.

## Consequences

- The database pool, not the worker count, bounds how many JavaScript and Rust requests wait on the database
  at once, as in Laravel Rust.
- A JavaScript handler that blocks the event loop delays the other requests on its worker; one per CPU
  keeps the other CPUs free.
- A Rust handler that blocks (a synchronous HTTP call, a sleep) holds only its own worker: the next request
  goes to another, started if need be, as with one-at-a-time workers. A request sent at the moment another
  request's call is answered may still wait behind that request until it ends or makes its next call.
- CPU per request of the chirper's Rust nodes, 600 req/s, database local, Docker Linux on 1 CPU, mean of 3
  interleaved rounds (ms):

  | | One at a time (`b536ccb9`) | Thread per request, stdin on its own thread | Thread that read it |
  |---|---|---|---|
  | Rust worker, feed (3 statements) | 0.151 | 0.216 | 0.165 |
  | Rust worker, detail (1 statement) | 0.043 | 0.094 | 0.055 |
  | Whole container, feed | 0.929 | 0.948 | 0.916 |
  | Whole container, detail | 0.493 | 0.546 | 0.528 |

  Handing each request and each reply to another thread cost what waking a thread costs in a VM; reading
  on the thread that waits removes most of it.
- The feed of Context (`pg_sleep(0.001)` before each statement), 1,600 req/s offered for 30 s, 2 rounds: a
  reply waking every waiting thread served 671–697 req/s at 0.96–0.99 ms of worker CPU a request; waking
  only its own thread, 1,098–1,124 req/s at 0.15–0.17 ms.
- With the database 0.5 ms away each way, the three-statement feed at 800 req/s on a 1-CPU quota served
  601–675 req/s waking every thread and 494–540 waking one (6 rounds), at 1.17 against 0.76 ms of CPU a
  request: the extra wakeups kept the VM's CPUs awake, so the server's own wakeups cost less. Pinned to one
  CPU the two served the same (434–450 req/s); below the limit their CPU and latency are the same.
- Cancellation costs no process start under overload.
- A handler that blocks its worker after its request was cancelled takes down the other requests of that
  worker 2 s later; they were stalled already.

## Addendum (2026-12-20): Go, Java, Kotlin, C# and Elixir (BLOK-93)

These five workers answer the probe with `"id": 0` and no `"yields"`, so the host sends each up to 64
requests at once, one worker per CPU (Elixir: one BEAM in all, whose schedulers already use every CPU;
BLOK-41). Their main thread (goroutine, BEAM process) only reads stdin: a
request goes to a goroutine (Go), a virtual thread (Java and Kotlin on Java 21+, else a cached pool of
threads), a dedicated thread (C#, `TaskCreationOptions.LongRunning`, so a blocked handler never starves
the thread pool) or a BEAM process (Elixir), and a reply goes to the request whose id it carries. A
handler that blocks therefore holds only its own thread: unlike the Rust shim, the reader is never busy
running a request. Every frame is one write under one lock (one `IO.binwrite` in Elixir), so frames
from many requests never interleave. A request's calls run one at a time (its replies carry only its
id). In Java the lock around them is a `ReentrantLock`: a virtual thread waiting inside `synchronized`
pins its carrier thread, and eight such waits held every carrier of a 4-CPU machine.

A request without an id (a host older than this ADR) still works: its frames carry none.

## Not decided here

- Concurrency for Python (threads), Swift, Dart, Ruby and PHP.
- Running nodes inside the server, per node, for those who accept losing isolation.
