# Formal verification of the BLOK core (BLOK-101)

Two checks of the core every node runs on, each with a project skill that says when and how to run
it and how to read a result:

| what | tool | command | skill |
|---|---|---|---|
| Durable runs: two executions of a step never both see `ctx.stepStarts == 1`; a stored step never changes; a run ends | TLA+ (TLC) | `scripts/verify-tla.sh` | `.claude/skills/verify-durable-runs` |
| Cron fields and next runs (every short input), property arithmetic exact and panic-free | exhaustive tests + Kani | `scripts/verify-kani.sh` | `.claude/skills/verify-domain-bounds` |

## Finding

The TLA+ model found that on Postgres a worker that had lost its lease could append its `started`
event after the new holder counted the step's starts: `insert_event`'s `INSERT .. WHERE EXISTS`
reads a snapshot under READ COMMITTED and locks nothing. Both holders then ran the effect with
`ctx.stepStarts` 1, the case `AGENTS.md` says is safe for an effect without an idempotency key.
Confirmed with two connections on Postgres 16, fixed with a share lock on the run's row
(`FENCE_LOCK` in `crates/blok-store-sql/src/journal.rs`), guarded by
`crates/blok-store-sql/tests/fence_lock.rs` (runs with `BLOK_TEST_POSTGRES_URL`, fails without the
lock) and by the model's `mutation-postgres-no-lock` config.
