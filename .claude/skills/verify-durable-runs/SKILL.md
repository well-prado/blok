---
name: verify-durable-runs
description: Model-check BLOK durable runs (leases, generations, `started` events, ctx.stepStarts, first-write-wins steps) with TLA+. Use when a change touches the run journal, claims, leases, JournalLayer, count_step_starts, insert_event/insert_steps, or what ctx.stepStarts promises.
---

# Verify durable runs (TLA+)

## The promise it guards

`AGENTS.md` tells authors: send an effect whose receiver takes no idempotency key only when
`ctx.stepStarts` is 1. That is safe only if **no two executions of one step ever both see
`stepStarts == 1`**, even when a worker loses its lease mid-step and another claims the run. If it
breaks, a customer is charged twice. The model also checks that a stored step never changes (every
replay reads the same result) and that a run ends unless every generation was spent.

## Run it

```bash
scripts/verify-tla.sh             # every config against what it must do (about 10 s; Java 11+)
scripts/verify-tla.sh durable-runs   # one config, full TLC output with any counterexample
```

`ok` lines only means pass. The script downloads `tla2tools.jar` v1.8.0 once into
`~/.cache/blok/` (`TLA2TOOLS_JAR` overrides).

| config | models | must |
|---|---|---|
| `durable-runs` | the code as it is: SQLite (one writer) and Postgres with `FENCE_LOCK` | pass |
| `mutation-postgres-no-lock` | Postgres without the row lock (the code before BLOK-101) | fail `OneFirstStart` |
| `mutation-unfenced-start` | `started` appended without the generation fence | fail `OneFirstStart` |
| `mutation-unfenced-save` | `save_step` without the fence, last write wins | fail `StoredStable` |
| `mutation-unread-replay` | a later generation does not read the stored step | fail `NeverRerun` |
| `mutation-settle-any` | an error raised after acting is listed in `nothingDone` | fail `OneFirstStart` |

A mutation that stops failing means the model lost its teeth: fix the model, never the config.

## What the model covers (and the code each part points to)

`verify/tla/DurableRuns.tla`, one step with effects, up to 3 workers and 4 generations:

- `Claim`: `claim_runs` / `start_run` on a free or expired lease bump `generation` (`crates/blok-store-sql/src/journal.rs`). A worker that lost its lease keeps running (a paused VM).
- `Replay`: `JournalLayer::call` reads `get_step` first, then `earlier_starts` (0 in generation 1, else `count_step_starts`) (`crates/blok-engine/src/layers.rs`).
- `StartAtomic` / `StartCheck`+`StartInsert`: `insert_event` (`journal.rs`). Atomic on SQLite, and on Postgres because of `FENCE_LOCK` (`FOR SHARE` on the run's row); split when the lock is missing.
- `Effect`: the handler with `ctx.stepStarts = earlier + 1` (`RetryTimeoutLayer` adds in-generation tries on top; not modelled, they come after a reported failure, see `ctx.attempt`).
- `Refused` / `Fail`: the start ends before acting (the handler raises a code in the contract's `nothingDone`, or the host stops the step before calling the handler and `JournalLayer::failed` appends `not_run`; the fenced event settles the start, which `count_step_starts` leaves out), or the handler fails after it may have acted.
- `Save`: `save_step` / `insert_steps`, fenced, `ON CONFLICT DO NOTHING`.

Left out: several steps, `wait`/signals, `undo`, workflow versions, transaction blocks (their own
marker fences them, `insert_block_marker`), in-generation retries. A pass covers this model at these
bounds, not the whole engine.

## Reading a result

A violation prints a numbered trace of states. Retell it in the code's words (which worker claimed,
counted, appended, sent) before deciding. Read every result with the pstack `/statechart` skill: it
shows a violation as its shortest path and, on a pass, how the run moves between states.

- If the trace is something the code can do, it is a real bug: report it, do not weaken the model.
  The Postgres race was found this way and confirmed with two connections on Postgres 16
  (`crates/blok-store-sql/tests/fence_lock.rs` reproduces it and fails without `FENCE_LOCK`).
- If a step in the trace is something the code cannot do, the model is wrong: fix the action and
  say which line of code it now follows.

## Changing the code on purpose

When a change to the files above is intended, update the action it maps to, rerun, and keep every
mutation failing. Then move the sync commit below forward, only after confirming the model
describes the code at the new commit.

Covered files: `crates/blok-engine/src/layers.rs` (`JournalLayer`), `crates/blok-engine/src/ports.rs`
(`RunJournal`), `crates/blok-store-sql/src/journal.rs` (`start_run`, `claim_runs`, `insert_event`,
`insert_steps`, `count_step_starts`, `FENCE_LOCK`), `crates/blok-store-memory/src/lib.rs`.

Last confirmed against: `85a1c6209717c35102dd3a03cdce39258b6bd40d` plus the BLOK-101 and BLOK-259 changes.
