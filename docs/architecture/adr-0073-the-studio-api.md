# ADR 0073: The Studio API, v1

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
- **An app says what it keeps of its steps' values** (`observability.keepValues`: `all`, `failures` or `none`; `BLOK_KEEP_VALUES` wins). The input,
  output and error text of each step sit in its span's row, so they live and go with the trace, and no table or migration was needed. The
  default is `all` in `blokctl dev` and `none` under `serve`: in production they are customers' data, and keeping them is the app's decision.
- **A secret is hidden by what it is, too.** Redaction by key is not enough for inputs, since a step may take a session cookie as `who`. An
  execution remembers the values it hid (credentials of the request, `neverStore` headers, hidden keys of any step or signal) and hides them again
  wherever they show, also inside a longer text. Values are hidden before they are written, and sealed when `BLOK_JOURNAL_KEY` is set. A secret a
  step changed (encoded, cut) and returned under a plain name is not recognised: name that key in `redact`.
- **Writing needs a key** made at each start of `blokctl dev`, on top of the local `Host` and `Origin` (BLOK-432). See the addendum of BLOK-442.

## Consequences

- A plain run (ADR 0059) has its steps, times and errors, and its values only where `keepValues` keeps them (`keeps.stepValues`).
- Limits: 64 KiB a value (`why: "too_large"`), 1 MiB an execution, and 32 MiB waiting to be written; past them a value is left out, never the step.
- Cost, three steps with a 1 KB body and the trace on a local Postgres (`kept_values_cost.rs`): about 38 µs a run with `none` and 125 µs with
  `all`. `failures` costs about as much as `all`, since nobody knows in advance which run fails; it saves the disk.
- With `failures`, a durable run that waited keeps the values of the execution that failed; a replay reads the earlier steps back, so they are there too.
- The journal port gained `taken_signals`: which wait took which signal. Before, nothing outside the engine could tell a wait whose event came
  from one still open beside it.
- The tests compare the answer with notes the handlers take of their own calls. They found that two blocks side by side in a `parallel`
  shared their step keys (BLOK-461).

## Addendum: a workflow as a drawing (BLOK-437)

- `GET /workflows/<id>` gives each block two names. `at`, its JSON pointer in the definition, is unique. `path` is the engine's step key, so a run is
  drawn on the same blocks without a second way of naming them; a test runs a workflow and looks for each of its paths.
- **Lines sit beside the graph, never in it.** The graph is hashed, and an open run is tied to that hash: a comment above a step must not make a new
  workflow. `blok-lower` notes the lines of Rust and TypeScript as it lowers them, and `blokctl` scans the JSON file, which `serde_json` gives no
  places for. They are taken when the file loads, so they always belong to the workflow that runs, also while the file on disk has an error.
- The step of an access rule is marked (`fromAccessRule`): it is in no file, and the file's own steps keep their lines.
- `GET /map` reads the links from the workflows as written. What a node's code sends is not there, and a name with a template is matched by the text
  around it (`run:${..}`). One that is all template is answered as `dynamic`: a guess would draw an arrow that is not there.

## Addendum: a run as it happens (BLOK-436)

- **The steps tell; the database is not asked.** The journal writes a step without effects only with the next durable write, and a plain run reaches
  the trace store when it ends, so reading them every second would still not show a step running. The engine sends news instead, with
  names, times and error codes, never a value. The journal and the trace stay the truth.
- **Only what is watched is told.** Whoever follows a run or a workflow says so to every replica, for 45 seconds at a time. A step nobody watches
  costs one atomic read. Measured with `live_cost.rs`, a plain run of three steps with its trace on Postgres: about 28 µs with nobody watching,
  the same with another workflow watched, about 105 µs with this one watched (eight news a run, 20,000 runs one after the other).
- **Replicas share news the way `ctx.kv.publish` does**, on a reserved channel that no room of the app sees. With SQLite they stay in the process.
- **Nothing is lost in silence.** Each process numbers its news, and the `id` of an event is the last number heard of each process. A number that is
  missing, or a place this process does not know, sends the run whole again. That also covers a reconnection to another replica, which heard the same news.
- **The run is still read every 15 seconds** while it is open, for a step whose process died without a word, and once at its end.

## Addendum: the nodes a workflow can use (BLOK-438)

- **One route, four sources**: the project, BLOK itself, its blocks and its catalog. The server knows the first two; what sits in the project's
  folder, or could be added to it, comes through a port (`Shelf`) that `blokctl` fills, so the server still reads no project file of its own.
- **The catalog is fetched when somebody opens the list**, once a process and never on a server: nodes are added where the project is written.
- **A test result says of which files it is.** `blokctl test` keeps its last run of each node in `.blok/build/tests.json` with the digest of the node's
  folder, the one a proof's receipt uses, so an edit turns it `stale` rather than leaving a green mark on code nobody ran.
- **Connections answer yes or no.** The route never carries a field's value.

## Addendum: a problem with its place (BLOK-443)

- **The checker keeps a value, not a sentence.** Every problem has a code, the workflow, the JSON pointer of the entry, the step, the field, the
  sentence and what to do. The terminal prints the same line as before from it; `blokctl check --json` and `POST /check` print the value.
- **The code is the contract, the sentence is not.** A code is added, never renamed; a sentence may be written better at any release.
- **The pointer is the file's.** The step an access rule puts before the others is not in the file, so a problem's `at` skips it, while the graph
  (`GET /workflows/<id>`) counts it.
- **A draft is checked against the app that runs.** Its nodes, queries, templates and the shapes of the other workflows are in memory, so only the
  draft and the workflows that call it are checked. Among 100 workflows an answer takes about 25 ms on a debug build. Rows typed from the
  database (ADR 0046) stay for `blokctl check`, which has to migrate one.
- **`POST /check` writes nothing**, so it needs no more than reading does. Its `text` is the whole file, which gives lines, `$ref`s and Rust and
  TypeScript workflows for free.

## Addendum: runs found, and many at once (BLOK-422, BLOK-423, BLOK-435)

- **The journal says a run's state; the history does not.** The history notes an execution that ended without an answer, and a run that waits is one
  of those: read alone it counted waiting runs as failed. A list reads the journal first and the history only for runs with no journal.
- **What a run is about is written when it starts**, by the workflow's `tags`, from the request alone. Searching the stored inputs would read
  secrets, find nothing once a run ended and lost them, and need an index per app. A tag is a row of `blok_run_tags`, found by its value; it goes with
  the run, and one that reads a redacted name is never written.
- **A page goes on from the last run seen** (`after`: its time and id), not from a count, so a run that starts meanwhile neither repeats nor hides
  another. Two tables are read, each through an index that has the page's order, and merged.
- **A filter nobody knows is refused.** Left out, `?statu=failed` answers every run as if all had failed. The unversioned `/__blok/runs`, which the
  Studio of today reads with filters of its own, still leaves them out.
- **A number is given once the first execution was recorded**, by the background writer: a counter that every start waited for would put the runs of
  a workflow in one line. It has no gaps, and a run still in its first execution has none yet.
- **v1 now writes, but only about runs**: run many again, and delete. Both ask for what the rest of the Studio asks for (`blok:studio` under `serve`,
  this machine's own `Origin` in `dev`). A deletion asks for a reason, is recorded before the first run goes, and leaves what something may still ask for: an
  open run, a child its parent reads, a dead letter, an answer to an `Idempotency-Key` of the last 24 hours. Nothing here writes a file.
- Cost, measured with `run_search_bench.rs` on a million runs, half with a journal, 50 a page with their paths (unoptimised build, 4 cores): by
  tag 1 ms on SQLite and 5 ms on Postgres, by state 8 to 40 ms, the other filters 5 to 15 ms; 95 of 100 pages of each under 100 ms. Counting all of them takes
  1.1 s and 0.2 s. The three indexes on `blok_runs` make the two bare statements that start and end a run about 14% dearer on Postgres
  (`pgbench`, 8 clients: 8.0 to 6.9 thousand a second).

## Addendum: tags from a step's output (BLOK-476, 2026-12-27)

A tag could read only the start of a run, but the id people search by is often made by a step: the invoice, the provider's charge.

- A tag that names a step or a wait is read once every one it names ended, and written then with `tag_run`, over an older value: a step that ran again after a crash may have made another id.
- Never from inside a `transaction` block, which may be rolled back. It is read when the block ended.
- `redact` counts for each name in the path, as before. The check refuses a step or a field that does not exist.
- A run without a journal gets them in its history, with the ones of its start.
## Addendum: writing a workflow (BLOK-442)

- **The browser sends the whole workflow and BLOK writes the difference.** The file and what came are read side by side: what says the same keeps its
  bytes (order of keys, spaces, escapes, line ends, unknown fields), what is new is written the way the file is. A list of edits (JSON Patch) would
  need every client to describe its change, and to get it right. Saved with no change, all 2,241 workflow files of our seven repositories stay the
  same to the byte, and 23,102 changes of one value each touched only that value. A number is the same when a browser sees it so (`1.0` and `1`).
- **The file is the truth, and its hash is the lock.** Whoever saves says the hash of what they opened. If the file has another one now, nothing is
  written (`file_changed`). A draft has a hash too (`draft_changed`), so two windows, or a window and an editor, never undo each other.
- **A draft lives in `.blok/studio/drafts/`**, out of Git and of the app that runs. It stays when the file changes under it, and says `fileChanged`.
- **A move takes the callers along.** Every text of the project's workflows and `blok.json` that is exactly the id of the workflow becomes the new
  one, its test and drawing go with it, and paths to schemas are written again. Code is not edited: `byHand` says the lines that name it. It is
  all done or nothing is, and `dryRun` shows the files first.
- **A copy is a draft**, since two workflows on one route would stop the app. **What is deleted goes to `.blok/studio/trash/`**, and a workflow others
  call is only deleted with `force`.
- **The drawing is in `studio/layout/`**, in Git beside the project, and not in `workflows/`, where every JSON file is a workflow. It is the
  Studio's own and BLOK reads nothing in it: the last one saved wins.
- **The key is in `.blok/studio.secret.json`**, readable by its user only, new at each start. `blokctl` hands it to the page it opens; a page of another
  site or another user of the machine cannot write.
- **`serve` writes nothing** (`read_only`, `can.edit: false`): a workflow gets to production through Git.

## Addendum: queues, streams and schedules (BLOK-439)

- **A move is planned, then done, by the same code.** `plan_move` finds the offset in each partition and counts the records between, in the database
  and in the segment files; `apply_move` goes to those offsets. `blokctl stream reset` uses both, so the two never disagree.
- **Moving a group asks for what retrying a dead letter asks for**: the `blok:studio` token under `serve`.
- **A schedule is late when the database says so.** The mark each cron leaves (`blok.cron`) is behind its last time for over a minute. The server does
  not guess from its own flags, since the workers may be another process.

## Addendum: trying a workflow out (BLOK-444)

- **A try is a run the engine marks, not a bench.** It runs in the app of `blokctl dev`, on an engine with the draft in it (`Engine::with_workflows`), so
  what a person sees is what the app would do. A bench with fake connections is what the workflow's tests are for.
- **Its mark is its id** (`try_..`), so the history needs no new column and every reader can tell. It has no row in the journal: nothing resumes it after
  a crash, retries it, or tells an alert. Metrics, durations and the OpenTelemetry export leave it out.
- **The yes is by step, not a flag.** The engine walks the workflow before it starts and lists the steps that could act outside, on the way to `until`.
  A yes to a list cannot cover a step added after it. The same rule stands before each call, so a step the walk did not foresee stops the try instead.
- **Starting at a step gives, it does not skip.** The steps before it are laid on the draft in its own order and take what the run returned; an `if` before
  the step is read again. A step that ran and whose output is gone (too large, not kept, failed) refuses the try: calling it again is what nobody asked for.
- **A secret stops it late.** The history hides secrets, so a request or an output taken from it may hold `[REDACTED]`. Only a step that would be given one
  stops, since most of a workflow never reads them.
- **It does not go through the route.** The body and query schemas and the sign-in are checked, not the rate limit, the signature or `auth.verify`.

## Addendum: running the tests (BLOK-445)

- **Studio starts `blokctl` itself.** `test --live` and `prove --live` print each result as a line of JSON and the report last; the API passes those
  lines on. A second runner inside the server would drift from the terminal's, and a node that hangs or eats the memory would take the app along.
- **One run at a time**, in a process group of its own, so stopping it stops the workers and compilers it started. Its scratch folder goes with it.
- **The request of `faults` goes through stdin**, never the command line, which other users of the machine can read.
- **A case made from a request has nothing the project hides.** The test file goes to Git. Hidden values read `[REDACTED]` and the answer names them;
  headers and cookies enter only when the workflow reads them by name.

## Addendum: connections (BLOK-447)

- **The engine says when a key is refused, not a probe.** The layer that gives a step its connection sees how the call ended. `unauthorized` writes a
  row (`blok_connection_refusals`, host migration 35) with the workflow, the step and the run; a call that gets through deletes the ones from before it
  began. A process writes the same thing at most once a minute, so a busy connection costs one small write a minute.
- **Not every `unauthorized` is about the key.** It is left out for a call outside a run (a guard judges its caller), for providers whose connection stays
  in the app (`jwt`, `secret`, `sql`), for a node that only touches the project database, and for a field a customer's own secret fills.
- **A refusal is about the value it was given.** One from before the current version began is not shown, so a rotation clears it on every replica.
- **What to fill in and how to test come with the connector**, in `blok.lock`, since an app has only the connector's nodes. The test runs on the app's
  own node; one that may change something runs only when the connector says why that call is harmless.
- **A message of a service may quote the key.** The test's answer has every value of the connection replaced, and a refusal keeps only its code.
- **Removing is refused first.** The names of who uses a connection are the answer, and `force` is the yes.

## Addendum: pausing (BLOK-448)

- **A pause is a row in the host's metadata store**, not a field of the workflow: it is about the app now, is made in production by whoever is on
  call, and must not wait for a deploy. Turning a step off changes what the workflow does, so that is a field, `"off"`, and goes through Git.
- **Each process remembers the pauses for 2 seconds.** A request reads the database at most once in that time, and none while the database rests
  (ADR 0078). If it does not answer, the last pauses read hold: an unreachable database neither pauses nor resumes anything.
- **A replica that hears of the pauses makes no request wait (BLOK-673).** On Postgres a pause tells every replica as it commits, on the
  `LISTEN` that `serve` already keeps. Once a replica has proved that it hears (it does so at boot, BLOK-409), it goes on with the pauses it
  read until it hears of a change, and reads them again behind a request after those 2 seconds, in case the connection it listens on went
  away in silence. Before this, the first request after 2 quiet seconds waited for one more round trip to the database.
- **The trigger asks, not the engine's call.** Runs that are open, child runs and workflows called as steps must go on, and a queue must leave a job
  unclaimed instead of failing it.
- **A resumed cron starts from now.** Its mark moves before the pause ends, so no replica finds an old tick to make up for.
- **Nothing may read a step that is off, not even with `!= null`.** A run would go on with a null nobody meant.

## Addendum: versions (BLOK-449)

- **Git is the history where the project is, and the database where it runs.** A workflow reaches production through Git, so a second history under
  `dev` would only disagree with it. A published app has no Git, so `serve` writes what it found: workflows as they were loaded, with text and lines,
  contracts, and hashes of the other files. The routes are the same and `source` says which one answered.
- **A release is what differs from the one before it.** Items are rows by kind, id and release, and a body is kept once by its hash (host migration
  36). The first release of BLOK Cloud's panel (364 workflows, 428 nodes) takes 1.6 MB; one that changes a workflow takes some 4 KB. So none is deleted.
- **The project makes the release, not the deploy.** A restart, or the same project published again, writes nothing. Going back to an old one does, as
  a release of its own. During a rolling deploy, an old replica that restarts does the same.
- **The app never waits for it.** It is written after the server answers. If it fails, the log says so and the next start tries again. Replicas that start
  together race for the number, and the ones that lose find the release already there.
- **A diff speaks of blocks.** Steps are matched by name, others by what they say, and the fewest blocks that explain a new order are `moved`.
- **Restoring makes a draft.** The old version goes over the file as it is, for a person to check and save. A server restores nothing (`read_only`).
- **An author is a name**, never an e-mail address.

## Addendum: search and notices (BLOK-440)

- **A notice is worked out, not stored.** It comes from the tables that already know (runs, dead letters, refusals, streams), so nothing has to close
  it and it cannot outlive its problem. Only the read marks are kept, one record a person and notice, and a mark goes 30 days after its notice.
- **The id is the occurrence**, such as the newest stuck run or the newest dead letter. One more is unread again; the same one never is.
- **It is not alerting.** Telling somebody who is not looking is what a `runs` trigger and `alerts/rules.json` do. A firing alert shows here too.
- **Only `blokctl dev` asks GitHub for the newest BLOK**, twice a day at most and only while Studio is open. A published app calls nobody.
- **The search reads what is loaded.** Workflows, blocks and nodes are in memory; runs go through the index of tags and ids, never through what they did.
- **An action is an id.** Studio knows what each one opens and says it in the person's language; the server says which ones are allowed.

## Addendum: bringing something new (BLOK-446)

- **Studio runs the terminal's command, in a copy.** `blokctl` is started again inside `.blok/studio/plans/<id>/`, with none of the app's environment.
  A second way of adding a package would be a second place to forget a check of integrity or provenance.
- **The plan is the difference between the copy and the project**, the drafts of ADR 0076 with another folder. So it is right for any command, and
  what a person sees is what is written: applying writes those bytes, and runs nothing again.
- **All or none, both ways.** Applying and undoing refuse when any of the files is not as the plan left it, and name it.
- **An undo is about files.** The dev database ran the migration already; the answer says so, and `blokctl db reset` is the way back.
- **A person may write code, an agent may not without `--allow-code`.** The rules of which files exist for Studio are the same for both.
- **A server has none of it** (`read_only`): a new node reaches production through Git.
- **None of these routes answers what a customer sent.** They read files of the project.

## Addendum: settings, dashboards, alerts and upgrades (BLOK-450)

- **They are plans too.** A dashboard, a rule, a setting and a new BLOK are files of the project, so they are seen first, written all or none and undone
  like the rest. There is no second way of writing one.
- **A file that cannot be read is refused as it is saved**, and `blokctl check` warns about one that came another way. It is a warning because neither
  a dashboard nor a rule stops an app.
- **A setting says when it counts.** What the process was given in its environment wins over the file, so Studio shows it and does not change it. `dev`
  now watches `blok.json`: what the workflows run under counts at once, and what is read once at the start is named in `restart`.
- **The upgrade is the new release's own.** Its `blokctl` runs in the copy, since the new blocks and guides are compiled into it, and takes the old one's
  place only when a person applies.
- **Two versions stop the plan.** Markers never reach the project: `apply` refuses until each file is one text again.
- **A draft carries what `blokctl` keeps to join versions** (`.blok/blocks-base`, `.blok/managed-base`). Without it, a block added from Studio or by an
  agent (ADR 0076) had nothing to join its next release with, and every edited file of it was a conflict.

## Addendum: the proof that a screen shows what the engine did (BLOK-441)

- **The witness is not BLOK.** `examples/every-form` has a bank whose handlers write each charge and refund in a table of their own. The charges the
  Studio shows in all its runs must be exactly the rows of that table.
- **The journal is read with plain SQL**, by queries that the test adds to the app, so a mistake of the store that both the engine and the API share
  does not hide. Status, error, output, tries, undos, who cancelled and why are compared for every run of the app, in every state a run can have.
- **Where the terminal says the same thing, it is asked too**: queues, dead letters and streams.
- **It runs on SQLite and on Postgres in CI**, while a cron, retries and a background worker go on: what is compared must hold in one look.
- **Each screen of the design names its tests** in `crates/blok-cli/tests/fixtures/studio_screens.json`, or the issue that brings what it lacks. A test
  fails when a named test is gone.
- **A span says which branch was taken.** A step's key names its `conditions` block and not the branch, so two branches with a step of one name looked as
  if both ran. Changing the key would break the replay of open runs; `branch` in the span does not. A branch that holds only waits leaves no span: there both still show.

## Addendum: how Studio is opened (BLOK-433, BLOK-459)

- **Its pages come inside `blokctl`.** `crates/blok-cli/build.rs` packs `apps/studio/dist`, each file in gzip, which is also how most browsers
  take it. A build without them works, and the page says what is missing; the release sets `BLOK_STUDIO_DIST`, which makes them required.
- **Everything of the page is under `/__blok/studio/`.** A path there that names no file is a page of the app, so a link to a run opens; a missing
  file under `assets/` is a 404. `/__blok` redirects there. The page answers before any sign-in, since it holds nothing of the app and is what
  asks for one, and its policy lets it load and call only its own origin.
- **`blokctl studio` hands the key over with a ticket.** Any user of the machine can list the arguments of a process, and the browser's hold the
  address it opens. So the address has a ticket, good once and for a minute, which answers a redirect to `/__blok/studio#key=..`; what
  follows `#` is not sent to a server.
- **It joins a running `dev` only after that one proves who it is.** `.blok/studio.secret.json` outlives a `dev` that was killed, and another
  program may hold its port. `GET /api/v1` answers `instance`, a hash of the key; the command compares it before it sends the key.
- **On npm it is a binary for each platform and a launcher.** No script runs at install and nothing is downloaded from elsewhere, so a locked-down
  network and `--ignore-scripts` both work.

## Addendum: keys, permissions and the record (BLOK-454)

- **A key has permissions, not a role.** `see`, `seeValues`, `operate`, `edit`. Roles would have to be explained and would not fit the person who runs
  things again and must not read a customer's data, which is the usual one.
- **One table says what each route asks** (`studio_api/access/routes.rs`), and the guard reads it by the route the router matched. A route with no line
  is refused to everybody, and a test reads the sources and fails until it has one, so a new route cannot be open by omission.
- **Who may not see the data gets the same answer without it.** Kept values say `hidden`, error texts go and their codes stay. Routes whose whole
  answer is data (an export, log lines, the records of a stream) are refused instead.
- **A key is a secret of 256 random bits, kept as its SHA-256.** A slow hash protects what a person chose; nothing can guess this. Every request asks
  the database, so a cancelled key stops at once on every replica: one read by an index, on a panel a few people use.
- **A browser holds a session and not the key.** Its cookie is `HttpOnly` and `SameSite=Strict`, for `/__blok` alone.
- **An action is recorded before it is done**, with its answer after. One without an answer is one nobody knows the end of, and the record says so.
  An action that cannot be recorded is not done: otherwise a full disk would hide who did what.
- **Tokens with the scope `blok:studio` reach what they did, and not the keys.** A token ends in minutes or hours; a key it could make would not.
- **Signing in with a company's own provider (OIDC) comes later**, and will end in the same session with the same permissions.

## Addendum: Studio in a process of its own (BLOK-453)

- **It is optional and is the same program.** `blokctl studio serve` runs from the app's image, so it knows the app's workflows without asking for
  them, and there is no second image to keep on the same version. `serve --studio` goes on and says what replaces it.
- **It reads the database and leaves what is done for the app.** A run is resumed, a job put back and a workflow paused by the code that holds the
  handlers, the connections and the leases. Studio has none of them, so it writes the request in `blok_studio_asks` (host migration 40) and a
  `serve --workers` takes it. A direct call from Studio to the app would need a route in the app, which is what this removes.
- **The app does a request through the same router, as who asked.** Its permission was judged by Studio and is judged again, and only the routes marked
  in the access table can be asked for. A new `operate` route has to say how it is done, or a test fails.
- **Each route says whether twice is as good as once.** A request is held with a lease of 30 seconds. When the app that held it died, a pause or a
  cancel is done again; a new run or a signal, only when an idempotency key makes the second one harmless; a batch, never: its end is said
  to be unknown. After three apps died with one, it is given up.
- **A request nobody took is taken back.** It is good for a minute, and Studio waits 15 seconds before it withdraws it, so an app that comes back
  later does not act on what somebody gave up on. "Nothing was done" is only said once the row is gone.
- **The app says that it is there every 30 seconds**, and is believed for 90. That is how the buttons know to be off. An app that lets its database
  rest (ADR 0078) says it is there until the rest ends, instead of waking it.
- **The request and its answer are sealed like the journal**, since a signal carries a customer's data, and go after a day.
- **It applies the host's migrations and never the app's.** Those belong to the deploy.

## Addendum: one Studio for every project of a panel (BLOK-547)

- **A gate in front of the same Studio, and not a second API.** `studio_api/gate` answers `/<project id>/...`, finds the session, and gives the request
  to the project's own `studio_router` without the id. Everything after it (the access table, what is hidden, the record, the asks) is what
  `studio serve` has. Behind a gate the guard takes only the caller the gate gives: a key or a token of the app opens nothing there.
- **The panel gives a ticket and not a signed token.** A ticket works once, for a minute, and is traded server to server for the database's address and
  the journal keys, so none of them ever reaches a browser. It goes by `postMessage` and in a body, never in an address that a log keeps.
- **A session is of one project.** It is kept as the hash of its id with the project's, and its cookie is named after the project, so the cookie of one
  under the address or the name of another opens nothing. `__Host-` keeps an app under the same domain from planting one. It lives in memory: a
  database for sessions would be one more place with the secrets of every customer, and what a restart costs is a ticket.
- **What the project is comes from its last release** (BLOK-449), read with its workflows, contracts and lines. The engine made from it knows the
  contracts and has no handlers (`EngineBuilder::only_to_show`), so nothing of a customer's code can run in a process that holds many customers.
- **Looking never migrates.** The app may run an older BLOK than the Studio, and its next start would find a schema it does not know. The store opens
  without migrating (`SqlStore::connect_to_look`) and refuses a database that lacks what Studio reads.
- **A value sealed under a key nobody gave reads as not kept** (`why: "sealed"`), where an app would refuse to go on. A viewer decides nothing by it.
- **Every project here has the same origin**, so an answer of the API carries `sandbox` and `default-src 'none'`: what a run of one customer
  holds is never a page or a script for another. The screens may be framed by the panel alone, also when the browser kept them and gets a 304.
- **Live views read the database every second** and end with the session. A listener for each open project would keep a connection on each.
- **Only Postgres**, unless the panel is on this machine: otherwise the address of a file would open a file of the service.

## Addendum: the app's tables (BLOK-452)

- **To look, never to write.** A change by hand skips the workflow that keeps the rest right, its undo and its record. What must be changed is a
  workflow or a migration, which are reviewed.
- **Rows are a permission of their own.** `seeValues` is about runs, and who follows runs need not read every customer. A key made before this, a key
  made without naming it and a `blok:studio` token do not have it. A key gives only what it has, so it cannot be had by making another.
- **Reading is recorded like an action**, before it is done, since here looking is what can do harm. The record has the columns of a filter and not
  their values, or it would be a copy of the data with less protection.
- **Secrets are hidden by the server, for everybody.** By the names BLOK already redacts, the project's `redact`, and words that columns use for them
  (`hash`, `salt`, `secret`). A foreign key to a hidden column is hidden too. A hidden column takes no filter or order, and a JSON column takes no
  filter by its content: with either, a value could be found letter by letter.
- **The database is asked through a port of its own** (`TableLook`, in `blok-engine`), on a read-only connection, with the time limit in the database
  itself. On SQLite the limit is a progress handler. The names of tables and columns come from the database's catalog and never from the request.
- **A count is not worth a scan.** Past 10,000 rows the answer is PostgreSQL's estimate, or "at least".
- **Who writes and reads a table is found in the SQL** of queries and handlers. A name that a handler puts together as it runs is not seen.

## Addendum: numbers and lines of several processes (BLOK-456)

- **Each process is asked, and nothing is kept in one place.** Copying every series and line into the app's database would make the smallest app pay
  for a store it already has on disk. A question is a row of `blok_studio_asks` for one process (`for_app`), as an action is a row for any, so there is
  no address to find, no port to open and no key between processes. A row is sealed as the journal is, and goes away once it is read.
- **A query is split where series stop depending on each other.** Each process works out the selectors and the functions of one series (`rate`,
  `increase`) on the steps of the query and sends points; the sums, the averages, the operators between vectors and `histogram_quantile` are done over
  all of them together. Adding up the answers of each would be right for a sum and wrong for the rest. `blok-promql` checks both ways give the same text.
- **An answer that lacks a process says which.** One that did not take the question in 4 seconds is named and left alone for 20, so a page
  with many panels does not wait for it in each.
- **`instance` is the machine and the port**, as in Prometheus: two processes of one machine would otherwise be one series.
- A process with no workers listens for questions too when it keeps something. The alert rules still see one process.

## Addendum: the app's connections, panels and lines inside a panel (BLOK-558)

The Studio of BLOK-547 opens a project by its database alone, so three screens were missing. Each now comes from who already has the answer:

- **Panels from the runs.** The database has every run of the last days, with its duration, state and steps. `RunNumbers` answers the queries on
  `blok_workflow_*` and `blok_step_*` from there and leaves any other to the app's replicas. The app stays asleep, and a project that keeps no
  metrics has its panels. A step's numbers come from the traces that were kept (a sample, weighted), a run's from all of them. An answer that
  would begin before the oldest kept run carries `sinceMs`.
- **What the project says of itself, from its release.** A release now keeps the text of `blok.json`, `blok.lock` and `dashboards/*.json`, not only
  their hashes. Nothing in them is a secret. A release of an older BLOK opens without them, and so does one with something this BLOK does not read.
  The names in `redact` are hidden from this Studio too, which before only knew BLOK's own.
- **Connections from two sides.** The panel names what it gives the app, the database says the rest in clear: versions, reads, the state of an
  account. With one side alone, connections that are there would look missing, so both are needed or the screen stays hidden. Nothing is opened:
  this Studio never gets `BLOK_SECRETS_KEY`.
- **Lines through the panel, by person.** The panel's store has the lines of many projects, so Studio does not get a key to it. Each ticket brings
  a pass for that person and project, which stays in their session and never in what is shared by everybody who has the project open.

## Addendum: editing a published app through Git (BLOK-458, CLOUD-513)

- **The repository is the truth, and Studio is one more person who commits to it.** A published app is an image: a file changed in it would be lost at
  the next deploy and would have no author. So `studio serve` keeps the routes of `dev` and changes only where they write (`ProjectFiles`).
- **One branch, `blok-studio/<branch>`, for everybody.** A branch for each person would hide from one what another did, and end in joins nobody asked
  for. The hash a person opened still guards each file.
- **GitHub's REST API and no `git` in the image.** A save is a tree, a commit and a move of the branch that must be a fast-forward; when somebody was
  first it is done again on theirs, four times at most. Nothing is ever forced.
- **The page publishes what it showed.** The commit it looked at goes with the request. What cannot be loaded is not joined, and a protected branch is
  never joined even when GitHub would let that token.
- **Going back is one more commit** with the tree that is deployed, so a mistaken discard can be found.
- **Drafts stay in the app's database**, since a draft may hold what its author would not commit, and a commit for each key pressed helps nobody.
- **Nothing runs there.** Trying a workflow and running its tests need the project's code and connections; the repository's own checks do that.
- **Many projects: the panel gives the repository with the ticket, and a short token of that repository alone.** Without it `edit` is not given. The
  service holds the token in memory, and each new ticket replaces it for everybody who has the project open.
- **The copy of the repository stays on disk, and memory has only its names and hashes.** Counting its texts against the memory would close the
  projects of others for what one owner wrote (BLOK-612). What is read of it is measured before it is parsed, and code is never parsed there: a
  parser that recurses ends the process of everybody (BLOK-621).

## Addendum: asking in words (BLOK-451)

- **The person's own account pays, and nothing else is tried.** The key is typed in the settings and kept in the home folder, not in the project, where it
  could be committed. A key in the environment is not picked up: it may belong to the app, or to somebody else.
- **The model proposes and the check decides.** It writes the whole workflow, reads what `blokctl check` says, and tries again. A proposal with a node
  that does not exist, or that cannot be read, is never shown. Another problem is shown on its block, as in any draft.
- **It has no tool that writes, and none that reads the app.** Its five tools find a node, read a contract, read the guide, ask to bring something and
  propose. So a text that tries to give it orders can at most change a proposal that a person reads.
- **Values become marks before they leave** (`assistant/mask.rs`). A literal in a workflow is often a customer's address or a price; the structure is
  enough to change it, and the marks turn back into the same texts on the way in. A mark that does not exist is refused.
- **Bringing a connector is a plan of the person**, with the same dialog as from the catalog. The ask is made again after it.
- **Plain HTTP and two APIs, no SDK.** Most services and local servers speak one of the two. Redirects are not followed, since the key would go along.

## Addendum: asking in words in a published app (BLOK-697)

- **Each person still brings their account.** One of the app's, or of the panel's, would make somebody pay for what others ask, and would need prices and limits
  that nobody asked for.
- **The key is in the person's browser, sealed by the server.** A table of keys would make the app's database, and the panel's one Studio, worth
  stealing. The browser alone, in the page's storage, would give the key to any script that got in. Sealed in an `HttpOnly` cookie, neither half is of use
  alone. The person's id goes into the seal, so the cookie of one is nothing in the session of another. The price: a browser holds only about 4 KB, and each browser asks once.
- **The server reaches only public addresses over HTTPS.** Under `dev` the address is the person's own computer. Here it is typed by somebody and called by a server, so it goes
  through the guard of `http/request@1`, at the moment it is called too.
- **It proposes with what the project has.** Nothing is brought into a published app, so the model has no tool that offers it, and says what is missing.
- **Spaces while the model thinks.** An ask takes up to 6 minutes and proxies close a silent request much sooner. JSON ignores the spaces; the cost is that the status is
  already sent, so a late error comes with 200 and the page looks at the body. An event stream would say the same with a second protocol for one route.
- **The check waits for its turn like any other.** An ask holds no memory of the shared Studio while the model writes, and stops when the session ends.
- **The person's AI is not trusted either (BLOK-713, BLOK-714).** Its address is whatever somebody typed. So the calls of an answer, the size of the conversation, what a mark may
  add and the asks of one project are limited here, and none of them by the usage that the provider tells. Eight asks then fit in the memory nobody else counts on.
