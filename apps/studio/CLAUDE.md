# BLOK Studio

The screens of BLOK 3: React 19, TanStack Router and Query, Vite. The approved design is 116 screens and a Design System
(Plane BLOK-403, 404); each issue BLOK-506 to 518 is one area of them.

```bash
bun install
(cd sample && blokctl dev --port 3000 --workers) &   # an app to look at; sh sample/traffic.sh gives it runs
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
| `src/shell` | Sidebar, page header, errors, sign-in, toasts, "the app stopped". |
| `src/workflow`, `src/runs`, `src/map`, `src/blocks`, `src/boards` | One folder for each area. `src/routes.tsx` lists the addresses. |
| `src/plans` | Anything that changes the project's files: a plan is shown (`PlanDialog`), applied, and can be undone. `useWrite` in `src/api/plans.ts` does it in one go for a file a screen edits itself. |
| `src/lib` | Words for times, names and triggers. `dashboard/` reads a panel's file (grid, times, variables). |

A new area: its folder, its routes in `src/routes.tsx`, and its line in `src/shell/areas.ts`. It is in the sidebar only when it works.

## Rules

- **Shape says what a block is, colour says what happened.** Green ran, amber was undone, red failed, blue is where data came from.
- **Few words.** Portuguese, short, no sentence under a title, no word the drawing already says. Code, comments and names are in English.
- **Nothing from outside.** No font, script or image from another address, and no inline script: the page runs under
  `script-src 'self'; connect-src 'self'; font-src 'self'; img-src 'self' data:`.
- **What a run holds is somebody's data.** It is drawn as text, never as HTML or a link; an image only from a `data:` address.
- **The API leads.** A field that is not there yet is optional in `types.ts` and the screen does without it. Ask for a missing
  route instead of working around it.
- **A file is written over what was read.** Send the hash of the text that was opened, so that a change made elsewhere is never lost.
- **Every screen has its states**: reading (a skeleton, not a spinner), empty, nothing found, refused, broken with one way on.
- Buttons that act show only when `useCan()` says so. An action that cannot be taken back asks for a reason.
- Motion respects `prefers-reduced-motion`, and everything a mouse does a keyboard does too.
