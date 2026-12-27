# ADR 0082: a workflow that runs once for each published version

- **Status:** Accepted
- **Date:** 2026-12-27
- **Issues:** BLOK-473

## Context

Work a new version needs once (a sync with a provider, a backfill) had no place. A migration is SQL and holds `/ready`. A cron runs by the clock. A command
of the deploy platform has no journal, no retries and no history, and each platform has its own. Apps wrote their own mark in a table, and
got it wrong with three replicas.

## Decision

`"trigger": { "release": {} }`, run under `serve --workers`, in the background.

- **The version is the app's files.** The first 16 hex digits of a SHA-256 over `blok.json`, `blok.lock` and the folders an app is made of. No variable to
  set, the same on every platform, and a restart is never a new version.
- **One mark for each workflow and version**, written first by whichever replica comes first (`blok.release`, the last 200 kept). The run's id is made from the version and the workflow
  too (`release:<version>:<workflow>`), so a crash between the mark and the run, or two replicas at once, still make one run.
- **It is a durable run**, claimed, tried again and shown as any other, with `started_by` `release`.
- **`/ready` does not wait.** A run may take minutes, and a platform that waits would call the publication failed.
- **Going back runs nothing.** The older version has its mark.
- `dev` does not start it: every edit would be a version.

## Alternatives

- **`BLOK_DEPLOY_ID` as the version.** Publishing the same files again, to change a variable, would run it again, and only BLOK Cloud sets it.
- **The version of `package.json` or a tag.** Nobody remembers to raise it, and then the work silently does not run.
- **Before `/ready`, as a migration.** It holds the publication for as long as a provider takes to answer. What must be there first is a migration.
- **An option to run again on the way back.** Left out until somebody needs it; a rerun does it today.

## Conformance

`crates/blok-cli/tests/release_trigger_e2e.rs`: `serve --workers` as real processes, on SQLite and with three replicas on Postgres. One run for a version whose provider first fails, none
for the same files again, one for changed files, none on the way back.
