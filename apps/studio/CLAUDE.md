# BLOK Studio

The screens of BLOK 3: React 19, TanStack Router and Query, Vite. The approved design is 116 screens and a Design System
(Plane BLOK-403, 404); each issue BLOK-506 to 518 is one area of them.

```bash
bun install
(cd sample && blokctl dev --port 3000 --workers) &   # an app to look at; sh sample/traffic.sh gives it runs, connections and queues (BLOKCTL for another blokctl)
bun run dev      # http://localhost:5555/__blok/studio/  (BLOK_URL for another app)
bun run check    # types
bun run test     # logic: canvas, film of a run, filters, map
bun run build    # dist/, which blokctl serves under /__blok/studio/
```

To act (stop, run again), open `/__blok/studio/#key=<key>` with the key of `sample/.blok/studio.secret.json`.

## Where things are

| Folder | What |
|---|---|
| `src/ds` | The Design System: tokens, classes, components. Every screen uses these; a new look goes here first. `charts.tsx` has the charts: at most four hues (`--c1` to `--c4`, checked for colour blindness in both themes), the rest quiet. |
| `src/api` | The client of `/__blok/api/v1` (docs/guides/studio-api.md), its types, the queries, and live news over SSE. |
| `src/canvas` | A workflow drawn: `graph` (definition to blocks), `layout` (places and wires), `play` (a run as a film), `preview` (a value as a drawing), `silhouette` (a workflow in one line), `Canvas` and `BlockView`. |
| `src/edit` | A workflow being changed. `change` (every edit is a function from a definition to a new one), `useDraft` (undo, the draft kept in the app, the check, the file changing outside), `EditPage`, the forms and pickers inside a block, and `useFiles` (create, move, copy and delete from the sidebar). Saving writes the project's file. |
| `src/publish` | Where the app is published and Studio writes in its repository: what waits (a mark on each workflow), the button and the window Publicar. `can.edit` is the workflows; `can.build` is the rest of the project, which only `blokctl dev` changes. |
| `src/ask` | Asking in words: `AskView` draws the proposal over the workflow (`compare`: ghosts for what is new) and gives it to the draft when accepted; it is open while the page's history state has `asking` (`door`), which is how any screen gets there; `KeyRow` is the person's AI account in the settings, kept on their computer or sealed in their browser (`keptIn`). |
| `src/tests` | The Testes tab of a workflow: its cases, a new case from the last request or written out, and the grid of what each fault does to each block (`faults`). `useTestRun` follows a run of tests live. |
| `src/shell` | Sidebar, page header, errors, sign-in, toasts, "the app stopped". |
| `src/workflow`, `src/runs`, `src/map`, `src/blocks`, `src/boards` | One folder for each area. `src/routes.tsx` lists the addresses. |
| `src/connections` | What the app signs in to other services with: `api` (routes), `words` (states, labels and icons of a service), the page and its dialogs. A field's value never comes back, so a form only says which ones stay. |
| `src/queues` | Queues and their dead letters, streams and the day of the clocks (`day`). One place of the sidebar, three addresses. |
| `src/tables` | The app's tables: the list, the rows (`Grid`, `Cards` on a phone, `OpenRow`), the filter and the columns. What is asked of a table lives in the browser's history (`look`) and never in the address, since it may be a customer's e-mail; rows are read once, when asked, because each reading is recorded. |
| `src/find`, `src/notices` | The search (Ctrl K) and the bell. An area adds what it can do to `DOINGS` in `find/rows.ts`, and the link of its notices to `notices/words.ts`. |
| `src/settings` | Settings, addresses, languages, the upgrade, and on a server the keys and the record (`acts` puts words to each route of it: a new route that acts needs its line). |
| `src/plans` | Anything that changes the project's files: a plan is shown (`PlanDialog`), applied, and can be undone. `useWrite` in `src/api/plans.ts` does it in one go for a file a screen edits itself. |
| `src/lib` | Words for times, names and triggers. `dashboard/` reads a panel's file (grid, times, variables). |

A new area: its folder, its routes in `src/routes.tsx`, and its line in `src/shell/areas.ts`. It is in the sidebar only when it works.

## Rules

- **Shape says what a block is, colour says what happened.** Green ran, amber was undone, red failed, blue is where data came from.
- **Two languages.** Every text goes through `t("texto", { values })` of `src/lib/lang.ts`: the Portuguese is in the code, the English is its line in
  `src/lib/en.ts`. A word with two meanings takes a mark after a bar (`"Sair|session"`), which nobody sees. A number or a name goes in as a value,
  never glued to the text. `src/lib/lang.test.ts` fails on a text outside `t`, one without English and a line nobody uses. Tests run in Portuguese.
- **Few words.** Short, no sentence under a title, no word the drawing already says. Code, comments and names are in English.
- **Nothing from outside.** No font, script or image from another address, and no inline script: the page runs under
  `script-src 'self'; connect-src 'self'; font-src 'self'; img-src 'self' data:`.
- **What a run holds is somebody's data.** It is drawn as text, never as HTML or a link; an image only from a `data:` address.
- **The API leads.** A field that is not there yet is optional in `types.ts` and the screen does without it. Ask for a missing
  route instead of working around it.
- **A file is written over what was read.** Send the hash of the text that was opened, so that a change made elsewhere is never lost.
- **Every screen has its states**: reading (a skeleton, not a spinner), empty, nothing found, refused, broken with one way on.
- **A phone (640px and less) looks and acts, it does not edit**: `usePhone()` gives lists in the place of canvases (`BlockList`, the groups of the map, the cards of the runs), `Dock` the areas, and the sidebar is a drawer.
- Buttons that act show only when `useCan()` says so. An action that cannot be taken back asks for a reason.
- Motion respects `prefers-reduced-motion`, and everything a mouse does a keyboard does too.
