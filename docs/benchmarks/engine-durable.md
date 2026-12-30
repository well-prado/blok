# Durable engine benchmarks

## Push wake-ups (CLOUD-36, P0-13)

What it measures: how long a run waiting for a signal takes to finish after the signal is
accepted. Two `blokctl serve --workers` replicas share one Postgres 16; each run starts on one
replica and gets its `paid` signal on the other, one run at a time, and the time is taken from the
signal's `202` to `status = 'completed'` in `blok_runs` (read every 2 ms). Workers poll every
1,000 ms (`--poll-ms` default) in both rows.

| 40 runs, debug build, one 4-core container | p50 | p99 | max |
|---|---|---|---|
| Polling only (`BLOK_PUSH_WAKE=0`) | 117.9 ms | 920.0 ms | 920.0 ms |
| Push wake-ups (default) | 8.0 ms | 13.8 ms | 13.8 ms |

With polling only, a signalled run waits for the next claim of some replica: up to the poll
period, less when another claim happens to come first. With wake-ups, the replica that took the
signal wakes its claimer at once and the other hears `NOTIFY blok_wake` from the trigger; the rest
is the claim, the second step and the journal writes.

Reproduce: `crates/blok-cli/tests/resilience_push_wake.rs` (`--ignored`, needs `initdb` and
`pg_ctl`; `BLOK_RES_RUNS` sets the number of runs). It runs in CI's resilience step and fails if
the push p50 passes 150 ms or any run 2 s. Since BLOK-239 the push side polls every 10 s, so a
lost wake-up shows as seconds.

## Reads stored before an outside effect (BLOK-751)

What it measures: commits and bytes written ahead (the WAL) of one durable run, before and after a step with outside effects stores what the run read as it starts
([ADR 0022](../architecture/adr-0022-durable-runs-v2.md)). The nodes answer at once, so all the work is the journal's. SQLite in a file, and PostgreSQL 17 on the same machine (an Apple laptop with
other work on it, optimised build without LTO), 15 to 300 runs of each.

| One run | SQLite: commits | SQLite: KB | Postgres: commits | Postgres: KB |
|---|---|---|---|---|
| 3 reads | 3 → 3 | 73 → 73 | 2 → 2 | 2.9 → 2.9 |
| A read, then an effect | 4 → 4 | 80 → 88 | 4 → 4 | 2.9 → 2.9 |
| Three times a read, then an effect | 8 → 8 | 120 → 145 | 8 → 8 | 5.5 → 5.5 |
| `each` with 200 effects, one at a time | 402 → 402 | 3,727 → 3,734 | 402 → 402 | 179 → 186 |
| `each` with 200 reads, then one effect | 4 → 4 | 150 → 159 | 4 → 4 | 91 → 91 |
| `each` with 200 times a read and an effect, one at a time | 402 → 402 | 3,978 → 5,605 | 402 → 402 | 268 → 275 |
| The same, 16 at a time | 402 → 402 | 3,962 → 5,617 | 402 → 450 | 293 → 308 |
| 8 branches of a read and an effect | 18 → 18 | 208 → 274 | 18 → 19 | 12.7 → 13.4 |

- The reads move from the commit that ends the step to the one that starts it, so there is no commit more. Only branches side by side add some, when one ends a read while another gets ready to act.
- SQLite writes more bytes when each effect follows a read of its own: whole pages, and those of the steps' table now change in both commits.
- The time varied more between rounds (up to twice) than between the versions, but for one case: on SQLite the `each` with a read before each effect went from a median of 55 to 81 ms for the
  200 items, some 0.15 ms an item. No difference showed for reads alone or for effects with no read between them.

Reproduce: `cargo test --release -p blok-store-sql --test reads_before_effects_cost -- --ignored --nocapture`, with `BLOK_TEST_POSTGRES_URL` for Postgres (a superuser of a server with
`pg_walinspect` that does nothing else).
