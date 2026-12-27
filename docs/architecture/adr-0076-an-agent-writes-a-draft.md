# ADR 0076: An agent writes a draft, a person brings it in

Status: accepted (2026-12-26). Issue: BLOK-427. Builds on ADR 0030 (redaction) and ADR 0073 (the Studio API).

## Context

An agent with a terminal builds BLOK apps with `blokctl` and `AGENTS.md`. Most people's agents have no terminal: they speak MCP. Giving
those a server means deciding what a program that reads texts written by strangers (a request's body, an error) may do to a project.

## Decision

- **`blokctl mcp` is a local server on stdin and stdout.** It opens no port, so no page and no neighbour can speak to it, and it needs no
  sign-in of its own: whoever starts it already owns the files.
- **Everything is written in a draft** (`.blok/drafts/<name>/`): `app/`, a copy of the project, and `base/`, the files as they were. `base/`
  tells what changed and whether the project moved on. It is not a git branch, since a project may have no git, and a branch would touch the
  person's checkout.
- **Applying is a command a person types, not a tool.** The rule does not depend on what the agent believes: nothing it can call applies,
  publishes or deploys. `blokctl mcp pr` is such a command too: it opens a pull request from a worktree of its own, on top of `origin`, so
  the person's checkout is untouched there as well (BLOK-481). `propose_change` records the digest of the files that passed `check` and the tests, and `apply` refuses others.
- **An agent writes data; code needs `--allow-code`.** A workflow, a query, a template and a test run under BLOK's rules. A handler runs with
  the person's rights. `blok.json`, `package.json`, `blok.lock` and existing migrations stay the person's.
- **`check`, `test` and `run_workflow` run in a process of their own,** with an environment of a few named variables, no connection of the
  project, and `BLOK_TEST_NETWORK=fake`: among this machine's and its network's addresses, `http/request@1` reaches only the test file's fake
  service, a test's connection may not name another, and the test database cannot attach a file.
- **Runs are read through the Studio API,** already redacted, from the address the person gave at the start. No tool takes an address. The
  answer says that it is data, and `read_run` gives a test case that repeats the run, so a fix comes with the test that shows it.

## Consequences

- A catalog connector's handler still runs on the person's machine, as with `blokctl test`. One that takes an address as an input can call it.
  A server for many people cannot accept that: the one in BLOK Cloud, per project, must run drafts in a machine of their own with no network,
  and turns on after a security review.
- A draft copies the project's files (not `node_modules` or builds), so it takes as much disk again, twice.
