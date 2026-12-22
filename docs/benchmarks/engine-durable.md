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
