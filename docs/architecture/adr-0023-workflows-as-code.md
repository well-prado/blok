# ADR 0023: Workflows written as durable-looking code, compiled to the graph

- Status: Proposed
- Date: 2026-12-12
- Scope: crates `blok`, `blok-macros` and `blok-lower`; `blok-cli` loads Rust and TypeScript workflows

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

The subset: `step(node, Input { .. })`, `if`/`else if`/`else` on comparisons joined by `&&`, `||` and `!`, a
parallel block, a loop of one step per item, `wait_for(event)` with a timeout, `sleep(duration)`,
`fail(code)`, `.undo(..)`, `.on_error(..)` and the returned value. A step is named after the variable that holds its output. Anything
else is a compile error at its line, telling the author to move that code into a node.

Rust is first: `#[workflow]` lowers the body with `syn` at compile time, and rustc type-checks a copy of the
body that cannot be called (every read becomes `val(&read, never)`, where `never` has no value). `#[node]`
turns a function into an in-process node whose contract comes from `#[derive(Shape)]` on its input and output.
TypeScript follows with the same subset, compiled by `blokctl` with the `oxc` parser.

The lowering lives in `blok-lower`, a plain crate: the macro calls it at compile time, and blokctl calls it on
each `workflows/**/*.rs` file, without compiling, beside the JSON files. A file holds one `#[workflow]` (a file
without one, such as shared types, is skipped); its id comes from its path, as for JSON, unless `id = ".."` is
given. A node path names a node of the project: `shop/create-order@1` is `shop::create_order`, `@2` is
`shop::create_order_v2`. A mistake is reported at its `file:line:column`, and `blokctl dev` reloads an edit
as it does a JSON edit.

TypeScript is lowered by the same crate (its `ts` feature, which only blokctl turns on): a `workflows/**/*.ts`
file holds `export default workflow({ trigger: http.post("/path") }, async ({ request, step }) => { .. })`, with
`await step(node, { .. })`, `if`, `const [a, b] = await Promise.all([..])`, `for (const x of list)`,
`waitFor`, `sleep`, `fail`, a `try` around one step whose `catch` ends with `fail(..)` or `throw error`, and
`return`. A node is written `shop.createOrder` (`@2` is `shop.createOrderV2`). The same workflow written in
Rust and in TypeScript lowers to the same graph, and a test holds them to it. blokctl writes
`.blok/workflow.d.ts` beside the JSON schema, with every node typed from its contract, so `tsc` and the editor
catch a wrong input or a misspelled output field at its line; the file is types only, nothing imports it at
run time.

## Consequences

- Types, autocompletion and go-to-definition on nodes come from the language; the graph checks still run
  when the engine is built.
- Free code in a workflow is refused, as in JSON today; it belongs in a node.
- A condition compares fields with values, joined by `&&`, `||`, `!` and parentheses; the engine reads the
  same grammar in JSON (`${order.paid} && (${order.total} > 1000 || ${auth.subject} == 'admin')`), and `&&`
  and `||` stop at the first comparison that decides. Arithmetic and calls still belong in a node.
- A loop runs one step per item, one at a time; a loop of several steps needs a child workflow.
- Field names are the JSON names: `Shape` refuses `serde(rename..)`.
- blokctl does not compile a `.rs` workflow, so rustc's type check runs only in a Rust program; in a project,
  `blokctl check` catches a wrong field (`"order" has no field "centz"`) by step name, not by line.
- Not done yet: the editor has no Rust types for a project's nodes (that needs the `blok` crate reachable
  from the project's `Cargo.toml`), and a gRPC sidecar's nodes cannot be named from a `.rs` or `.ts` workflow.
