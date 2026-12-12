# ADR 0023: Workflows written as durable-looking code, compiled to the graph

- Status: Proposed
- Date: 2026-12-12
- Scope: new crates `blok` and `blok-macros`; later `blok-cli` (loading Rust workflows, compiling TypeScript)

## Context

Workflows are JSON files. The editor completes node ids and nothing else: inputs are untyped text, and a
click on a node does not open its code. Durable-code engines (Temporal, the Laravel Rust workflows) let a
workflow be ordinary code with `await`, `if`, loops and `try`, but they run the body and replay it from the
top on every resume. That loses what BLOK's graph gives: the static checker (auth, effects, transactions,
fields), the Studio graph before a run, and plans a run keeps across deploys (ADR 0022). Replay also makes
`Date.now()`, random values or an edited body change a run that is under way.

## Decision

A workflow is written as code in a small subset of the language, and the build compiles it to the workflow
graph the engine already runs. The body never runs; only nodes run. The graph stays the one format the
checker, the engine, the journal and the Studio read.

The subset: `step(node, Input { .. })`, `if`/`else if`/`else` on one comparison, a parallel block, a loop of
one step per item, `wait_for(event)` with a timeout, `sleep(duration)`, `fail(code)`, `.undo(..)`,
`.on_error(..)` and the returned value. A step is named after the variable that holds its output. Anything
else is a compile error at its line, telling the author to move that code into a node.

Rust is first: `#[workflow]` lowers the body with `syn` at compile time, and rustc type-checks a copy of the
body that cannot be called (every read becomes `val(&read, never)`, where `never` has no value). `#[node]`
turns a function into an in-process node whose contract comes from `#[derive(Shape)]` on its input and output.
TypeScript follows with the same subset, compiled by `blokctl` with the `oxc` parser.

## Consequences

- Types, autocompletion and go-to-definition on nodes come from the language; the graph checks still run
  when the engine is built.
- Free code in a workflow is refused, as in JSON today; it belongs in a node.
- Conditions take one comparison until the condition grammar grows `&&`, `||` and `!`.
- A loop runs one step per item, one at a time; a loop of several steps needs a child workflow.
- Field names are the JSON names: `Shape` refuses `serde(rename..)`.
- Not done yet: `blokctl dev`/`serve` do not load Rust workflows (only an embedded engine does, through
  `blok::Register`), nodes in other languages have no generated Rust types, and the TypeScript compiler
  does not exist.
