# Node isolation: `uses` and shared modules

Status: accepted, December 2026 (station 2 of the node catalog plan; Plane BLOK-63).

## Context

A node is meant to be a piece that fits any BLOK project: a closed contract, one handler, and
(station 1) its own tests. In practice handlers reach into neighbouring code: 170 handler files
in the Hybrid Pay gateway import `../../<domain>/lib/*`. Such a node cannot leave the project it
was written in, so it can never become a catalog node, and nothing tells the author that it is
tied to its neighbours.

## Decision

1. **A contract declares what its code uses outside its folder**, and nothing else may be
   imported:

   ```json
   "uses": {
     "modules": ["orders/lib@1"],
     "packages": { "zod": "^3.23.0" }
   }
   ```

   `packages` names a third-party package the way the code imports it (`zod`, `@scope/pkg`,
   `yaml`), with the version range it needs. A package listed in the node folder's own
   `package.json` or `requirements.txt` counts as declared too, so a node that ships its own
   manifest (the BLOK v1 node pack) needs nothing more.

2. **Code several nodes share is a module**: any folder under `nodes/` or `lib/` holding a
   `module.json`:

   ```json
   { "id": "orders/lib@1", "description": "Order rows and states.", "uses": { "packages": {} } }
   ```

   The id carries the major version the way node ids do; a breaking change is a new folder and
   id (`orders/lib@2`), so nodes move to it one at a time. A module's own code is held to the
   same rule: it imports its folder, the modules and the packages its `uses` lists.

3. **`blokctl check` reads every handler and module source file** (JavaScript and TypeScript,
   Python, Ruby, PHP, and the path literals of Elixir, Go, Rust, Swift, Java, Kotlin, C# and
   Dart include forms) without running it, and reports:

   - a relative or absolute import that leaves the folder and is not in a declared module;
   - an import from a module the contract does not list (with the id to add);
   - a module id in `uses` that no `module.json` defines;
   - a third-party package not declared (built-ins such as `node:crypto`, Python's standard
     library, Ruby's standard library and `@blokjs/*` are always allowed);
   - code that widens its search path: a path alias (`@/`, `~/`, `#`), `sys.path`, `$LOAD_PATH`.

   Imports of `.blok/` (the generated `node.d.ts` types) and of the node's own subfolders are
   fine. How each language reaches a module is in the
   [languages guide](../guides/languages.md#more-than-one-file-in-a-node). Subfolders holding another contract or a `module.json` are their own units.

4. **Warnings first, errors by choice.** By default each finding is a warning in the check's
   output and the check passes. `blok.json` `"isolation": "strict"` turns them into check
   errors; `"off"` skips the scan. A later release makes `strict` the default for new projects.

## Consequences

- A node folder plus the modules it lists is everything another project needs to run it: the
  catalog (station 5) can copy exactly that.
- Existing projects keep passing; Hybrid Pay shows ~500 warnings until its `lib/` folders get
  a `module.json` and its contracts list them, which is mechanical.
- The scan is lexical: it reads import forms, not resolved module graphs. Comments and the
  inside of strings are ignored, so `name="from"` in an HTML template is not an import, but a
  path built at run time (`import(base + "/x")`) is not seen.
- Still outside the rule: a contract's `$ref` to `schemas/<name>.json` and workflow-level files
  (`queries/`, `templates/`). Those belong to the project, not the node, and are left for the
  node pack format.
