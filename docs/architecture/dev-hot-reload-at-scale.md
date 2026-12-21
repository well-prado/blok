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

## Left for later

- ~~Native file notifications~~ Done (BLOK-195): `notify` (CC0-1.0, now allowed in `deny.toml`)
  wakes the scan on an edit, so an idle `dev` scans once every 5 s and the first edit of any file
  is seen as fast as the others; the poller above stays for platforms and mounts without events
  and for `BLOK_DEV_WATCH=poll`.
- Rebuilding only the edited workflow instead of the whole engine would matter past a few
  thousand workflows.
