# 24 hours under load

Two `blokctl serve --workers` replicas on one Postgres, 40 requests a second for 24 hours (BLOK-57). The question: do
memory, connections and latency stay flat, and does every order end exactly once?

**First round, 2026-12-22 06:35 to 2026-12-23 06:35 UTC, v3.0.0-beta.14: no order was lost, doubled or left open, but the
test did not pass.** Memory, connections and p99 ended above their limits, and the round was disturbed (see below), so it
neither shows a leak nor rules one out.

## Setup

- One Azure `Standard_B2pls_v2` VM (2 arm64 cores, 4 GB) with a 64 GB Standard SSD; the load, a fake payment provider,
  Postgres 16 with its default settings and both replicas share it.
- The app in `scripts/soak/app`: 60 % reads, 40 % durable checkouts that call the provider (one in twenty declined, so
  undone), a queued job in Node.js and one in Python for each paid order, and a cron every minute.
- `scripts/soak/soak.mjs` sends the load and samples every minute. It compares the last tenth of the run with the second
  one and fails when memory or connections grew more than 10 % plus a small slack, or p99 more than 50 % plus 5 ms.

## Results

| | |
|---|---|
| Requests | 3,456,001 |
| Orders paid, each with one charge and one receipt | 1,313,338 |
| Orders declined and released | 69,123 |
| Orders or runs left open, receipts left in the queue | 0 |
| Cron runs | 1,440 in 1,440 minutes |
| Wrong answers | 5 (`500`), all in the second Postgres was restarted |
| Latency, median of the minutes | p50 1.6 ms, p99 110 ms |
| Minutes with p99 above 1 s | 81 of 1,440, the worst 17.7 s |
| CPU | 19 % average, 50 % at most |
| Database at the end | 13.6 GB, about half of it traces |

| Sampled every minute | Second tenth | Last tenth | Limit | |
|---|---|---|---|---|
| Replica 1, host process (MiB) | 45.9 | 55.2 | 55.4 | passed |
| Replica 1 with its workers (MiB) | 173.5 | 215.9 | 200.8 | failed |
| Replica 2, host process (MiB) | 45.5 | 56.5 | 55.1 | failed |
| Replica 2 with its workers (MiB) | 189.8 | 223.4 | 218.8 | failed |
| Postgres connections | 31.9 | 38.0 | 36.1 | failed |
| p99 (ms) | 219.0 | 401.7 | 333.4 | failed |

Hour by hour, the memory rose in steps and not at a steady rate:

- Hour 5: 23 MiB in replica 1 and 12 in replica 2, when orders stopped repeating old ids and receipts were written again
  (see below).
- Hour 9: about 6 MiB in both host processes. Again in hour 18, the hour of the 17.7 s peak; part of it came back.
- From minute 600 on, each replica still grew by 0.29 and 0.45 MiB an hour, with a weak fit (R² 0.19 to 0.41).

## What went wrong

- **Ubuntu upgraded itself.** An automatic upgrade restarted Postgres and, twice, the test. That caused the five `500`s,
  and the 24 hours counted here start at the last restart.
- **The database was not empty.** After that restart the test went on with the rows of the interrupted round and repeated
  its order ids for the first 231 minutes. That covers most of the window the last tenth is compared with (minutes 145 to 288):
  against hour 5, the first with new orders only, the connections and both replicas with their workers stay within the
  limits, and replica 2's host process still fails. It also made the script report 1,672 cron runs: 232 were the first round's.
- **Slow minutes.** Two of the worst fall on Postgres checkpoints whose `fsync` took 15 to 20 s on the VM's disk. Most of
  the 81 have no confirmed cause: lock waits and slow statements were not logged.

The script now refuses a database that is not empty and reports the growth per hour. BLOK writes 6.6 % less WAL per
durable run since BLOK-242, and traces can go before their runs (`"retention": { "traces": "3d" }`).

## A faster round

To look for growth per request, the same test ran on one 4-core x86 container at 350 requests a second for 36 minutes:
756,001 requests, 22 % of the day's. The second column is the build with the queue fix below (BLOK-243).

| Last tenth of the run | v3.0.0-beta.20 | With the fix |
|---|---|---|
| Orders paid / receipts written | 287,337 / 258,122 | 287,338 / 287,338 |
| Jobs waiting at the end of the load | 31,771 | 1 |
| p50 / p99 (ms) | 33.3 / 221.1 | 1.5 / 20.2 |
| Wrong answers | 0 | 0 |
| Verdict | failed: receipts, p50, p99 | passed every criterion |

- **It found a queue that never caught up.** In minute 28 the `receipts` queue fell behind by 404 jobs. Each claim read and
  sorted every waiting job, so it only got slower. A claim now reads an index of the live jobs in order.
- **Memory.** With the fix the host processes ended 0.4 and 1.6 MiB above the second tenth, and each replica with its
  workers 10 to 11 MiB above it, within the limits. That points away from a leak per request in the host. It says nothing
  about growth with time: only a full, undisturbed day does.

## Run it

```bash
DATABASE_URL=postgres://user:password@127.0.0.1:5432/soak BLOKCTL=blokctl node scripts/soak/soak.mjs
```

`HOURS` (24), `RATE` requests a second (40) and `OUT`, the folder for the samples and `report.json`. It needs Node.js 24,
Python 3, `psql` and an empty database.
