# ADR 0077: An agent is a durable run, and a tool is a workflow

- **Status:** Accepted
- **Date:** 2026-12-26
- **Issues:** BLOK-419

## Context

The catalog had a recipe for an AI agent: a workflow to copy, where each new tool meant copying steps. An agent that spends money or writes to people also
needs somebody to allow it, limits, and a crash that repeats nothing. Every app would have to get that right by itself.

## Decision

- **`@blok/agent` is a block, and an answer is one step:** `workflows/agents/answer@1`. The agent is that step's inputs, not a new kind of file.
- **A tool is a workflow of the project.** Its description and its `input` schema are what the model reads, through the new node `workflow/describe@1`. So adding
  one is a line, and a tool is tested, traced and retried like any workflow. A workflow without a trigger declares its fields in a top-level `input`.
- **Each tool call is a run of its own**, keyed by the step that started it. A crash resumes that run, and does not start another.
- **Turns are a loop in the engine:** `each` with `until`, one item at a time, stopping at the first item for which the condition holds. Queued jobs per turn, as
  the recipe did, would leave the caller nothing to wait for.
- **What the model says is data.** Only the agent's own list says which tools there are, which need a person and which fields the app fills. It is written down when
  the answer begins, and each call is decided from that. Nothing in the conversation can change it.
- **A guard that fails, or does not answer, stops what it guards.** So does a schema that cannot be checked, and a person who could not be asked.
- **The conversation is kept in the shape of `llm/chat@1`**, so any chat node of the catalog serves. The block has an adapter for each of twelve.

## Consequences

- An answer that uses a tool, a guard or a person sleeps, so its route answers `202`, and the client reads the conversation. An answer without them is `200`.
- A step that was working when the host died starts again, as in every durable run. A tool passes `ctx.stepKey` to what it calls.
- A limit of cost per conversation is read before each turn, so the last one may pass it.
- One answer at a time per conversation: a second message gets `busy`.

## Alternatives

- **An agent as a node.** The tools would run inside one step: a crash would repeat them all, and nobody could be asked.
- **A `agent` section in a workflow.** A second language for what steps already say.
- **MCP as the only way to add a tool.** A project's own workflow would call itself over HTTP. A list of tools from an MCP server is one more kind of tool instead.
