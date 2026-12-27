# 3.0.0-beta.43 against 3.0.0-beta.42 (BLOK-650)

Every local benchmark of this folder, run again on both releases on 2026-12-27, to find what a release made slower. The
comparisons with other tools are in the page of each.

In short: requests, durable runs, queues, streams, `ctx.kv`, objects and the edge are as fast as before. **Three things cost more:**
a request after a quiet moment (fixed after beta.43), memory (2 to 5 MiB in a small app, 10 to 25 in one of 446 workflows) and the start (6 ms).

## How it was measured

- **The published binaries**, `blokctl` of each release from GitHub, in turns: beta.42, beta.43, beta.43, beta.42 and so on. The example
  programs of `ctx.kv`, streams and queues were built from each tag with the same compiler.
- **One machine:** a cloud container with 4 vCPUs (Intel Xeon 2.30 GHz) and 15 GB, that also ran Postgres 16 or 17 and the clients. Nothing
  else ran.
- **What counts as a difference:** beta.42 against itself, 16 rounds, came out 2.1% ± 3.4% apart. Less than about 5% says nothing here.

## Results

Median, and in brackets the lowest and highest run.

| | beta.42 | beta.43 |
|---|---|---|
| `GET` of a row, 50 connections, requests/s (5 rounds) | 13,542 (12,999 to 15,763) | 14,581 (12,628 to 16,684) |
| `POST` that inserts a row, 50 connections, requests/s (5 rounds) | 10,381 (8,839 to 11,408) | 9,765 (8,595 to 10,572) |
| The same `POST`, both up at once, 16 pairs | 1 | 1.028 ± 0.030 |
| CPU per `POST`, 16 pairs | 1 | 0.989 ± 0.032 |
| Durable workflow, burst of 2,000: p50 / p99 (ms) | 104 / 164 | 107 / 166 |
| Durable workflow, 20 a second: p50 / p99 (ms) | 29 / 43 | 29 / 42 |
| Queue, 1,000 jobs/s: p99 (ms, 3 runs) | 3.7 to 4.1 | 3.9 to 4.4 |
| Queue, 2,000 jobs/s: p99 (ms, 3 runs) | 18 to 35 | 25 to 35 |
| Queue, flood: jobs/s (3 runs) | 2,384 to 2,508 | 2,367 to 2,607 |
| `ctx.kv.get` from the cache, in a node: p99 (ms, Postgres) | 0.11 to 0.13 | 0.12 |
| `ctx.kv.set` in a node: p99 (ms, Postgres) | 0.65 to 0.77 | 0.71 to 0.78 |
| Stream, batches of 1,000 on Postgres: records/s | 94,840 to 94,878 | 90,717 to 96,548 |
| Objects, put / get 10 MiB: MiB/s | 713 to 726 / 4,859 to 4,966 | 738 to 748 / 5,220 to 5,242 |
| Edge, proxied over HTTP/2: requests/s | 77,206 to 81,943 | 78,243 to 78,430 |

The five rounds alone made the `POST` look 6% slower. The paired run was made to settle it, and it does not hold.

### What costs more

| | beta.42 | beta.43 | after the fix |
|---|---|---|---|
| Request after 2.4 quiet seconds, Postgres 5 ms away: median (ms, 16 samples) | 5.6 | **10.5** | 5.4 |
| Request right after another, the same (ms) | 5.1 | 5.4 | 5.2 |
| Start until `/ready`, Postgres on the machine: median (ms, 14 starts) | 35 | 41 | not changed |
| Start until `/ready`, Postgres 5 ms away (ms, 14 starts) | 138 | 159 | not changed |
| Memory of the container at rest (MiB) | 22.8 | 24.8 | not changed |
| Memory after the API load / after the durable load (MiB) | 39.6 / 45 | 41.3 / 50 | not changed |
| Memory of the Plane port (446 workflows) 8 s after its start (MB, RSS, 3 starts) | 131 to 134 | 142 to 156 | not changed |

- **The request after a quiet moment (BLOK-673).** Since workflows can be paused, a request read the paused ones from the database when the last
  read was over 2 seconds old: one round trip more, which on a database in the same machine is under 1 ms and does not show. An app
  with little traffic and a database across a network paid it on most requests. A replica now hears of a pause as it is made.
- **The start (BLOK-675)** sends the database the same statements as before. The new background work, which records the release and tells Studio
  the app is there, takes connections at the same time, and the program is 5.5 MB bigger. It is left as it is.
- **The memory (BLOK-686).** Since beta.43 an app reads all its workflows once more at each start, to record its release (BLOK-449). In the port
  of Plane that is about 10 MB, freed at the end and kept by the allocator for what comes next: with `serve --memory`, which records no release,
  both releases take 88 MB of their own. At the peak of the load the app took 341 MiB on beta.43 and 349 on beta.42. It is left as it is. The rest of
  the difference is pages of the program itself, which move by up to 10 MB with the state of the machine's file cache.
- A first start on an empty database also makes the tables of 7 new migrations: 2.4 s against 2.8 s with Postgres 5 ms away (one start each).

## What these numbers do not say

- **They compare two releases, on one small machine.** The rates are not what BLOK reaches elsewhere: clients, database and app shared 4 vCPUs.
- "5 ms away" is a proxy that holds each packet for 2 ms each way, and measured about 5 ms a round trip. A real network also varies.
- The objects and the edge had two runs of each release, the streams one to three.
- A leak over days would not show. That is what [the 24 hour soak](soak-24h.md) is for, and it did not run on beta.43.
