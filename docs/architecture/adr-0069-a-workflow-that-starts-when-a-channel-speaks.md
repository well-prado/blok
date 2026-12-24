# ADR 0069: A workflow that starts when a channel speaks

Status: accepted (2026-12-24). Issue: BLOK-328. Builds on ADR 0050 (`publish`) and ADR 0064 (live routes).

## Context

Some background work is a look at a table: pick the runs that are ready, send what is waiting. A cron does it
once a second at best, so the work waits up to a second. A queue starts at once, but it wants a job per
thing to do, and here the rows are already the list. A live route hears a commit in a few
milliseconds, and no background workflow could.

## Decision

`"trigger": { "channel": { "on": ["jobs"], "every"?: "15s", "body"? } }`, run under `--workers`.

- **A notice is a hint, and the database is the truth**, as in ADR 0064. The run gets the trigger's `body`, never the message.
  A lost message costs at most `every`.
- **One replica holds the workflow.** Every replica hears a notice and none can tell whether another already
  answered it. So one holds a lease (15 s, renewed every 5 s) and is the only one that listens and runs. A notice costs no
  write to the lease. A holder that stops gives the lease back; one that dies is replaced when it runs out.
- **It runs once when it takes the lease**, for what was said while nobody held it. It listens before that run.
- **One run at a time, and notices gather.** What is said during a run starts one more after it, however much was said. Runs
  start at least 20 ms apart.
- **A run that is told to wait has ended, for this purpose.** A `wait`, or a retry of a durable run, does not hold the next one.
- **Names are plain text** (there is no request to read), and closed to `/__blok/realtime` as a live route's are: a stranger who
  publishes could start runs.
- **A workflow that always tells its own channel is refused** by `check`: it would run without end. Under an `if` it may, to say
  that there is more.
- **A frozen app is not woken for `every`** (ADR 0057). While it is frozen it writes nothing, and it runs once when it thaws.
- `BLOK_CRONS=off` turns these off too: both start background work by themselves.

At most one run at a time holds while the holder renews its lease. A process paused past it, in the middle of a run, may
overlap with the one that replaced it, so a run claims its rows, as with a cron or a queue.

## Alternatives

- **A lease per notice**, as a cron has per tick. A notice has no id that two replicas share, and each would cost a
  write.
- **Every replica runs, and the rows' locks sort it out.** Each notice would cost a run per replica.
- **A cron below one second.** It looks at the database all day to save the wait, and still waits.
- **Pass the message as the body.** Then a lost message is lost work, and gathering would have to keep them all. That is a queue.

## Measured

Two replicas on one Postgres, a debug build, 100 commits 80 ms apart, sent to each replica in turn: 101 runs (one at the start). From the
insert, before its commit, to the first write of the run: 4.4 ms at the median, 5.5 ms at p95, 7.5 ms at most.
