# ADR 0072: The Studio API, v1

Status: accepted (2026-12-26). Issues: BLOK-431, BLOK-434. Builds on ADR 0022 (durable runs), ADR 0030 (redaction) and ADR 0059 (simple
runs without a journal).

## Context

The new Studio runs in three places: beside `blokctl dev`, as a service of its own on a server, and inside the BLOK Cloud panel. Its
screens draw a run on its own workflow: what ran, what did not, what each step returned. The routes under `/__blok/api` grew one by one for the
Studio that ships inside the binary, and give the pieces (a run, its events, its spans) without saying how they fit. A browser that puts them
together has to know the engine's step keys, and shows a waiting run as a failed one when it gets them wrong.

## Decision

- **One API, `/__blok/api/v1`, for every place.** `GET /__blok/api/v1` says the BLOK version, what a caller may do here (`can`) and what
  this app keeps (`keeps`), so a screen turns a button off with its reason instead of failing at the click. A field is only ever added; one
  that changes its meaning is a v2. The older routes stay for the Studio of today, `blokctl monitor` and the panel.
- **The engine's facts, never a guess.** A value comes as `{ "kept": true, "value": .. }` or `{ "kept": false }`: an empty output and one nobody
  stored are different things. A run is drawn on the workflow it executed (its stored plan, `workflowFrom: "run"`) and says so when only the
  one loaded now is left (`"now"`).
- **The server puts the run together.** `GET /__blok/api/v1/runs/:id` answers the steps in the order of the workflow, each with its state:
  `succeeded`, `failed`, `running`, `waiting`, `interrupted` (it started and the run ended without a word of it) or `not_run`. A step its `if` left
  out is there as `not_run`: the canvas shows the path not taken too.
- **The path is the engine's step key** (`charge`, `pay:charge`, `fan[1]`, `c3:yes`), the same on every retry and replay, and the
  `Idempotency-Key` a step sends out holds it. The Studio does not get a second name for a step.
- **Redaction as everywhere (ADR 0030)**: the answer goes through the app's redactor whole.
- **Writing waits for its key.** Nothing in v1 writes yet. The first route that writes a file needs a key made at each start of
  `blokctl dev`, on top of the local `Host` and `Origin` (BLOK-432), and `can.edit` says `false` until then.

## Consequences

- A plain run (ADR 0059) has its steps, times and errors, and no values: the engine kept none. `keepValues`, which lets an app keep
  them, is the next step of BLOK-434, and so are the inputs of steps (`keeps.stepInputs: "none"`).
- The journal port gained `taken_signals`: which wait took which signal. Before, nothing outside the engine could tell a wait whose event came
  from one still open beside it.
- The tests compare the answer with notes the handlers take of their own calls. They found that two blocks side by side in a `parallel`
  shared their step keys (BLOK-461).
