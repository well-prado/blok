# `blokctl dev` on a big project (BLOK-39)

A report said `blokctl dev` got slow with hundreds of files. This measures it.

## How

`scripts/dev-reload-bench/bench.sh <blokctl> [N]` writes a project with N Node.js nodes and N HTTP
workflows (`gen_project.py`, the grouped `v1/<group>/` layout), starts `blokctl dev` and prints:

- `boot_ms`: from the start of `blokctl dev` until `/ready` answers;
- `idle_cpu_percent`: CPU of the `blokctl` process over 10 s with nothing changing;
- `workflow_edit_to_served_ms`: from one workflow's route edit until the new route answers;
- `same_workflow_again_ms`: the same, for a second edit of that workflow;
- `handler_edit_to_served_ms`: from one handler edit until its route returns the new output.

Release build, 4-core shared VM, median of 3 runs (raw runs in the PR).

## Numbers

| N nodes + N workflows | build | boot | idle CPU | workflow edit | same workflow again | handler edit |
|---|---|---|---|---|---|---|
| 300  | before | 129 ms | 2.3 % | 466 ms | 304 ms | 13 ms |
| 300  | after  | 125 ms | 1.5 % | 376 ms | 269 ms | 11 ms |
| 3000 | before | 630 ms | 17.3 % | 994 ms | 831 ms | 12 ms |
| 3000 | after  | 603 ms | 3.1 % | 1359 ms | 861 ms | 15 ms |

At 1000 + 1000 (one run each): idle CPU 7.4 % before, 1.7 % after.

## What it showed

- **Hundreds of files are not slow.** At 300 + 300, boot is about 130 ms, a workflow edit is
  served in under half a second and a handler edit about 10 ms after the write.
- **The watcher was the only idle cost, and it grew with the project.** With `BLOK_DEV_WATCH=0`
  the idle process used no CPU at all; with it, 17 % of a core at 3000 + 3000. It polls (no OS
  file-notification crate is vendored), and each poll opened every folder and stat'ed every file
  four times a second (about 10 000 syscalls a poll at that size).
- **A workflow edit rebuilds the whole engine**: about 50 ms at 300 workflows and 630 ms at 3000
  (`blok: reloaded N workflow(s) (X ms)` in the log). Below a few thousand workflows that is
  under the time a save takes to settle.
- **`schemas/`, `queries/` and `templates/` were not watched**, although the engine reads them
  when it is built: editing a query or a template in dev changed nothing until a restart.

## What changed

- A full scan now runs at most every 50 times its own duration (2 % of a core), between 250 ms
  and 2 s; the 32 files edited last are still checked every 250 ms, so editing the file you are
  working on stays as fast as before. On a few hundred files nothing changes; at 3000 + 3000 the
  first edit of a file not touched before can take up to about 2 s more to be seen.
- `schemas/`, `queries/` and `templates/` are watched (every file in them), and an edit there
  rebuilds the engine like a workflow edit.

## Reloading only the edited workflow (BLOK-181)

At 3000 workflows the whole-engine rebuild took about 600 ms (`blok: reloaded 3000 workflow(s)`),
measured stage by stage: reading and parsing every contract and workflow about 190 ms,
registering the nodes 40 ms, checking and sealing every workflow 145 ms, the HTTP surface 140 ms
(75 ms of it writing the OpenAPI document) and dropping the previous router 30 ms.

A batch of edits that touches only `workflows/` files now reloads only them
(`dev_generation.rs`, `Engine::with_workflows`, `recheck_workflows`):

- the edited files are read again; every other workflow is kept as it was parsed;
- the edited workflows and every workflow that calls one (ADR 0035, transitively) are checked
  again; the others keep their checked shape, and route, queue and tool conflicts are still
  checked across all workflows;
- those workflows get a new plan, every other plan is kept, and nodes, layers and the journal
  are shared with the engine being replaced. A run that started before keeps its plan (ADR 0022);
- the HTTP surface is rebuilt around the new engine, and the OpenAPI document is written when
  `/openapi.json` is first asked for, not on every build. The old router is dropped off the
  async workers.

A contract or handler file added or removed, `schemas/`, `queries/`, `templates/`, a change to
`blok.json`, `blok.lock` or `.blok/connections.secret.json`, and the first reload after a failed
one still rebuild the whole engine.

Same method (`bench.sh`, release build, same shared 4-core VM, 3 runs each; the reload is the
`blok: reloaded ...` line, two per run):

| N nodes + N workflows | | reload (median of 6) | workflow edit served | same workflow again |
|---|---|---|---|---|
| 300  | before | 55 ms | 613 ms | 271 ms |
| 300  | after  | 6 ms | 322 ms | 215 ms |
| 3000 | before | 603 ms | 1264 ms | 1190 ms |
| 3000 | after  | 61 ms | 942 ms | 437 ms |

What is left at 3000 grows with the project but is cheap per workflow: the axum router is built
again for every route (about 15 ms for 3000 routes measured alone), conflicts are checked across
every trigger, and the workflow list is copied (3 ms). The edit-to-served times are mostly the
watcher: a 250 ms poll, a 150 ms settle, and up to 2 s for the first edit of a file at 3000 + 3000.

## Left for later

- ~~Native file notifications~~ Done (BLOK-195): `notify` (CC0-1.0, now allowed in `deny.toml`)
  wakes the scan on an edit, so an idle `dev` scans once every 5 s and the first edit of any file
  is seen as fast as the others; the poller above stays for platforms and mounts without events
  and for `BLOK_DEV_WATCH=poll`.
