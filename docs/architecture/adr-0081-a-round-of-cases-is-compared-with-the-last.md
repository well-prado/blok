# ADR 0081: A round of cases is compared with the last

Status: accepted (2026-12-26). Issue: BLOK-425. Builds on ADR 0077 (AI usage).

## Context

`blokctl test` says whether an answer is exactly the expected one. An AI step has no exact answer: what matters is how good fifty answers are, and
whether another model or another text made them better.

## Decision

- **A list of its own, `<workflow>.eval.json`,** not more keys in `<workflow>.test.json`. A test is free, exact and runs on every push. A round
  costs money, gives a share and is asked for.
- **It asks the real workflow with the project's own connections, on a throwaway database.** A model that is not the real one says nothing
  about quality. With `connections` in the file the round uses only those, so it is free and asks nothing.
- **What acts outside does not run.** Fifty cases would send fifty mails. A node with an outside effect needs a made-up answer (`stubs`) or its
  name in `allow`; a workflow that reaches one is refused before anything is spent, and the engine refuses one that only shows while it runs.
- **Four ways to compare and one way to ask:** `equal`, `similar`, `fields`, `called`, and `node`. A judge is a workflow of the project that answers
  `{ score, why }`, so its model, text and connection are in the open and the host has no judge, no prompt and no provider of its own.
- **Money is agreed to first.** The estimate is what the last round cost for each case. Without one, a first case is asked for and tells. `--yes`
  or `--max-cost` answers for a program.
- **Rounds are files, `evals/<workflow>/<time>.json`,** one for each, so two branches never touch the same one and a review shows the answers. The
  newest is the one to compare with. A round that failed `--min` or `--max-drop` is not kept, or the next one would be compared with it.
- **Only what both rounds asked in the same way is compared:** the same case, with the same input and expected answer, scored by the same metric.
- **An answer that never came is not a bad answer.** A service that stays busy, a connection that is missing or money that ended leaves a case
  without a score, and the round is not kept. An error the workflow itself answers with scores 0.

## Consequences

- A model does not answer twice the same, so a small change of one round proves little. The guide says to use enough cases.
- Cases asked at the same time may pass `--max-cost` by what they cost themselves.
- The answers of the cases are in the repository. A case made of a real run (`--add-run`) must lose its personal data first.
