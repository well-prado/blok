# The Elixir worker in the 13-language image (BLOK-41)

The BEAM flags that stop Elixir workers from busy-waiting (`--erl "+sbwt none +sbwtdcpu none
+sbwtdio none"`, ADR 0019) were measured in a Node.js + Elixir project. This page measures them in
the image `blokctl deploy init` writes for all 13 languages, beside that two-language image. They
hold there: 30% less BEAM CPU per request than the BEAM defaults, a lower p99, and no CPU at idle.
The same runs found that the pool's second Elixir process cost 58 MiB and bought nothing, so an
Elixir pool now runs one BEAM.

**Machine.** One shared 4-core Xeon VM (2.1 GHz), 15 GB RAM, cgroup v1, Docker 29. Other agents
ran builds on it throughout, so throughput moved by up to 2× between identical runs. Every
configuration ran 3 times, interleaved with the others. Each cell is the median, with the range in
parentheses. Trust CPU per request and memory more than requests/s.

**Images.** `scripts/deploy-image-e2e/run.sh` made the app: one node per language, each running
`SELECT version()` through `ctx.sql` on Postgres 16, behind `POST /<lang>`. Its Dockerfile comes
from `blokctl deploy init --target fly`. `full` has all 13 languages and `small` has only
`nodejs elixir`. Debian trixie, Erlang/OTP 27, Elixir 1.18.3. Every route of `full` answered 200.
The sandbox's proxy refused Hex (503) and pub.dev (TLS) from build containers, so two changes made
the build possible here. The Elixir handler dropped its Jason import. The build ran one stage at a
time and pruned between stages, to fit the disk. The image contents did not change.

**Method.** Run `bench/elixir-image/bench.py` (as root) against a built image, and turn its output
into tables with `bench/elixir-image/summarize.py`. The header of `bench.py` gives every knob. Each
run did the following:

1. Start the app with `docker run --cpus=2` against Postgres (`--tmpfs` data dir).
2. Call each route once, then warm the Elixir pool with 2,000 requests.
3. Read the container's cgroup CPU and each process's CPU, PSS and thread count over 30 s of idle.
4. Send `ab -k -c 16` to `/elixir`: 6,000 requests, or 20,000 in the later runs.
5. Load `/elixir` and `/nodejs` with 16 clients each for 15-20 s, then measure idle again.

The variants pass `ERL_ZFLAGS` to the app, which the BEAM applies after the worker's own `--erl`
flags. `erlang:system_info(emu_args)` lists both, in that order, and the last value wins:

| variant | BEAM flags |
|---|---|
| default | `+sbwt medium +sbwtdcpu short +sbwtdio short` (the BEAM's defaults, as before the tuning) |
| tuned | `+sbwt none +sbwtdcpu none +sbwtdio none` (what `blokctl` passes) |
| s1 | tuned plus `+S 1:1 +SDcpu 1:1 +SDio 1` |

## The busy-wait flags in both images (2 CPUs, 6,000 requests)

| image | variant | idle container CPU ms/s | Elixir req/s | p50 / p99 ms | BEAM CPU ms / 1k req | container CPU ms / 1k req | BEAM PSS MiB |
|---|---|---|---|---|---|---|---|
| small | default | 3.4 (3.2-3.4) | 3028 (2891-3540) | 4 / 30 (21-30) | 388 (323-427) | 566 (532-660) | 119 (2 procs) |
| small | tuned | 3.5 (3.4-3.5) | 2281 (2158-4499) | 7 / 17 (11-20) | 272 (240-275) | 517 (437-555) | 119 (2 procs) |
| small | s1 | 3.4 (3.3-3.4) | 3208 (2954-5016) | 5 / 12 (9-17) | 202 (185-278) | 418 (398-621) | 111 (2 procs) |
| full | default | 6.4 (6.2-6.9) | 3444 (2733-3448) | 4 / 21 (11-29) | 363 (325-378) | 564 (560-580) | 117 (2 procs) |
| full | tuned | 6.4 (6.4-6.6) | 3381 (2333-4332) | 4 / 13 (11-18) | 255 (220-270) | 462 (432-521) | 118 (2 procs) |
| full | s1 | 6.5 (5.9-6.9) | 2745 (2002-2875) | 5 / 17 (16-21) | 230 (197-267) | 494 (422-590) | 110 (2 procs) |

- In the full image the flags cut BEAM CPU per request by 30% (363 → 255 ms per 1,000 requests)
  and p99 from 21 to 13 ms. That matches the two-language image (388 → 272 ms, p99 30 → 17 ms)
  and the original change's echo-node runs (18% less container CPU).
- At idle the BEAM used 0-0.3 ms of CPU per second in every variant. The busy-waiting happens only
  between requests under load, so there is nothing at idle for it to take from the other workers.
- The full image at idle used 6.4 ms/s of CPU in total, 0.6% of one CPU. Java (2.6 ms/s) and Bun
  were the largest users, and Elixir was below 0.3. Its PSS, by process: two BEAMs 118 MiB, two
  JVMs 57, `blokctl` 34, .NET 30, Bun 20, Ruby 17, PHP 15, the Swift worker 15, the Go and Rust
  workers 5, Dart 5. The two BEAMs held 40% of the workers' memory.
- `s1` cut BEAM CPU by another 10-25%. It also limits each BEAM to one scheduler, which takes away
  the parallelism a single BEAM needs (next section), so `blokctl` does not pass it.
- With Elixir and Node.js loaded at once, the runs varied too much to rank the variants. No
  variant starved Node.js.

## One BEAM per pool

A concurrent worker takes up to 64 requests at once (ADR 0025), and its pool starts one process per
CPU. A BEAM runs each request in its own Erlang process on every scheduler, and it starts one
scheduler per CPU. So N CPUs meant N BEAMs with N schedulers each, and every BEAM costs about
58 MiB. A run with `BLOK_WORKER_POOL_SIZE=1` (20,000 requests, 2 CPUs) gave a single BEAM the
same throughput as two, at half the memory. The change below makes that the default for Elixir.

`full` is main's `blokctl`. `full-one` is the same image with this change's `blokctl`, where an
Elixir pool's `max_processes` is 1. Tuned flags, 20,000 requests:

| image | CPUs | BEAM procs | BEAM PSS MiB | Elixir req/s | p50 / p99 ms | BEAM CPU ms / 1k req | container CPU ms / 1k req | mixed: Elixir / Node.js req/s |
|---|---|---|---|---|---|---|---|---|
| full | 2 | 2 | 118 (118-118) | 3473 (3292-4164) | 4 / 14 (12-15) | 312 (262-324) | 571 (480-604) | 1667 / 2418 |
| full-one | 2 | 1 | 60 (60-61) | 3555 (3340-3725) | 4 / 9 | 280 (264-294) | 549 (519-581) | 1675 / 2902 |
| full | 4 | 4 | 235 (230-238) | 3803 (3514-4343) | 4 / 12 (11-13) | 285 (247-314) | 572 (503-624) | 1807 / 2847 |
| full-one | 4 | 1 | 62 (62-64) | 4093 (3734-4311) | 4 / 8 (7-8) | 240 (222-256) | 495 (473-540) | 1829 / 3626 |

- Memory: 118 → 60 MiB at 2 CPUs and 235 → 62 MiB at 4. Before the change the memory grew with
  the CPU count. On a 32-CPU host the pool reached 32 BEAMs, each running 32 schedulers.
- Throughput stayed the same or rose, p99 fell (14 → 9 ms, 12 → 8 ms), and BEAM CPU per request
  fell 10-16%. Node.js, loaded beside Elixir, served 20-27% more requests.
- A single BEAM still uses every CPU. In the image at `--cpus=2`, one CPU-bound task took
  1,834 ms and two at once took 2,766 ms, not 3,668.
- The trade-off: a crash or a stuck handler that gets its BEAM killed now fails every in-flight
  Elixir request, not only the ones sharing its process. Those requests fail with the retryable
  `worker_lost`, which a durable run retries. More than 64 Elixir requests in flight now wait for
  room in that one process.

## Rerun

```bash
KEEP=1 CA_BUNDLE=... BLOKCTL=target/release/blokctl scripts/deploy-image-e2e/run.sh   # ends with "kept: ... image <image>"
sudo bench/elixir-image/bench.py --image <image> --variants tuned,default,s1 --mixed nodejs > runs.jsonl
bench/elixir-image/summarize.py runs.jsonl
```
