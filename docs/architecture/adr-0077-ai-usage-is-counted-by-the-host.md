# ADR 0077: AI usage is counted by the host

- **Status:** Accepted
- **Date:** 2026-12-26
- **Issues:** BLOK-424

## Context

Every model node answers how many tokens it used, and nothing added them up. Nobody could say what a workflow spent this month, or stop it.
`budgets` (CORE-14) counts calls with a connection, and one call may cost a thousand times another.

## Decision

- **A layer next to the handler counts.** Each try that answered adds its tokens to `blok_ai_usage` (a row per day, workflow, node, model and
  connection) and `blok_ai_run_usage` (per run and model), in one transaction. A step replayed from the journal does not pass there, so it counts once.
- **The contract says which nodes count:** an input `model` and an output `usage` with `input` or `inputTokens`. The `llm/*` interfaces ask for both already,
  so no node changes and an older BLOK still loads them.
- **Prices are the project's**, by model and first day. Cost is an integer, in billionths, and is written with the tokens: a new price never
  changes a past day.
- **A limit is read before the call**, from the same rows, so replicas share it and a restart forgets nothing. A spent one fails with `budget_exceeded`, which is not
  retried: a durable run must not wait for the next month.
- **A limit refuses a model without a price.** Letting it through would be a limit that holds nothing, without a word.
- **It counts the run's workflow**, so a sum by workflow matches the list of runs.

## Consequences

- A limited call costs one more read, and every counted call one write. A model takes hundreds of times longer.
- Calls under way when the limit is reached pass it. Reserving their cost first would need to guess how long the answer is.
- If the process dies between the answer and the write, that call is not counted. The step then runs again and that one is.
- A call that failed says no usage, though a provider may bill it.
- A database that does not answer lets calls through, as `budgets` does: counting never stops an app by itself.

## Alternatives

- **Each node writes its usage.** Thirty nodes would each do it their way, and an app's own would forget.
- **Read it from the traces.** Traces are sampled and kept for days.
- **Prices inside BLOK.** They would be wrong the week after a release, and wrong for whoever has a contract.
