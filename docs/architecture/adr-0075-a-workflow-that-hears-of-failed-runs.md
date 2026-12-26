# ADR 0075: a workflow that hears of failed runs

- **Status:** Accepted
- **Date:** 2026-12-26
- **Issues:** BLOK-418

## Context

A step's `onError` handles its own failure, so telling somebody about any failure meant a copy of it in every step of every
workflow, and a run that killed its process never got there. Alert rules (ADR 0031) say that a rate is high, not which run failed. People ask for
"tell me when anything fails", written once.

## Decision

`"trigger": { "runs": { "on"?: ["failed", "stuck", "deadline_missed"], "workflows"?: ["billing/*"] } }`, run under `--workers`.

- **A note first, then a run.** The engine writes the failure to `blok_run_failures` before the run's own end, and the loop that
  claims runs starts the workflows that hear it. A crash after the note tells it later; a crash before leaves the run open, and its next try ends it.
- **A note counts only once its run ended.** One whose run is still open waits, and one whose run then ended well is dropped.
- **It starts once.** The new run's id names the failure (`told:<run>:<kind>:<at>:<workflow>`), and it is created as a child run is: a second
  start does nothing. A worker takes notes for a minute at a time, so another replica tells them if it dies.
- **It is a durable run like any other**, with its retries. It is not a hook inside the run that failed: that run is over, and a slow Slack never holds it.
- **Alike failures gather.** The same workflow, kind, node and code tell at once, then at most once a minute with a `count`.
- **An answer is no failure.** An error below 500 whose caller waits for it is not noted. After a 202, every failure is.
- **No loop.** A workflow with this trigger, and every run whose id holds `told:` (its children, its jobs by step key), note nothing.
- **It costs nothing where nobody listens**: an engine without such a trigger writes no note and makes no query.
- **Notes stay 8 days.** The next one told wakes an app that sleeps (`BLOK_WAKE_URL`).

## Alternatives

- **Scan `blok_runs` for failed rows.** It needs a mark on each run, finds nothing of runs that keep no journal, and cannot tell an
  answer from a failure.
- **A global `onError` in blok.json.** It would run inside the failing run: with its lease, its time and its crash.
- **A realtime channel per failure** (ADR 0069). A lost message would be a lost failure.
- **One run per failure.** A provider that is down would send thousands of messages, and be refused by the one that carries them.
