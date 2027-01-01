# Changelog

All notable changes to BLOK 3 are recorded here. Versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html), and the git tag `vX.Y.Z` is the canonical version.
What an app must do to take a release goes under its `### Upgrade` heading: `blokctl upgrade` prints
those items (and the `Breaking`, `Security`, `Changed` and `Removed` headlines) for every release a
project moves through.

The TypeScript line (0.x to 2.x) has its own [frozen changelog](docs/history/CHANGELOG-ts.md). Its code
stays at the [`v2.5.5`](https://github.com/well-prado/blok/tree/v2.5.5) tag.

## [Unreleased]

## [3.0.0-beta.52] — 2027-01-01

Answers to people who signed in stay out of caches, a run that is alive is no longer dropped after a busy database, and a sign-in says when the app cannot send its code.

### Upgrade

- **Nothing to do by hand, unless a browser or a CDN is to keep what a route with `auth` answers**: such an answer now leaves with `Cache-Control: private, no-store`, so say otherwise in that route's `response.headers`. No migration.
  An app with `@blok/auth --with code`, `magic-link` or `social` that sends no e-mail gets a warning from `blokctl check`: add the sending step to `workflows/v1/auth/deliver-code`.

### Changed

- **Answers to people who signed in stay out of caches (BLOK-762)**: a route with `auth` (`required` or `optional`) answers with `Cache-Control: private, no-store`, errors and pages too, and so does any answer that sets
  a cookie. They said nothing before, and a CDN or proxy set to keep them could give one person's answer to another. A `Cache-Control` of the route, or of blok.json `defaults.response.headers`, stays as you wrote it.
  If you count on a browser or a CDN keeping such an answer, say so in the route. See [the guide](docs/guides/auth.md#caches-between-you-and-the-caller).

### Fixed

- **A sign-in no longer promises a code nobody sends (BLOK-766)**: in an app whose `auth/deliver-code` has no step that sends, a sign-in with GitHub, Google or Apple that needs a code goes back to `/auth/social` and says
  that this app cannot send e-mail yet. It said "We sent a code" and the person waited for nothing. `blokctl check` warns the owner too (`Sign-in messages:`), for `--with code` and `--with magic-link` as well. In `@blok/auth` 3.8.1.
  `workflow/describe@1` answers `acts` for each workflow: false when it surely only computes and reads.
- **A run that is still alive goes on after its database was too busy to answer, or its process was starved (BLOK-765)**: past the margin of its lease, the run asks the journal once more and stops only
  when another worker took it, or when nothing answers. It stopped without asking, so a step that works for minutes started again for nothing. And a process renews the runs and the jobs under way in it before it
  claims others whenever their leases are about to end by the clock, so it never takes its own a second time.

## [3.0.0-beta.51] — 2027-01-01

Sign in with Apple, queries that say which columns are never null, a `doctor` that warns about missing security fixes, and stops that reach workflows called by another.

### Upgrade

- **Nothing to do by hand.** No migration and no new error. In an app with `@blok/auth --with social`, `blokctl upgrade` adds the route `POST /auth/social/apple/callback`; the Apple button shows only once you add its key.

### Added

- **A query says which of its columns are never null (BLOK-747)**: `-- blok:not-null subscriber, total` in the comments at the top of `queries/<name>.sql`, for what the
  database cannot know, such as the `jsonb` answer of a SQL function. `blokctl check` then gives no `Null JSON` warning for them, types them so in `.blok/queries.d.ts` and
  `.blok/queries.json`, and refuses a name the query does not return. `blokctl test` fails a case in which one is null.
- **`blokctl doctor` warns when an official block lacks a security fix (BLOK-756)**: which block, what was fixed and in which version, and the command to run. When you changed files of that block it says that it
  cannot be sure, and which files to look at. It also names the files an upgrade left with a conflict, where a fix may not be in yet. The warnings show when `doctor` fails for another reason too, and never
  make it fail. It asks no server: it knows the fixes released up to the version of the `blokctl` you run. See [the guide](docs/guides/catalog.md#security-fixes).
- **Sign in with Apple, beside Google and GitHub (CLOUD-661)**: `blokctl add block @blok/auth --db sql --with social`, in `@blok/auth` 3.8.0. Put `apple.clientId` (the Services ID), `apple.teamId`, `apple.keyId` and
  `apple.privateKey` (the text of the `.p8` file) in the connection `social`, and the button is there. The app signs Apple's client secret at each sign-in, so nothing is renewed every six months. An address of Apple's own, the
  ones that hide a person's included, enters at once; any other is proved with a code. Apple works on `https` only. See [the guide](docs/guides/social-sign-in.md#apple).

### Fixed

- **Stopping a run reaches a step of a workflow called by another (BLOK-759)**: `ctx.signal` (and each other language's form) aborts there at once too. It stayed silent inside a called workflow, so a long step
  worked to its end.
- **`blokctl serve` ends when its port is taken (BLOK-758)**: it says `server_bind_failed` and exits with a failure. It waited for a stop signal that nobody sends, and the error never showed.
- **Runs that start in one millisecond are listed in the order they came (BLOK-757)**: newest first, like the others. Their ids now sort as they were made, and lists put the later id first.

## [3.0.0-beta.50] — 2026-12-31

A security fix for apps with `@blok/auth` that let people sign up with a password.

### Upgrade

- **Every app with `@blok/auth` on `--db sql`: run `blokctl upgrade`, then deploy (BLOK-755)**. An app that does not stays exposed. `@blok/auth` 3.7.1 adds no migration and no new error.
- **If the upgrade lists a `CONFLICT` in a file of `auth`**, the fix is in only once you resolve it.
- **A workflow of your own that calls the block's nodes must pass the new inputs** ([the guide](docs/guides/auth.md#what-you-get)):
  - `auth/issue-session@1` after `auth/passkey-verify@1`: `"credentialId": "${verified.credentialId}"`. Nothing breaks without it, but that sign-in does not get the fix.
  - `auth/oauth-authorize@1` and `auth/oauth-device-approve@1`: `"sessionId": "${auth.claims.sid}"`. Without it, a person who has just proved the e-mail of an account opened with a password
    is sent to sign in for 20 minutes, even after signing in again. Nobody else notices.
- **People signed in before the deploy** stay signed in. One who proved their e-mail in the 20 minutes before it may be asked to sign in once more for single sign-on.

### Security

- **Access from before a person proved their e-mail could outlive it (BLOK-755)**, in apps with `@blok/auth` up to 3.7.0 that let people sign up with a password and use the OpenID Connect
  provider or passkeys. `@blok/auth` 3.7.1 fixes it. The person who proved the e-mail goes on using single sign-on at once.

### Changed

- **Access tokens of `@blok/auth` carry `sid`**, the session they belong to (`${auth.claims.sid}`), on `--db sql`.
- **After an e-mail is proved, new API keys, passkeys and second factors wait 20 minutes**, where it was 15.

## [3.0.0-beta.49] — 2026-12-31

Sign in with Google and GitHub, workflows that store no value, and runs that keep what they read and how a step failed. Apps with `@blok/auth` have a security fix to take.

### Upgrade

- **Every app with `@blok/auth`: run `blokctl upgrade`, then deploy (BLOK-753)**. An app that does not stays exposed. 3.6.1 adds no migration of its own.
- **If you changed `refresh.mjs`, the upgrade may list `CONFLICT nodes/v1/auth/refresh/refresh.mjs`**: the fix is in only once you resolve it, so keep the block's version and put your change
  back on it. The same goes for `lib/lib.mjs` and `lib/oauth.mjs`. `auth/refresh@1` no longer calls `openSession` of `lib.mjs`.
- **An app that ends sessions with SQL of its own**: follow [the guide](docs/guides/auth.md#sign-a-person-out-everywhere).

### Security

- **Signing out everywhere could leave a session alive (BLOK-753)**, in apps with `@blok/auth` up to 3.6.0 on Postgres or with `--db memory`. `@blok/auth` 3.6.1 fixes it, also for the
  tokens the OpenID Connect provider gives to clients.

### Added

- **Sign in with Google and GitHub: `blokctl add block @blok/auth --db sql --with social` (CLOUD-661)**, in `@blok/auth` 3.7.0. A page with the buttons at `/auth/social`, PKCE, `state` and `nonce`, the session in the `blok_session` cookie, and
  the users in the app's own database. The connection `social` holds the two clients, and the way back is the app's own `BLOK_PUBLIC_URL`. A new account joins the person who has its e-mail, or makes one, by itself only when the provider answers for that
  mailbox (Google, for `@gmail.com` and Workspace); any other proves it with a code sent there, made for that very sign-in. The runs store no value (`neverStore`), and on https the cookies of a sign-in under way have the `__Host-` prefix. A GitHub account that shares no e-mail is asked for one. An app that has the block changes nothing: `blokctl upgrade` brings no new route, table or
  error to it. See [the guide](docs/guides/social-sign-in.md).
- **`"neverStore": true` on a workflow or a step: its values are stored nowhere (BLOK-750, ADR 0083)**: not the request, the answer, what steps return, an error's text nor
  what nodes log. State, times, sizes and error codes stay, and the caller gets everything. On a workflow, a run that a crash cuts short is not resumed (`input_not_kept`), and an
  `Idempotency-Key` sent again gets 409 `answer_not_stored`; on a step, the run stays durable, and once a value is gone, or read again and changed, any step or `wait` that has not ended and needs it fails with `output_not_kept`, a check with no effects too, and no `catch` takes it. On a step it is **experimental**: its rules may still change. The recommended ways are the whole workflow and `continuous`. `blokctl check` refuses what needs the values (`wait`, `undo`, a queue) and
  warns where a copy may stay (`stored-copy`) or a crash leaves a run half done (`not-resumed`). See [the guide](docs/guides/storing-nothing.md).
- **`"continuous": true` for a polled route or a busy cron (BLOK-750)**: its runs keep no journal, and the passes that change nothing or fail alike have one history row a
  minute, not one each. A pass that a crash cuts short is not resumed: the next request or tick is a new one. `blokctl check` names the step that would make every pass a durable run. `/metrics` still counts them all.
- **`blokctl check` warns about a field of a row that may not be there (BLOK-745)**: `${user.rows.0.email}` fails the run with `workflow_ref` the first time the query finds
  nobody, and nothing said so before. Prove the row is there with an `if` or a `fail` (`${user.rows.0} == null`), or set `"expect": 1` on the step. A total, a `SELECT` with
  no `FROM` and an `INSERT` of written values always return a row, and `${claim.rowsAffected} == 1` proves it too.

### Changed

- **The authoring rules ask for TypeScript in new nodes (BLOK-754)**: the `AGENTS.md` and `CLAUDE.md` that `blokctl init` writes, and the `blok-builder` skill, say so. Nodes in `.mjs` work as before.
- **A run that wakes reads the steps it finished in one query (BLOK-744)**: it read them one by one, so each wake of an old run cost more than the one before. With 2,000
  finished steps on Postgres, 27 ms where it took 601 ms.
- **A step that failed for good is not tried again by accident (BLOK-752)**: some runs got a second chance they did not ask for, and now end as failed.
  - The `onError` of the step meets a passing error (its alert service is away): only the `onError` is tried again. Before, the failed step was too, and the run could end `completed`.
  - One branch failed for good and another is tried again: only the other is. Before, both were.
  - An `undo` failed for good and the process died: the run ends `stuck`, as it does without the crash. Before, the undo was tried once more.

  For more tries, have the node list the error in `retryable` and set `"retries"` on the step. A run that ended `failed` or `stuck` goes on by hand (`POST /__blok/api/runs/<id>/resume`), and that tries the
  step again; one that was undone (`compensated`) runs again as a new run (`blokctl rerun`). While a run is open, the text and details of such an error are stored with it, as those a `catch` takes are; a step with `neverStore` keeps only the code, the node and how long to wait.
- **`blokctl serve` lets browsers keep an Expo web build for a year (BLOK-748)**: its files carry a whole digest (`entry-60f8a7d9fb5a2879efcecd7d8e67199b.js`) and were asked for
  again on each use, waking an app that sleeps.
- **A short hash is believed only when it surely is one (BLOK-748)**: the files Vite's `.vite/manifest.json` lists under a hashed name, or, without a manifest, a file in
  `assets/` whose name ends in 8 characters that read like no word, size or date. Before, `assets/user-Settings.js` and `assets/hero-1280x720.png` were kept for a year too.
  An error for a hashed name (404, 416) answers `no-store`. `blokctl dev` answers as before.

### Fixed

- **What a run read is stored before a step acts outside (BLOK-751)**: a step that acts outside (a call, a mail, a payment) started before what the run had read was stored. When
  the process died during such a step, the run read again, could find what the step itself had changed, take the other side of an `if` or miss an item of an `each`, and still end `completed`.
  What it read is now stored as the step starts, in the same commit, and stays the same when the run goes on. A run that was undoing when its process died also goes on undoing, where
  it could end `completed` half undone.
- **A failure that led to something stands (BLOK-752)**: a step failed for good, its `onError` sent an alert, and the process died. The run that went on tried the step again, and when that went
  well it did the steps after it and ended `completed`, with the alert sent. With a `wait` in the `onError` this happened with no crash at all. The failure is now stored with whatever the run does
  because of it, in the same commit, and holds while the run is open: for a step that reads or acts, an item of an `each`, a `transaction` block, a called workflow and a `wait` that ran out. A try
  that is not the last is not kept, and going on with a run that ended `failed` tries its failed steps again, as before.
- **A release tries the push of its image again when the registry refuses it (BLOK-746)**.

## [3.0.0-beta.48] — 2026-12-28

What building a delivery app on BLOK 3 found: commands that keep your files as you wrote them, and a check and a log that tell the truth sooner.

### Added

- **`blokctl check --db` warns about a read inside a `jsonb` column that may be null (BLOK-741)**: `${quote.rows.0.slot.from}` failed the run with `workflow_ref` the first
  time `slot` was null, and nothing said so before. Prove it is there with an `if` or a `fail`, or type the column in the step's `output`.

### Changed

- **An app that waits for its database at boot says where the time went (BLOK-737)**: `blok: the database answered after 12.1 s (its name was found after 11.9 s)`, and a wait
  that ends with no answer says so too, where it ended in silence.
- **A step's `catch` takes `missing_connection` (BLOK-739)** when its node has a connection, or it runs a workflow whose nodes have one: a route may ask
  whether a feature is set up and answer. Before, `blokctl check` refused the code unless the node declared it.
- **`blokctl add connector` turns Bun on only for a connector that needs it (BLOK-738)**: an app on Node.js stays on it, as with `blokctl node add`.

### Fixed

- **A command that changes `blok.json`, or adds packages to `package.json`, leaves the rest as you wrote it (BLOK-738)**: the order of the keys, the spaces and what
  BLOK does not know. Before, the whole file was written again.
- **A server of routes no longer warns that "the workers were not told of new work" when it is only stopping or starting (BLOK-740)**: the log says it after a
  minute without getting through, and at once when the workers refuse the notice.
- **`blokctl test --faults` ends on a workflow that starts another without waiting for it (BLOK-743)**: that run has a fault test of its own, and following it, with every
  fault in every round it takes, made hours of it. The report names it, and the command now says how many faults there are and how many ran.

## [3.0.0-beta.47] — 2026-12-28

Studio edits projects of GitLab, Bitbucket and GitHub Enterprise, asks an AI for a workflow in a published app, and a check that finds more before a run does.

### Upgrade

- `blokctl check` now refuses a value written in a workflow that is outside the bounds of its field in the node's contract (BLOK-719), such as `"bytes": 6` where
  the least is 8. That step failed each time it ran. Change the value, or the node.
- `phone/parse@1` answers `valid: false` for a number outside Brazil with fewer or more digits than its country has, where that count is fixed (BLOK-717).

### Added

- **Studio edits and publishes projects of GitLab, Bitbucket, Bitbucket Data Center and GitHub Enterprise (CLOUD-627)**, as it does those of GitHub: blok.json
  `"studio": { "git": { "server": "gitlab", "url"?, .. } }`, or what a panel gives in `git_server`. A save is a commit on `blok-studio/<branch>`, and publishing
  opens a pull request or joins it. A server that a panel's customer names is never one inside Studio's own network.
- **Asking for a workflow in words also works in a published app (BLOK-697)**, in a Studio that edits through Git, alone or with `--tickets`. Each person uses their own AI
  account. The server keeps no key: it is sealed in a cookie of the person's browser, for 30 days. The AI must be at a public `https://` address, unless the
  Studio runs with `BLOK_HTTP_ALLOW_PRIVATE=1`.
- **A build on your own hosts fetches from a Git server with a certificate of your company's authority (CLOUD-631)**: the control plane sends that authority's
  certificate with the access, and `blokctl agent` gives it to git for that fetch alone, beside the public authorities.
- **A guide for deploying to BLOK Cloud from your own pipeline (CLOUD-626)**: ready files for GitLab CI, Bitbucket Pipelines and GitHub Actions, and what a
  runner in a closed network needs to reach ([docs/guides/pipelines.md](docs/guides/pipelines.md)).

### Fixed

- **A file of `public/` is found when its address arrives encoded (BLOK-725)**: `/%5Bid%5D-x.js` now gets `[id]-x.js`, and `%20` a space. A CDN encodes the
  brackets a browser sends, so an Expo app with an `[id]` route broke on BLOK Cloud and worked locally. An encoded `..`, `/`, `\` or zero byte still names no file.
- The canvas of Studio had two grids of dots, the one of the page and its own, one over the other. It now has only its own, which moves and zooms with the
  blocks (BLOK-728).
- Studio inside a panel (`--tickets`) asks for the workflows and the map together with who is in, one trip to the service less before the first screen (BLOK-729).
- **The access rule of a route with `live` holds in full (BLOK-718)**: when the rule has an `allow`, a caller it refuses now gets its 403 before the first event.
  Only the rule's node was asked, so a rule that relied on `allow` let the caller read the stream.
- `blokctl check` compares a value written in a workflow with the least, the most, the length, the pattern and the format its field takes (BLOK-719).
- A query whose parameter is a whole number and goes to something that takes only `integer`, like `make_interval(mins => $1)`, runs as `blokctl check --db`
  says it does, with no cast in the SQL (BLOK-711).
- `phone/parse@1` reads a number written with the code of its country and a zero or one before the area, and checks how many digits it has where its country fixes that (BLOK-717).
- `queue/enqueue@1` in a step inside several `each` and sub-workflows no longer fails because the id it makes for the job is over 200 characters (BLOK-723).
- `blokctl test --faults` knows that a `transaction` block is one commit, and keeps its journal in the test's database, as `serve` does: a crash inside the
  block, which undoes it whole, is no longer told as a step that ran twice (BLOK-709).
- A folder that `blokctl edge` serves by itself (`static`) finds a file whose address arrives encoded, like `/%5Bid%5D-x.js`, as `serve` does with `public/`
  (BLOK-727). An encoded `..`, `/`, `\` or zero byte names no file.
- `blokctl check` warns about a favicon, a `theme-color` or another tag in the head of `client/index.html`, which no page gets: pages are answered with
  `templates/app.html` (BLOK-726).
- The Studio of a published app that edits through Git reads the project's access rules, so a route's form offers them (BLOK-710).
- A Studio of many projects (`--tickets`) counts the memory of a request until its work ends, also when the browser closed it before (BLOK-716).
  A statement whose answers did not all come within 20 s, and work that takes over a minute (five for an edit), are given up, so a database that stops
  answering keeps nobody else out (BLOK-732).
- A Studio of many projects (`--tickets`) limits all that a project's own database server may send, which may be a program that only speaks as Postgres:
  each row and each value weighs what it takes in memory, also a null, and the settings and columns it tells of have a limit. One request could take over
  2 GB, and the Studio restarted for everybody (BLOK-733).
- On Windows and macOS a hidden file of `public/`, or of the `static` folder of the edge, is not served under another name the system gives it either (BLOK-730).
- In a Studio of many projects (`--tickets`), opening a project takes no more memory than its opening waited for, whatever size its database says its last release
  has. One opening could take over 1 GB, and the Studio restarted for everybody (BLOK-735).
- One person has at most half of the memory such a Studio reads with, over all their projects and requests, so a slow database of theirs leaves room for the
  others. They open two projects at a time, and everybody together three (BLOK-734).

## [3.0.0-beta.46] — 2026-12-28

An installer for Windows, more of n8n, folders of GitLab and Bitbucket on BLOK Cloud, and an app that finds its database sooner when it wakes.

### Upgrade

- In an app made with `blokctl new --blueprint saas` or `internal-tool`, add `"query": { "type": "object", "properties": { "returnTo": { "type":
  "string" } } }` to the `http` trigger of `auth/page-login` and `auth/page-signup`, so that its pages pass `tsc` (BLOK-701).

### Added

- **An installer for Windows (BLOK-703).** `irm https://raw.githubusercontent.com/well-prado/blok/main/install.ps1 | iex` checks the SHA-256, installs
  `blokctl` and adds it to the PATH. Each release is now installed on Linux, macOS (Apple Silicon and Intel) and Windows, and follows the start of the guide there.
- **About 140 more operations of services, SQL Server and older ways of writing an expression come over from n8n (BLOK-685)**: Salesforce, Pipedrive, Zendesk, Stripe,
  SendGrid, Brevo, NocoDB, Asana, Linear, GitLab, Mattermost, Dropbox, Box, Elasticsearch, FTP servers that speak SFTP and others; `$item(0).$node["Step"]` and
  `$jmespath`; a batch with every item; and a schedule whose hour is written as an expression.
- **`blokctl cloud deploy` from a checkout of GitLab, Bitbucket or GitHub Enterprise links the project to it (CLOUD-630)**, as it does at GitHub, when the team
  connected that server in the panel: every push to the default branch then deploys. Only the address of `origin` is sent, without its user, password or token.

### Fixed

- The first tick of a new cron, when several replicas start together: one that started late took back the mark another had moved, so the tick waited or
  counted as due after it ran. The first mark is now written once (BLOK-707).
- `blokctl node search`, `blokctl catalog search` and the search of Studio put a word that starts with what you typed before one that only has it inside:
  "place" finds `open-meteo/search-place@1` first, not `google-docs/replace-text@1`. `node search` prints the 20 best and says how many more there are (BLOK-698).
- The name of a block has the label "Block name" in Studio, so that it no longer reads like a field `name` of its node (BLOK-702).
- The first page of an app made with `blokctl new --blueprint saas` or `internal-tool` leads to its resources, to sign in and to create an account (BLOK-699).
- The sign-in and sign-up pages of those apps pass `tsc` (BLOK-701).
- An app that wakes before its network does finds its Postgres within half a second of the network opening. `serve` opened one connection and
  the system asked again ever more rarely, so up to 8 s went by for nothing. It now says in the log when the database took over 1 s to answer (BLOK-695).
- **Studio no longer shows an optional connection as one to fill in (BLOK-704).** Connections, its number in the menu and the notices listed in red the
  ones a workflow names and nobody gave, also when each node that takes them says `"optional": true`, as `jwt` and `totp-key` of `@blok/auth`.

## [3.0.0-beta.45] — 2026-12-27

A node works the same in all 13 languages, a failed run says why, much more of n8n comes over, and signing in closes three doors.

### Upgrade

- `blokctl upgrade` brings `@blok/auth` 3.6.0 with the migration `blok_auth_3_5.sql`. Accounts that exist are not touched.
- The first time somebody proves the e-mail of an account that was opened with a password after this (a code, a link, a provider), that password and the
  sessions, API keys and passkeys from before end, unless two-factor sign-in is on (BLOK-688). Tell your users they may set the password again. An app that
  proves the e-mail at sign-up in a flow of its own deletes the user's row of `blok_auth_unproven_emails` when it does.
- `GET /auth/oidc/callback` now wants the cookie `blok_oidc_state` that `GET /auth/oidc/start` sets (BLOK-689). A client that is not a browser and
  finishes the sign-in must send it. A copy of these two workflows of your own should do the same.
- Run `blokctl deploy init` again (or let `blokctl upgrade` merge the Dockerfile), so that a build whose Bun or Node.js did not download stops
  (BLOK-680).
- For who writes tests in Rust with the fault kit: `run_with_faults` takes `&Arc<Engine>` (BLOK-652).
- `blokctl check` warns when two PHP files declare the same function or class, or two Elixir files the same module: the nodes of each language share one
  worker, where the second file never loaded, or replaced the first one's code. Give each PHP file its own `namespace` (and write `\BlokError` in it), and name
  each Elixir module after its node.
- Every `.go`, `.java`, `.kt`, `.swift` and `.cs` file in a node's folder is now compiled with its handler. Move away one that is not part of the node;
  tests (`_test`, `.test`, `Test`, `Tests`) are left out.
- Ruby: a file a handler takes with `require_relative` is now the node's own, like the handler. To call its top-level methods from inside a class, put them in a
  `module`.
- Swift: a `switch` over the generated `BlokJSON` needs the new case `.integer(Int64)`, a whole number past 2^53.

### Added

- Asking for a workflow in words opens from three more places in Studio: the **+** of the sidebar, the search (Ctrl K) and the choice of a block, which
  puts the place of the block in the words (BLOK-635).
- **`ctx.kv` in every language (BLOK-681).** Ruby, PHP, Elixir, Go, Rust, Swift, Java, Kotlin, C# and Dart handlers use the host's key-value store as
  JavaScript and Python do: `get`, `set`, `delete`, `incr` and `publish`, in the forms of the languages guide. `blokctl check` asks for the `kv` effect in all of
  them. A time to live or a step that is not a whole number is now refused with `kv_invalid`; it ended the worker before.
- **A Go, Java, Kotlin, Swift, C# or Python node may have more than one file (BLOK-656).** What is beside the handler is part of it, and so is a module
  its contract lists in `uses.modules`. Two nodes may each have a `helper` with the same names. The
  [languages guide](docs/guides/languages.md) also shows the database, a connection and long numbers in every language (BLOK-661).
- **A form whose questions are only known when it opens (BLOK-664).** `"form": { "title", "from": "survey/page@1" }` names a node that says the fields and
  their schema each time, or that the page waits, goes elsewhere or says a text (docs/guides/forms.md, ADR 0080).
- **Forms of n8n with more than one page come over (BLOK-539)**, and so does a Wait for a call or a form: the run sleeps between them, at an address nobody can
  guess, and the last page keeps its words, its address or its file.
- **Code steps of n8n in Python come over (BLOK-677)** as Python handlers with the same code.
- **An HTTP Request of n8n that follows the pages of the answer comes over (BLOK-683)**, by a parameter, a header, a field of the body or the address of the
  next page, until an empty answer, an expression or a status, with its limit and its pause.
- **More of n8n comes over (BLOK-684)**: a workflow written inside the step or the tool that calls it, a signature whose secret comes with the item, the hash of
  a file, and code that names a step by a value it works out.

### Changed

- **A block brought into a route in Studio answers for its own errors (BLOK-633).** Each error of its contract gets a status in the trigger, as
  `blokctl new workflow` gives it, so what is left to fill is its inputs. A credential an outside service refuses is the app's, never a 401 to the caller. `blokctl new
  workflow` now gives 429 to `rate_limited` on a node with no connection.
- Studio's list of blocks says which service a catalog block is of, and no longer reports an optional connection as missing (BLOK-632).
- "Run with" in Studio starts with the fields the route asks for and its blocks read, and asks a GET for its query and path instead of a body (BLOK-644).
- `/__blok/api/metadata/<namespace>` answers 403 `reserved_namespace` for what BLOK keeps there itself (`blok.*`, `studio-*`, `run-deletions`; BLOK-690).

### Fixed

- **An image without Bun or Node.js no longer builds as if all was well (BLOK-680).** When `bun.sh` or `deb.nodesource.com` did not answer, the
  Dockerfile of `deploy init` went on, and the app failed only at start with `missing_host_runtime` (or ran on Debian's older Node.js). The build
  now tries the download again, then stops and names the site. The same goes for `blokctl dev --vm`.
- **A run that fails in the background says so in the terminal (BLOK-647).** One started by `run/start@1`, or that went on after a wait, a retry or a
  crash, wrote nothing in the log of `dev` and `serve`. It now leaves one error line with the workflow, the code, the step, its node, the message
  and the run's id.
- **A background run whose request misses a field ends at once (BLOK-678).** It stayed open and was taken again until BLOK gave it up as a run that
  never ends; it is now `failed`, with the field in its error.
- **`blokctl test --faults` says why (BLOK-652).** Each run gets a fresh database, so a workflow whose id comes from the request no longer fails its
  second run on a repeated row, and a run that ended failed is told with its error, not "failed with null".
- **`blokctl check` no longer reads a shared module once per node (BLOK-639).** An app of 160 nodes imported from n8n that took 29 s takes 1 s.
- **`errorBody` with another content type sends the text as it is (BLOK-636).** An HTML page went out in quotes, as JSON. A code may also answer a
  redirect: a `status` of 301, 302, 303, 307 or 308 with a `location` in `headers`.
- **Studio shows which field a background run missed (BLOK-643).** A durable run at `/__blok/api/v1/runs/:id` has `message`, the error's own words;
  before, its code and workflow came first and the field was cut off the screen.
- The copies of the repositories in a Studio of many projects (`studio serve --tickets`) no longer fill the disk: the one used longest ago goes,
  and comes back when somebody works in its project. `BLOK_STUDIO_DISK_MB` says how much disk there is, 2048 when unset (BLOK-640).
- A Studio that was killed no longer leaves its copies of repositories behind: the next one to start removes them (BLOK-640).
- SQLite: when a caller gave up on a run in the instant its transaction was being committed, the next transaction given up on stayed open. Every
  step with the effect `db` then failed until a restart, and what was written meanwhile was lost. PostgreSQL was never affected (BLOK-694).
- `blokctl cloud deploy` tells the panel what an execution mode is recommended from (routes, queues and their consumers, the shortest cron, realtime),
  so an app sent from a folder gets the same recommendation and warning as one deployed from GitHub, once the panel reads it. The warning is printed at the end of the deploy (BLOK-687).
- `.blok/runtime-profile.json` says `realtime` for an app whose own files in `public/` open the realtime endpoints (BLOK-687).
- **An HTTP Request of n8n with pages lost all but the first one (BLOK-683)**, and the report did not say so: import again a workflow that has one.
- **A Python handler may import a file beside it and a shared module (BLOK-676)**: `from .rates import RATE`, `from ..lib import money`. `blokctl check` took
  them, but the run failed with "attempted relative import with no known parent package".
- **The first request after a quiet moment no longer waits for the paused workflows (BLOK-673).** Since beta.43 a request that came more than 2 seconds
  after the last one asked the database for them first, one round trip more. A replica now hears of a pause as it is made, so it also holds on the
  others within milliseconds instead of 2 seconds.
- **`bench/hardening/run.sh big` runs again (BLOK-674)**: it nested 20 workflows where BLOK takes 16, and timed requests in steps of 50 ms.
- **Routes and workers apart let their database sleep while both are up (BLOK-682).** With `BLOK_WORKERS_URL` it slept only once the server of the routes
  had stopped, because each counted the other as a second user. Any number of servers of routes may now stay up beside one of workers.
- **A server of the routes that is being stopped no longer keeps its workers' database awake (BLOK-693).** Azure cuts its way to the workers about 20 s
  before it ends; the notice that failed then left a mark that kept the workers from resting for up to seven days. After one notice got through, only a
  minute of failed ones leaves it.
- **An accent or an emoji no longer breaks an Elixir node (BLOK-653)**, nor a Ruby one on a machine with no locale (a service, a CI job, a bare container); and Java and
  Kotlin build in a folder with an accent there (BLOK-654).
- **C# and Swift: a field the output requires and may be null is sent as null (BLOK-655).** It was left out, and the step failed with `invalid_output`.
- **Two nodes of one language no longer mix their code (BLOK-658):** two Ruby helpers with the same method, or two Elixir modules with the same name, such as the
  ones `blokctl new node` wrote for `pay@1` and `pay@2`, answered with the other node's.
- **`blokctl dev` runs what you just edited:** Dart reloads at all (BLOK-666), Rust and Dart see an edited helper file (BLOK-657), Python an edit made in the
  same second as another (BLOK-667), and a change in `lib/` or in `uses.modules` counts (BLOK-668).
- **A broken file that Elixir nodes share answers its error (BLOK-672)** instead of leaving every Elixir node waiting.
- **Go keeps a whole number past 2^53 (BLOK-659)** as an `int64`, and `blok.Int` reads either kind; Swift keeps it in an open field (BLOK-670).
- **Smaller ones:** Kotlin's `count("orders", 1)` compiles (BLOK-660), a compiler's error in Java, Kotlin or C# names the right line (BLOK-669),
  `blokctl runtime list` shows Elixir's version, not Erlang's (BLOK-662), and `blokctl test` shows a long error once (BLOK-663).
- **Own hosts of BLOK Cloud reboot when an update asks for it (CLOUD-602).** The agent says when a new kernel waits for a reboot, and does it when the
  control plane asks. `blokctl cloud hosts ls` shows which hosts wait, and `blokctl cloud hosts reboot <id>` (or `--waiting`, for all of them) reboots
  a team's hosts one at a time, each with its instances moved away first. It needs this version on the host and in the panel.
- `blokctl cloud domains` and its help no longer say that a domain of your own needs the Always-on plan: any plan takes one, and a visit to it
  wakes an app that sleeps (CLOUD-586). A root domain (`example.com`) works with any DNS provider, and the list says when it sends visitors to its
  `www` (CLOUD-587).

### Security

- **An account opened with somebody else's e-mail no longer stays in the hands of who opened it (BLOK-688).** `@blok/auth` noted no difference between an
  e-mail that was typed and one that was proved, so a person could open an account with your address, wait for you to sign in by code, link or
  provider, and still get in with their password. The first proof now closes everything from before it, and for 15 minutes that account takes no new API key,
  passkey or second factor, since an access token from before lives that long.
- **A sign-in through a provider ends in the browser that started it (BLOK-689).** Somebody could send you the end of their own sign-in and leave you in
  their account. `returnTo` also refuses control characters, which a browser drops while it reads an address.
- **A Studio key with only `edit` could pause a workflow or clear what others read** through the metadata routes (BLOK-690).
- The check of a query being written in Studio only prepares it. On SQLite a second statement in the text ran, on a connection that cannot write, and a key
  with only `see` could learn hidden values from its error or keep a processor busy (BLOK-692). Postgres was not affected.

## [3.0.0-beta.44] — 2026-12-27

Studio edits a published app through Git, shows and queries its tables, and drafts a workflow from words; far more of n8n comes over; and the docs site covers every subject.

### Upgrade

- `blokctl upgrade` brings `@blok/webhooks` 3.1.2 and `@blok/notifications` 4.0.2, which close BLOK-616 below. An app that sends to addresses its
  users typed should take them.
- An event published to a realtime channel needs a name of 1 to 128 bytes with no line breaks or control characters (400 `invalid_event`).
- A Studio key without `seeValues` now gets 403 from `GET /__blok/api/logs/count` for `q`, `sum` or a `by` other than `level`, `app`, `replica`,
  `source` and `environment` (BLOK-567).
- The label `instance` of the app's own series is now `host:port`: change a panel or an alert that names one (BLOK-456).
- Rules of `alerts/rules.json` now count every replica of `serve` (BLOK-555): raise a limit that was set for one replica, and write `sum(..)` or `max(..)` where one
  alert for the app is wanted, not one for each `instance`.
- A cron or a `channel` workflow whose only change is one commit no longer has a row in `blok_runs` for each run (BLOK-557), and a run of one that changed
  nothing is in the history once a minute. Count its runs with `/metrics`, or set `BLOK_TRACE_RUNS_PER_SECOND=all` to keep them all.
- `blokctl serve` now sends `Strict-Transport-Security: max-age=31536000`, without `includeSubDomains`. An app that wants every subdomain on https
  too says so in blok.json: `"defaults": { "response": { "headers": { "Strict-Transport-Security": "max-age=31536000; includeSubDomains" } } }` (BLOK-645).

### Added

- **Studio in English and Portuguese (BLOK-634).** It follows the browser's language, English when that is neither, and Settings has the choice. A test
  keeps every text in both. See [Studio](docs/guides/studio.md#the-language).
- **Ask for a workflow in words, in Studio (BLOK-451).** Say what you want ("when an order arrives, tell the team in Slack") and the blocks appear dashed
  over the drawing, already checked. They stay only if you accept them, and you still save. It uses your own AI account (Claude, or any service with OpenAI's
  API, one on your machine included), set in the settings; without a key the button is not there. The model is told names and contracts of nodes, never
  runs, secrets or the values written in the workflow. `blokctl dev` only.
  See [Asking for a workflow in words](docs/guides/studio-api.md#asking-for-a-workflow-in-words).
- **The app's tables in Studio (BLOK-452).** The new Tables area lists the tables of the app with how many rows each has and the workflows that write
  and read it, then its rows: filters, order, a row open in place with its links to other tables, and on a phone. It only reads. The rows ask for a new
  permission, `seeTables`, that no existing key has: `blokctl studio keys add --name Ana --can see,seeTables`. Columns that hold a password or a token
  are hidden from everybody, a search stops after 2 seconds, and each reading is recorded with the columns it was filtered by. See
  [Studio](docs/guides/studio.md) and [the Studio API](docs/guides/studio-api.md).
- **A query is written inside its block (BLOK-586).** A database block picks a query, or starts a new one from a table; what the database refuses is
  said under its line, with the name that was meant; "Test" runs it before it is a file, and it is saved with the workflow. A query that others
  run says so. New routes: `GET /queries`, `POST /queries/check`.
- The start of a route lists the fields of its request, to add, rename and require without writing a schema (BLOK-587).
- A run kept as a test can hold the route to its status and to the fields of its answer you choose (BLOK-590).
- The map of an app with more than 60 workflows is of its folders, each opening in place (BLOK-591).
- **Workflows of a published app are edited in Studio, through Git (BLOK-458, CLOUD-513).** With `"studio": { "git": { "repository": "owner/name" } }` in
  blok.json and a token in the connection `studio-git`, `blokctl studio serve` saves each change as a commit on `blok-studio/<branch>`, and the button
  Publish shows what waits, with its problems and the repository's tests, and opens a pull request or joins it. A protected branch takes only a pull
  request, and nothing is ever forced. New routes `/__blok/api/v1/publish`. A panel gives the repository and a short token with its ticket (`git`), and
  then may give `edit`.
- **The Studio inside a panel holds up better against its own guests.** A security review of `studio serve --tickets` found no way from one project
  into another, and smaller holes, all closed: a new ticket ends the browser's session of somebody else or of an older role, and signing out
  ends the live views (BLOK-568); one person has at most 20 sessions and a project 200 (BLOK-569); a statement stops after 15 s
  (BLOK-570); a giant value or answer is never held in memory (BLOK-598), and what is open and read shares what the container has, 1 GB
  advised (BLOK-599); waking an app follows no redirect (BLOK-571); a database error no longer repeats the driver's words (BLOK-572).
  The copy of a project's repository stays on disk and what is read of it has a limit (BLOK-612), and a draft in code is not read there, since one
  nested deeply enough ended the service (BLOK-621). The panel ends what somebody has open the moment they leave a team, with `POST /revoke` (BLOK-596).
- **Studio, any server: `GET /__blok/api/logs/count` no longer tells what log lines say to a key without `seeValues` (BLOK-567).** `by=email`
  answered the e-mails. Without that permission it counts by `level`, `app`, `replica`, `source` and `environment` alone, and refuses `q` and `sum`.
- **The Studio inside a panel also shows the app's connections, panels and log lines (BLOK-558).** Panels are counted from the runs in the
  project's database, so they work with the app asleep and with no metrics turned on. A release now keeps the text of `blok.json`, `blok.lock` and
  `dashboards/*.json`, so publish the app once more to see its own panels and connections. No value of a connection is opened, and the names in
  `redact` are hidden there too. The panel's part of it is in [Studio](docs/guides/studio.md).
- **Wrong keys and tickets of one visitor no longer lock out others behind the same network (BLOK-556).** Behind Cloudflare the last address of
  `X-Forwarded-For` is shared; Studio now counts by the visitor in front of it, with a wider limit for all who come through one address.
- **Panels and Logs show every replica (BLOK-456).** With `--backend blok` each process of `serve` keeps its own numbers and lines; Studio now asks
  all of them and shows one answer, also from `blokctl studio serve`. A replica that does not answer is named (`missing`), never left out in silence.
  The label `instance` of the app's own series is now `host:port`.
- **Agents of n8n with tools and a memory come over (BLOK-541).** `blokctl import n8n` makes them a step of `@blok/agent`, and each tool a workflow whose
  `input` says what the model fills (`$fromAI`): services, HTTP Request, workflows, code, the calculator, another agent and MCP servers.
- **Vector stores of n8n come over (BLOK-551)**: Supabase, Qdrant, Pinecone, Postgres and the Simple Vector Store, as a step, as an agent's tool and
  behind a chain that answers from documents, with their loaders, splitters, models of vectors and Cohere's reranker. Qdrant needs the catalog's
  connector 0.2.0.
- **An MCP server of n8n comes over (BLOK-561)**, at the same path and with the same token, with a workflow for each of its tools.
- **More steps of n8n come over**: Text Classifier, Sentiment Analysis and Summarization Chain (BLOK-562), OpenAI's images and sound (BLOK-559), and ClickUp,
  Jira, monday.com, YouTube, Reddit, OpenWeatherMap, Facebook Graph API, Perplexity, Apify, Discord by webhook, WhatsApp templates and more of Notion (BLOK-560).
- **Texts, spreadsheets and dates of n8n come over (BLOK-563)**: HTML to Markdown, XML both ways, HTML tables, Excel files written and read, the old
  Spreadsheet File, and Date & Time in both of its versions.
- **A Code step of n8n keeps `this.helpers` (BLOK-564)** for the files it makes and reads and for `httpRequest`.
- **A workflow of n8n that starts with a message on WhatsApp or in Slack comes over (BLOK-565)**: a route that checks who called and answers at once, and the
  work as a run of its own.
- **Files that n8n kept on its disk, and its S3 steps, go to a bucket (BLOK-542)**, with the catalog's `s3/*` Nodes.
- **A question to a whole Slack channel or Telegram group (BLOK-540).** An approver's address may be the channel's id: anybody in it answers, and the trail
  keeps who pressed. It needs the recipes `approvals-slack` or `approvals-telegram` 1.1.0.
- **Guides for what had none (BLOK-649)**: writing a workflow, testing, ready parts and upgrades, connections and secrets, and BLOK Cloud. The
  documentation site has a search, a menu by subject, a dark mode, a layout for phones and links to each section.
- **`http/request@1` takes a connected account as its `auth` (BLOK-611).** The account's token goes as `Authorization: Bearer`, renewed by BLOK, and its
  other fields stay out of the request.
- **163 more operations of services of n8n come over (BLOK-605)**: Outlook, Teams, Excel, Google Analytics, Contacts, Slides and Tasks, Shopify, WooCommerce,
  QuickBooks, MongoDB, Trello, Baserow, Spotify and others, Edit Image, and a post with a picture on LinkedIn.
- **A workflow of n8n that starts with a call of a service comes over (BLOK-609)**: GitHub, Shopify, Calendly, ClickUp, Linear, Typeform, Stripe and HubSpot,
  with the signature checked, and Jotform, Pipedrive, Postmark and Gumroad; Google Calendar and Outlook are listened to.
- **What n8n saw in past runs, two lists side by side, and zips (BLOK-607)**: Remove Duplicates over its past runs, Compare Datasets, Rename Keys and Compression.
- **A photo in the question to a model, Ollama, and answers read as a list come over (BLOK-606)**, and so does a file as the answer to a webhook (BLOK-608).

### Changed

- In the list of runs, what a schedule ran is one row, with how many times it ran and failed (BLOK-589). `GET /runs/schedules` answers them, and
  `startedBy=!cron` leaves them out of `GET /runs`.
- **Alert rules count every replica (BLOK-555).** The replica that evaluates `alerts/rules.json` asks the others for their numbers, so a rule on a sum
  fires when the whole app passes the limit. When one does not answer, the alert and its notification say which, and no alert ends meanwhile.
- **A cron or a channel that makes one commit keeps no run for each tick (BLOK-557).** One of every second stored 86,400 runs a day, with steps,
  spans and leases. Its mark now moves in the same commit as its work, so a crash neither loses a tick nor writes one twice. A tick that changes nothing is
  in the history once a minute, a tick's lease lasts a minute instead of a day, and `blokctl check` warns (`busy-cron`) about a cron under a
  minute that still stores every run. ADR 0059 has the rules.
- **`blokctl new workflow` writes a route that already works (BLOK-625).** It reads the node's contract and fills the step's inputs from the request, the
  trigger's `body` or `query` schema, a status for each error, the connections the node needs and the description. With
  `--node open-meteo/search-place@1` the check used to list 10 problems; now it passes and the route answers. For a built-in node that acts, such as
  `http/request@1` or `db/query@1`, it writes only the errors and says which inputs are left: an address or a query never comes from the caller.
- The first commands say what comes next (BLOK-630): `init` ends with `cd my-app && blokctl dev`, `node add` says when a connection is optional, and
  the help of each command no longer speaks in internal codes.
- `blokctl run nightly` suggests `blokctl run workflows/nightly@1` (BLOK-629).

### Fixed

- **The Studio inside a panel says when an app wrote no release yet (BLOK-637)**, instead of "Nenhum workflow ainda": the ticket is answered with
  `studio_not_published`, and the page asks to publish the app again.
- **An own host of BLOK Cloud no longer restarts every app when the system updates libc6 (CLOUD-588).** systemd starts itself again at that moment, and
  the agent took its silence for apps that had stopped. Now it asks again.
- **An app on a root domain no longer shuts the plain http of its neighbours (BLOK-645).** `blokctl serve` sent `includeSubDomains` by default: one visit
  to an app on `example.com` made that browser refuse http on every other site of the domain for a year. The next visit clears it.
- **A request held for a sleeping app survives a restart of the host's edge (BLOK-623).** The edge that stops no longer hears the agent, so a request it
  still held was cut when the drain ended. It now wakes the app through the edge that took over, and passes the request on.
- In Studio, choosing from a list inside the filters of the runs no longer closes the filters.
- **A first walk through the Studio with two real apps.** Building: blocks are found by their name in Portuguese, the most used come first, and
  "e-mail" finds "email"; the start of a route asks for the app's access rule, without which it could not be saved; the body typed in "Rodar com"
  feeds the next blocks and tries; trying a draft with a mistake shows the mistake; a swapped block takes its new name; a common error gets its own
  status (`invalid_input` 400, `rate_limited` 429) instead of 502. Running: a new workflow shows its runs at once, and a run refused before its first
  step says why. Big apps: Tables opens in half a second instead of three, the map uses the width of the screen, the search says the folder of each
  workflow, and queues with dead jobs come first, with a word when no worker runs here.
- `blokctl studio` takes `--db` and `--workers`, as `blokctl dev` does.
- Starting on SQLite no longer lists `.postgres.sql` migrations as applied: it says how many did nothing there. `blokctl runtime list` no longer takes
  an address in `JAVA_TOOL_OPTIONS` for the version of Java.
- **A file saved with an error says so in Studio (BLOK-588).** `blokctl dev` went on with the version before it and only the terminal said why: now
  there is a notice with the file, the line and the message, gone once the file loads. The same when the server of the app's pages did not start. On the canvas
  a notice opens the code at the wrong line.
- In an app of hundreds of workflows, Studio's map asked for each one of them, and the search waited behind them (BLOK-593): it now reads only the
  ones with a run to draw, and a node's page none.
- In Studio, what the check finds is said in few words under its block, with the whole message one press away (BLOK-592), and the list of data no
  longer covers the field it fills, nor spells out `[REDACTED]` letter by letter (BLOK-594).
- The commands that read a catalog delete the clone they made in the temporary folder, 70 MB each (BLOK-595).
- **Two MCP servers of one app may each have a tool with the same name (BLOK-597).** `blokctl check` refused it, though each server lists only its own.
- **What n8n's Extract from File gives (BLOK-542):** the file's content alone, unless the step keeps the item it came with.
- **`.xml`, `.webmanifest` and `.pdf` files of `public/` are served with their own type (BLOK-651)**, not as a download.
- **A cron that only reads no longer loses its turn when a deploy stops its worker (BLOK-603).** A platform may stop every process of a container at
  once. The tick then ended as `worker_lost`, was logged as a failure and nothing ran it again. It now runs once more, on a fresh worker. A cron
  with effects is a durable run, which was already handed to the next replica.
- **A Python program that hosts the kernel (`blok_pyo3`) no longer aborts as it ends (BLOK-613).** A step past its `timeoutMs` still runs after its
  call answered, and one that came back while Python closed took the process down with exit code 134. The exit now waits for it, as Python does
  for its own threads; Ctrl-C ends the wait.

### Security

- **`webhooks/deliver@1` and `notifications/dispatch@1` send to the address they checked (BLOK-616).** The name was looked up twice, once to refuse the
  server's own network and once to connect, so a name whose answer changed in between could lead inside. Host and certificate are still the name's.
- **A realtime event's name with a line break no longer breaks the SSE streams of its channel (BLOK-614).** It is refused, and one that an older replica
  passes on is shown on one line.
- **`POST /__blok/api/v1/connections/<name>/test` takes only the inputs its connector asks for (BLOK-615).** Others could turn the connector's harmless
  read into another call.
- Waking a database that slept no longer writes "LISTEN lost its connection (attempted to acquire a connection on a closed pool)" (BLOK-604).
- **`blokctl new workflow` wrote over a workflow with the same name (BLOK-624).** It now refuses, whether that one is in JSON, TypeScript or Rust.
- **A new project's `.gitignore` left `.env` out (BLOK-627)**, where the `compose.yaml` of `blokctl deploy init` keeps the database's password. `init`
  now lists `.env`, `node_modules/` and `.blok/mail-outbox/`, and `deploy init --target compose` adds `.env` to a project that lacks it.
- `blokctl doctor --reuse` no longer sends a node that does arithmetic to `data/map@1`, which cannot (BLOK-628).

### Documentation

- [Getting started](docs/getting-started.md) and the README's first node work as written, and CI runs the page (BLOK-626). The guides' workflows pass
  `blokctl doctor --workflows` in their names (BLOK-631), and the queues guide shows how to run a cron now.

## [3.0.0-beta.43] — 2026-12-27

The new Studio, which opens with one command and writes, tries and tests workflows, AI agents as a step, `blokctl eval` for AI answers, and more of n8n brought over.

### Upgrade

- `blokctl check` now fails on a workflow's `<name>.test.json` that `blokctl test` cannot run: one that does not read, names a workflow that does not
  exist, or has cases for a workflow with no `http` trigger. The message says what to write.
- A run stopped while its last step works now ends `cancelled` and undoes its steps. It used to end `completed` if that step finished.
- `blokctl upgrade` also writes in `blok.lock` what the catalog says of each connector's connections, so Studio can ask for their fields and test
  them. Commit the file.
- Studio is at `/__blok/studio`; `/__blok` still leads there, and its files moved from `/__blok/assets` to `/__blok/studio/assets`. Only a proxy
  rule that names the old path needs a change.
- A script that changes a connection through the Studio API of `blokctl dev` now sends the Studio's key (`x-blok-studio-key`). `serve` is as it was.
- `blokctl check` now fails on migrations `dev` and `serve` stop on (two with one number, a name without one, a file with no SQL), and on a node that imports
  from `bun` in an app that runs JavaScript on Node.js. Each says what to change.

### Added

- **One command opens Studio: `blokctl studio` (BLOK-433, BLOK-459).** It starts the app on a free port and opens the browser already signed in, or
  joins the `blokctl dev` that runs in the folder; Ctrl-C stops everything. Studio's pages come inside `blokctl`, so a downloaded one needs neither
  internet nor `--studio-dir`. `npx blokctl@next studio` does it with nothing installed, once the package is on npm. `blokctl dev --open`
  opens it too. See the guide [Studio on your computer](docs/guides/studio.md).
- **Keys for the Studio of a server (BLOK-454).** `blokctl studio keys add --name Ana --can see,operate --expires 90d` makes one, `ls` lists them and
  `rm` cancels one, which stops at the next request on every replica, with the browsers signed in with it. Four permissions: `see`, `seeValues` (the
  data of the runs), `operate` and `edit`; each route of Studio's API asks for its own, and a new route with none is refused to everybody. The
  sign-in page trades the key for a cookie that scripts cannot read (`POST /__blok/api/v1/session`). Only hashes are kept. Every action is recorded
  before it is done, with who did it: `GET /__blok/api/v1/audit`. `serve --studio` no longer needs `BLOK_JWT_SECRET`, and a token with the scope
  `blok:studio` opens what it did. Host migration 38.
- **Studio in a process of its own: `blokctl studio serve` (BLOK-453).** It runs from the app's image on the app's database, so the app has none of
  Studio's routes and does not notice it stop. What is done in it waits in the database for a `serve --workers`, which does it as the person who
  asked, once, even when either process is killed halfway. `--app <url>` wakes an app that sleeps; with no worker the buttons are off and say why.
  It listens on `127.0.0.1` and refuses any other address until a key exists. `serve --studio` works as before and says what replaces it.
  Host migration 40.
- **One Studio for every project of a panel: `blokctl studio serve --tickets <panel>` (BLOK-547).** Made for BLOK Cloud: each project opens at
  `/<project id>/` inside the panel, with a ticket that works once and for a minute, and no key to type. A session reaches one project, may do what the
  panel says and ends when it says, with its live views. Workflows come from the project's last release, no table of the project is
  migrated, and database addresses and journal keys stay in memory and out of the log. `GET /__blok/api/v1` says `ticketsFrom` and
  `who.expiresInMs` there. The app needs this release or a newer one.
- **`blokctl deploy init --studio` writes a Studio that is off or asleep until you want it (BLOK-455).** On KEDA, Cloud Run, Fly and Azure it is a
  second service from the app's image that goes to zero, on `compose` a profile, on `systemd` a unit. The app's own files do not change. Two new
  targets: `compose` (the app and its Postgres on one machine) and `systemd` (a machine of your own, with BLOK's edge for `studio.<domain>`).
- **Studio's API writes, tests and judges connections (BLOK-447).** `GET /__blok/api/v1/connections` says which fields each one needs, what is left
  of its budget and, when a service refused its key, since when and which workflows stopped. The state comes from the engine's own calls and is the
  same on every replica (host migration 35). `POST .../<name>/test` proves a key with the read its connector declares, `PUT` also writes the project's
  file under `blokctl dev`, where the next step uses it with no restart, and `DELETE` names who uses a connection before taking it away. No answer
  holds a value.
- **Studio's API draws more without asking twice (BLOK-489, BLOK-520).** `/map` ties a workflow to the one whose `runs` trigger hears of its failures,
  each workflow has a `shape`, `/api/v1` says the `app`'s name, a wait that ended says when it began and how long it took, and `include=path` says
  which steps are waits.
- **Studio's API brings new things into the project (BLOK-446).** `POST /__blok/api/v1/plans` makes a node, or adds one of the catalog, a connector, a
  recipe or a block, and answers with each file it would change and what `blokctl check` says. `apply` writes them all or none, and `undo` puts them
  back. It runs the terminal's own commands in a copy of the project. `/catalog` and `/languages` say what there is, and how to install a language.
- **A recipe shows its blocks before you add it (BLOK-543).** In Studio each recipe of the catalog is drawn from its own workflows, under a title the
  catalog gives by language. `GET /__blok/api/v1/catalog` answers them as `titles` and `workflows`.
- **Studio's API searches everything and says what needs a look (BLOK-440).** `GET /__blok/api/v1/search` finds workflows, blocks, nodes, runs,
  connections and actions at once. `GET /notices` lists stuck runs, refused connections, dead letters, late schedules, certificates near their end, new
  releases and a newer BLOK, each gone with its problem and read by each person apart.
- **Studio's API has the versions of the project (BLOK-449).** `GET /__blok/api/v1/history` lists the versions of a workflow with who made each, says
  block by block what changed between two, and brings one back as a draft. They come from Git under `blokctl dev`. `serve` writes each published
  project as a release in its database (host migration 36), with nothing secret in it, and `/releases` compares the whole project.
- **A workflow can be paused (BLOK-448).** `PUT /__blok/api/v1/pauses/<workflow>` and its trigger starts nothing, on every replica and after a
  restart, until `DELETE` resumes it: a route answers 503 `workflow_paused`, a cron does not fire, a queue and a stream keep what comes, and open
  runs end. Each pause says who made it, when and why. See [Pausing a workflow](docs/guides/pausing.md).
- **A step can be turned off (BLOK-448).** `"off": true` makes every run go past it. `blokctl check` refuses whatever still reads its output, and the
  run shows it as not run.
- **`POST /__blok/api/v1/check` warns of a tag no run will keep**, as `blokctl check` does.
- **A workflow runs while it is still written: `POST /__blok/api/v1/try` (BLOK-444).** It takes a written request, a test case or a real run's; stops at a
  step; takes a step's output from a person; and starts at a step with what an earlier run returned before it, calling none of those again. Before
  a step that acts outside the app it says which and waits for a yes. No list or metric counts a try as a run.
- **Studio runs the project's tests (BLOK-445).** `POST /__blok/api/v1/tests` runs the cases, the properties, the faults of a workflow or the proofs, with the
  terminal's own results as they come, and stops them when asked. `POST /tests/cases` writes the last request of a route as a case of its test, with
  no secret in the file. In the terminal, `blokctl test --live` and `blokctl prove --live` print each result as a line of JSON, `blokctl prove` has
  `--json`, and `--faults` reads its `--input` from stdin with `-`.
- **Studio's API writes workflows under `blokctl dev` (BLOK-442).** A changed field changes only that field in the file; drafts wait beside it; two
  windows never undo each other; a moved workflow takes its test, its drawing and its callers along. Writing needs the key each start of `dev`
  makes, and a server writes nothing.
- **Studio's API has the queues, streams and schedules of the app (BLOK-439).** `GET /__blok/api/v1/streams` with each group's lag and failure,
  its records, and `POST .../groups/<group>/move`, which says how many records run again before it moves anything; `/schedules` with the next times
  of each cron, one that is late and the last run; `/dead-letters` of every queue. `blokctl stream reset` says those numbers too.
- **The licenses of Studio's libraries (BLOK-524).** Building Studio writes `licenses.txt`, each library in its screens with its license and notice, and a
  release has it as `studio-licenses.txt`. A library under a license we do not accept stops both.
- **How good is an AI step, and did the change help? (BLOK-425)** `blokctl eval <workflow>` asks a workflow the cases of its `<name>.eval.json` (or a CSV),
  scores each answer (the same value, a close text, the right fields, the tools called, or a node or judge of yours), and shows the average, the
  cost and what changed since the last round, which it keeps in `evals/`. It says what a round should cost before it spends, sends nothing
  outside, and fails a build with `--min` and `--max-drop`. `--add-run <run id>` makes a case of a run the app kept. See the guide
  [Is the AI step any good?](docs/guides/evaluating-ai.md) and ADR 0081.
- **A route for what another site posts, such as a SAML answer (BLOK-477).** `"fromAnySite": true` on an `http` trigger takes the write whatever cookies
  the browser sent along, which was refused with 403 `cross_origin_request`, and hides them from the run: `request.cookies` is empty, so nothing can sign
  in by them. `blokctl check` refuses it next to `auth`. See "An answer another site posts" in `docs/guides/auth.md`.
- **Accounts of services that refuse `localhost`, such as Spotify (BLOK-474).** `"callbackHost": "127.0.0.1"`, in the account or in its connector, sends
  the person back to `http://127.0.0.1:<port>` on your machine.
- **Files and keys of n8n's HTTP Request come over too (BLOK-495).** `blokctl import n8n` translates a file downloaded, sent as the body or in a form,
  a key that goes in the address and Custom Auth, with `http/request@1`. A form field given twice is sent twice.
- **More of n8n comes over (BLOK-485).** `blokctl import n8n` now translates loops drawn with arrows, data tables (as tables of the project, with
  their migrations), Postgres and MySQL steps (values written into the SQL become parameters), forms (the page, its questions, files and last page)
  and "send and wait for a response", which becomes `workflows/approvals/ask@1` with the block and the channel's recipe added to the app.
- **One failed item does not stop the others (BLOK-486).** `"catch": { "as": "refused", "items": true }` on a step with `each` tries every item: null in
  place of the output of one that failed, and `${refused}` is the list of errors, each with its `index`. `until` may read the output of the item
  before.
- **An AI agent as a step of a workflow (BLOK-419, ADR 0079).** `blokctl add block @blok/agent --db openai` (or one of eleven other providers). Its step
  `workflows/agents/answer@1` remembers the conversation and uses your workflows as tools, each `free`, `ask` (a person decides first, through `@blok/approvals`) or
  `never`. Guards, a number of turns and a cost stop it, and it says why. A crash repeats no tool that ended. See the guide [An AI agent](docs/guides/agents.md).
- **An `each` that stops (BLOK-419).** `"until": "${look.done} == true"` runs the items one at a time, and none after the one for which it holds.
- **A workflow that runs once for each published version (BLOK-473, ADR 0082).** `"trigger": { "release": {} }` runs under `serve --workers` when the app's files
  changed, once for all the replicas, in the background, with retries and its place in Studio. See the guide [Once per published version](docs/guides/releases.md).
- **A working step hears that its run was stopped (BLOK-463).** `ctx.signal` is an `AbortSignal`, and every other language has its form. A handler that looks ends in under a
  second and returns what it did, which its `undo` gets. One that does not look works as before. See [Stopping a run](docs/guides/stopping-runs.md#a-step-that-stops-early).
- **Tags from a step's output (BLOK-476).** `"tags": { "invoice": "${invoice.id}" }` is kept once the step ended, so a run that still works or waits is found by it.
- **Routes and workers apart let their database sleep (BLOK-491).** With `BLOK_WORKERS_URL` and `BLOK_WORKERS_TOKEN`, `serve` tells its `serve --workers` of new work over HTTP. A job queued
  while the database slept runs at once.
- **A stream source that polls lets its app sleep (BLOK-472).** It returns `nextAt`, and the host counts that time in the wake it asks of the platform (`BLOK_WAKE_URL`). Host migration 37.
- **A workflow without a trigger declares its `input` (BLOK-419),** checked where it is called, and `workflow/describe@1` answers what workflows take.
- **A pull request from an agent's draft (BLOK-481).** `blokctl mcp pr <draft>` commits a proposed draft on top of the main branch of `origin`, pushes it as
  `blok/<draft>` and opens the pull request with the agent's title, description and notes. Your folder and your branch stay as they are.
- **`choose` shows only the items that fit (BLOK-523).** `"only": { "product": "harvest" }` in a connected account's `choose` leaves out the others.

### Fixed

- **On SQLite, a step or a Studio page no longer fails with "database is locked" the moment two things write (BLOK-552).** A transaction that
  read before it wrote (a `ctx.sql` list, the number of a run, deleting runs, recording an undo) was refused at once; now it waits its turn, up to 5 s.
- **`blokctl check` no longer warns about paths that do not exist (BLOK-521).** `no-undo` followed a step's `onError` into the steps after it, though
  the run ends there. A `run/start@1` with `"wait": false` asked the route to map `child_failed`, and one that queues behind a busy key asked for
  `run_key_busy`. A contract's `errorInputs` may now name an input with its value: `{ "run_key_busy": ["onBusy=fail"] }`.
- **A statement through a connection pooler no longer fails after waiting 50 ms for a lock (BLOK-503).** BLOK asked Postgres what each statement returns on a
  connection with a lock wait of 50 ms, set for the session. Behind a pooler in transaction mode (Neon's `-pooler` address, PgBouncer) that setting stayed on the server's
  connection, and any statement of the app that got it next failed with "canceling statement due to lock timeout". The wait is now set for one transaction
  only. A lock timeout is also a passing error, tried again in a durable run, and the counts of runs wait for their turn.
- **`blokctl test --faults` runs the workflows a workflow starts (BLOK-488).** One with `run/start@1` and `wait` stayed `waiting`, and every plan came out
  broken. The runs it starts are now driven, faulted and checked with it.
- **A workflow test with the wrong `"workflow"` says the right one (BLOK-505)**, in `blokctl test` and in `blokctl check`, which said nothing of it.
- **`blokctl dev` stops at once in a container of Kubernetes or Azure (BLOK-492).** It waited 5 s for a load balancer it does not have.
- **`blokctl cloud run --help` names `blokctl connection` too (BLOK-498)**, which the panel already ran.
- **A form's `done` that reads a field the answer does not have keeps the page's own words (BLOK-485),** instead of an empty title. A run that waits
  answers before it has the field.
- **`blokctl run` works in an app with `@blok/approvals` (BLOK-537).** With no `--db` it refused the whole app, because `run/signal@1`, `run/start@1` and
  `run/cancel@1` act on runs kept in a database. The app loads now, and only a step that reaches one of them fails, saying what to do.
- **A server with a `channel` trigger stops at once (BLOK-545).** SIGTERM took it up to 5 seconds longer, with nothing running and the
  channel's lease still held, so another replica waited to take it.
- **Studio's run says what the engine did, proven in every state (BLOK-441).** A step that failed within a millisecond showed as running while its run waited to
  try again, and an undo as fast as that as still going (BLOK-527). A step that starts another workflow showed twice, and as running while that one
  waits (BLOK-528). Of two branches with a step of the same name, both showed as run (BLOK-525); each step now has `at`, its place in the workflow.
- **A block an agent added in a draft can be upgraded (BLOK-450).** `blokctl mcp apply` left behind the copy its next upgrade joins your edits with, so
  every file you had edited became a conflict.
- **A run shows the undo of a step on that step, inside a block too (BLOK-519).** For a step in a decision, a transaction or a parallel, Studio's API
  had it on a loose line with the short name of the step.
- **A stream's group moved back runs its records again (BLOK-496).** After `blokctl stream reset --earliest`, a workflow that writes or sends
  something passed the records by without doing it: each one found its old run, already finished. They are new runs now. Host migration 34.
- **A scheduled workflow may read the time it was due (BLOK-504).** The host hands it `${request.params.scheduledAtMs}` and
  `${request.params.timezone}`, and `blokctl check` refused both.
- **`blokctl stream ls` counts the records in segment files in a group's lag (BLOK-494).** With `BLOK_STREAM_SEGMENTS_DIR`, a group far behind
  looked nearly up to date. `stream reset` also refuses an offset past the end, which would skip records nobody wrote yet.
- **A route whose account nobody connected says so (BLOK-499).** It answered 500 "The server could not complete the request.", like a defect of the
  app. `account_not_connected`, `account_needs_reconnect`, `account_refused` and `account_unavailable` now answer 503 with a sentence for the
  caller, or the status the trigger's `errors` gives them. The account's name and the command that connects it stay in the log. A step's
  `catch` may name these codes.
- **A p95 between 250 ms and 5 s is no longer up to 50% too high (BLOK-526).** Runs were counted in ranges as wide as 1 to 2.5 s, and a percentile is spread
  evenly inside its range: a p95 of 1.5 s read as 2.35 s. `/metrics` has five more bounds (350 and 750 ms, 1.5, 2 and 3.5 s), and so has the table
  `blok_run_durations` (host migration 39, five columns that are parts of the ones there, so a query you have goes on working).
- **A catalog node in TypeScript runs on Node.js (BLOK-529).** Its `import "../lib/client"`, with no extension, failed there with `ERR_MODULE_NOT_FOUND`
  at the first call. The Node.js worker now finds the file as Bun does, and `blokctl node add` turns `runtime.bun` on for a node that imports from `bun`.
- **`blokctl check` reports two migrations with one number (BLOK-538),** and what else in `migrations/` stops `dev` and `serve`.
- **`blokctl dev` keeps the trace of every run while another process writes the same SQLite file (BLOK-533).** Runs lost their number and tags with "trace flush
  failed: ... database is locked". The write now waits its turn, and is tried again when the wait is over.

## [3.0.0-beta.42] — 2026-12-26

Workflows brought from n8n, runs found by what they are about, what AI costs with a limit on it, and a Studio API that searches every node and places each problem.

### Upgrade

- A script that reads `GET /__blok/api/runs`: `ok` is now `null` while a run is open, and a filter BLOK does not know is a 400.
- Host migration 32 builds indexes over the runs you keep, before the first replica of this version answers. Writes to the run tables
  wait for it, so on a database with millions of runs publish it at a quiet hour.

### Added

- **Accounts of services with no refresh token, such as Meta's (BLOK-475).** An account can trade its first token for one that lasts (`exchange`),
  renew a token with itself at half its life (`renew`), and let the person pick a Facebook Page or an organization on a page BLOK shows (`choose`, read
  as `chosen.<path>` in `fields`). `values` gives fields that go with every token. What Meta says of a refusal is told in the error. See "A
  service with no refresh token" in `docs/guides/connected-accounts.md`.
- **One search over every node, for Studio (BLOK-438).** `GET /__blok/api/v1/nodes?q=` finds nodes of the project, of BLOK, of its blocks and of its
  catalog, and says which connections are missing and how to add the ones the project does not have. `/nodes/<id>` answers one with its contract, its
  tests and their last run, its proof and the steps that use it. A contract takes an optional `"title"` and `"icon"`.
- **`blokctl check --json`: each problem with its place (BLOK-443).** A code, whether it is an error or a warning, the workflow, the step, the field,
  the file with its lines, the sentence and what to do. `POST /__blok/api/v1/check` answers the same for a workflow that is still being written,
  and for the workflows that call it, without writing it or building the app again.
- **A run found by what it is about (BLOK-423).** `"tags": { "order": "${request.body.order}" }` in a workflow (JSON, TypeScript and Rust), and
  `GET /__blok/api/v1/runs` finds its runs by tag, state, time, duration, who started them, error code or number, page by page, in a few milliseconds
  among a million. Tags go away with the run, and one that reads a redacted name is never kept. Host migration 32. See the guide
  [Finding a run](docs/guides/finding-runs.md).
- **Many runs at once (BLOK-435).** Under `/__blok/api/v1/runs`: `compare` two runs step by step, `rerun` up to 100 and see how many passed,
  `export` as CSV or NDJSON, and `delete` with a reason, which is recorded. Runs have a number within their workflow.
- **Workflows come over from n8n (BLOK-426).** `blokctl import n8n <file or folder>` turns the file n8n downloads into BLOK workflows: triggers, IF,
  Switch, Merge, loops, waits, expressions, code, HTTP calls and the services that have a connector. A step with no translation stays in place, stops
  the run with `not_translated` and is in the report, with the connections to create. Of the nodes in 1,062 public templates, 76% are translated.
  Thirteen common workflows give the same answers and make the same calls as in n8n. See the guide
  [Bringing workflows from n8n](docs/guides/import-n8n.md).
- **A workflow can start when any run fails (BLOK-418, ADR 0075).** `"trigger": { "runs": { "workflows": ["billing/*"] } }` hears of runs that failed
  for good, got stuck or missed a deadline, whatever started them, with the step, the error and how many like it. A crash loses none, a
  burst becomes one message a minute, and an alert that fails starts no other. See the guide [When a run fails](docs/guides/failed-runs.md). Host migration 30.
- **What AI costs, and a limit on it (BLOK-424, ADR 0077).** BLOK adds up the tokens of every call to a model by run, workflow, model and day, with
  their cost at the prices of blok.json `"ai"`. A monthly limit stops the next call, on every replica, with `budget_exceeded`. `GET /__blok/api/v1/ai/usage`,
  metrics `ai_tokens`, `ai_cost` and `ai_limit_used`, and the node `ai/cost@1`. See the guide [What AI costs](docs/guides/ai-costs.md). Host migration 33.
- **`http/request@1` sends and takes files (BLOK-483).** `"answerAs": "file"` keeps an answer as `{ contentBase64, contentType, size, filename? }`,
  `file` sends one as the body and `form` sends a multipart form with files, up to 10 MB. See the guide
  [Calling an outside service](docs/guides/outside-services.md).
- **`http/request@1` takes a key in the address from its connection (BLOK-484).** `"queryAuth": ["key"]` sends that field of `auth` in the query.
  No run, log, trace or error shows it, not even when the service's answer repeats the address.
- **An approval is answered from a chat (BLOK-420).** `@blok/approvals` 1.1.0 has `workflows/approvals/press@1`, which a connector's route calls when somebody
  presses a button. Slack, Telegram and WhatsApp come with the catalog recipes `approvals-slack`, `approvals-telegram` and `approvals-whatsapp`.
- **An agent without a terminal can build a project (BLOK-427).** `blokctl mcp` is an MCP server on stdin and stdout for Claude Desktop, an IDE
  assistant or your own agent. It finds ready nodes, writes workflows and their tests in a draft, runs `check` and the tests, reads why a run
  failed with a test case that repeats it, and proposes the change. Only a person brings a draft into the project (`blokctl mcp diff`, then
  `blokctl mcp apply`), no tool shows a secret or publishes, and node code is off unless you start it with `--allow-code`. See the guide
  [Building with an AI agent](docs/guides/building-with-agents.md) and ADR 0076.
- **A route serves its own form (BLOK-428).** `"form": { "title": "Talk to us" }` beside a trigger's `body` schema gives the path a page on `GET` that asks
  for that body: texts, numbers, dates, choices and files. It works without JavaScript, on a phone and with a screen reader, in English or
  Portuguese, with your color and logo. Errors come back beside their fields; the route's `auth`, `rateLimit` and `maxBodyBytes` hold; a form sent
  twice counts once; programs that post JSON see no difference. The new node `captcha/verify@1` checks a Turnstile or hCaptcha answer. See the guide
  [Forms](docs/guides/forms.md) and ADR 0080.

### Fixed

- **A run that waits is no failure anymore in the lists and counts (BLOK-422).** `GET /__blok/api/runs` and `/__blok/metrics` counted a run waiting for
  a person or a retry as failed. Each run now has its `status`, and `ok` is `null` while it is open. The average time leaves out what runs waited.
- **`GET /__blok/api/runs` refuses a filter it does not know (BLOK-423)** with 400: `?statu=failed` used to answer every run.
- **A redirect to another host takes no key along (BLOK-493).** `http/request@1` dropped only `authorization` and cookies; now it drops every
  header of its connection, `x-api-key` too. Its error messages no longer hold the query of the address.
- **A workflow can read one item of a list the caller sent (BLOK-467).** `${request.body.items.0.id}` refused every request as missing it.
- **A `runs` trigger hears of an error its route answers with 500 (BLOK-487).** A route that gives a code a status of 500 or more
  (`errors`, `defaults.httpErrors`) had that failure left out when the error itself was of a 4xx kind; and a code it answers with a 404 is an answer.
- **`blokctl add recipe` adds each block with an adapter it has (BLOK-468).** A recipe with `@blok/mail` stopped at "Adapter "sql" is not supported".
- **A terminal deploy lists a connection by the name the app gives it (CLOUD-539).** `blokctl cloud deploy` told the panel the node's own name for a
  connection. It now tells the names in each step's `"connect"` (also on `http/request@1` and the `crypto/*` nodes, in `auth.verify`, a stream's
  source, a room's guard and a `sealed` key). A node no workflow uses asks for nothing.
- **`blokctl ... | head` no longer ends in a panic (BLOK-427).** A command whose reader leaves early just stops writing.

### Changed

- **An idle app lets its Postgres sleep (BLOK-480).** One `serve --workers` with nothing to do stops asking the database after 30 s, so Neon suspends it
  and stops billing. A request wakes everything at once, timers and crons stay on time, and two replicas or more keep asking as before. Work written by
  something else while the database slept (`psql`, `blokctl rerun`) waits for the next request or at most `BLOK_DB_REST` (1 hour; `off` turns
  the rest off). See [ADR 0078](docs/architecture/adr-0078-a-database-that-may-sleep.md).

## [3.0.0-beta.41] — 2026-12-26

Runs that can be stopped, run again, limited in time and answered by a person; accounts BLOK keeps signed in; and a Studio API that shows a run step by step.

### Upgrade

- Run `blokctl check` before you publish: a read inside a value that may be null now stops `check`, `dev` and `serve` (BLOK-466). Put
  `{ "fail": "<code>", "if": "${step.value} == null" }` before it when the value must be there, with the code's status in the trigger's `errors`,
  or give the step an `if` when it may be missing.

### Added

- **A run can be stopped (BLOK-416).** `blokctl cancel <run id> --reason ".."`, the step `run/cancel@1` (by run id or key) and
  `POST /__blok/api/runs/:id/cancel` stop a run and the runs it started, on whichever replica they are. The next step never starts, the finished ones are
  undone (unless `undo` is false), and the run ends in the new status `cancelled`, with who asked and why, counted apart from failures.
  See the guide [Stopping a run](docs/guides/stopping-runs.md). Host migration 26.
- **A run can run again with the same input (BLOK-417).** `POST /__blok/api/runs/:id/rerun`, `POST /__blok/api/runs/rerun` (every run that failed
  with an error) and `blokctl rerun <run id>` make a new run linked to the first, on the workflow of now or the original one. The answer names the
  steps that act again, and a secret the first run no longer keeps is asked for, never sent as `[REDACTED]`. See the guide
  [Running a run again](docs/guides/running-again.md). Host migration 27.
- **A whole run can have a time limit (BLOK-421).** A workflow's `"timeout": "10m"` counts everything since the run was made, and
  `{ "running": "10m" }` leaves its waits out. Past it the run starts no more steps, undoes the finished ones, stops the runs it started and fails with
  `run_timeout` (504 on a route), after a crash too. blok.json `defaults.timeout` sets it for every workflow that says nothing, and `"none"` goes without.
  See the guide [Time limits](docs/guides/time-limits.md). Host migration 31.
- **A workflow can wait for a person (BLOK-420).** The new block `@blok/approvals` is one step, `workflows/approvals/ask@1`: it asks named people to
  approve, to write or to fill a form, by e-mail link or in the app, for as long as you say. It can remind them, and when time runs out it expires, refuses, approves
  or asks somebody else. Only the people named can answer, two clicks are one answer, and the trail exports as CSV. See the guide
  [Asking a person](docs/guides/approvals.md).
- **A `wait` can go on when its time runs out (BLOK-420).** `"onTimeout": "continue"` gives `${<wait>.timedOut}` instead of failing the run with
  `wait_timeout` (JSON and TypeScript workflows), and a wait's `event` and `timeout` can be templates.
- **The Studio API, v1 (BLOK-431, BLOK-434, ADR 0073).** `GET /__blok/api/v1/runs/:id` answers a run on the workflow it executed: every step in
  order with its state (`succeeded`, `failed`, `running`, `waiting`, `interrupted`, `not_run`), times, tries, error, undo and output, or that no
  output was kept. `GET /__blok/api/v1` says the version, what a caller may do and what the app keeps. The guide is `docs/guides/studio-api.md`.
- **`observability.keepValues` (BLOK-434): each step's input, output and error text, for Studio.** `all` (`blokctl dev`), `failures` or `none`
  (`serve`, unless you say otherwise); `BLOK_KEEP_VALUES` wins. They live as long as the run's trace. Secrets are hidden before they are written, by key
  and by value, so a session cookie a step takes as `who` is hidden too, and `BLOK_JOURNAL_KEY` seals them.
- **Each workflow as a drawing, for Studio (BLOK-437).** `GET /__blok/api/v1/workflows/<id>` answers its blocks with the lines that write them, in JSON,
  Rust and TypeScript, under the same paths its runs have. `GET /__blok/api/v1/map` says which workflow hands work to which: calls, `run/start@1`,
  queues, streams and channels, and the ones nobody takes.
- **A run followed step by step, for Studio (BLOK-436).** `GET /__blok/api/v1/live?run=<id>` or `?workflow=<id>` sends each step as it starts and ends
  (server-sent events), from any replica that shares the Postgres, and goes on where it was after a dropped connection. A run nobody follows pays
  nothing you can measure.
- **A BLOK Cloud host keeps its apps' log lines for 7 days (CLOUD-491).** `blokctl agent run` stores what each instance writes on the host, with
  up to a tenth of its disk and never over 10 GB, so a line is found after a deploy, a restart or a sleep. An instance that runs already keeps its
  output where it was until its app's next deploy.
- **The edge counts what it answered for each host (CLOUD-491).** `GET /load` has `hosts` with the requests, the 5xx answers and the time taken,
  and the agent sends them to the control plane by app and minute, for its alerts. Not with `--edge caddy`.
- **Connected accounts: BLOK gets and renews the token (BLOK-414).** `blokctl connection connect gmail --connector gmail` opens Google's sign-in,
  and from then on a node reads `ctx.connections.gmail.accessToken` and never meets an ended one. The host does the sign-in with PKCE, keeps the
  refresh token sealed in the project's database and renews before the end, one replica at a time. A consent somebody withdrew becomes the state
  `reconnect` and an error no run retries. App tokens (`client_credentials`) and Google service accounts (`jwt_bearer`) need no person. Guide:
  `docs/guides/connected-accounts.md`; ADR 0074.
- **Connections in the app's database, with versions (BLOK-415).** blok.json `"connections": { "store": "db" }` keeps them sealed under
  `BLOK_SECRETS_KEY`. `blokctl connection rotate <name> --from <file|->` writes a new version, and every running replica uses it from its next
  step on, without a restart: at once on Postgres, within `cacheSeconds` on SQLite. `connection versions`, `destroy` and `audit` show who wrote each one and
  which run used it, in logs that show an edited or a missing row. `"store": "cloud"` reads them from BLOK Cloud.
- **`blokctl connection rekey` and a written way out of a lost key.** After changing `BLOK_SECRETS_KEY`, it seals everything again under the new
  one. What to do when the key is lost is in `docs/architecture/connection-stores.md`.
- **The Studio's API for connections: `/__blok/api/v1/connections`.** Names, states, versions, who used each one, connect and disconnect. No
  answer holds a value.
- **A workflow test serves its own outside service (BLOK-412).** `<wf>.test.json` takes the `"http"` answers a node's test has, on a loopback port while
  the file runs, with `{{http}}` for its address. `blokctl test --faults` uses them too.

### Changed

- **`blokctl check` refuses a read inside a value that may be null (BLOK-466).** `${d.o.id}`, when a called workflow answers `{"o": null}` or a node's
  contract says `o` is an object or null, passed the check and failed the run with `workflow_ref` on the day the value came null. An `if` that
  proves the value is there makes the read fine, and so does a `fail` before it: past `{ "fail": "gone", "if": "${d.o} == null" }`, `${d.o}` is
  there for every later entry and for the `result`.

### Fixed

- **`blokctl test` runs in an app that uses `run/signal@1`, `run/start@1` or `run/cancel@1` (BLOK-465).** Every node test failed with "not a known node".
- `blokctl add block` no longer says that a block needs `@blok/queue` when it only uses the built-in `queue/enqueue@1`.
- **A queue job delivered again while its run was undoing no longer runs its steps again (BLOK-416).** It goes on with the undo.
- **A revoked token closes the connections it holds open (BLOK-470).** After `jwt/revoke@1` (a sign-out, a new password) an open page went on
  receiving its channels. Its WebSocket now closes with code 1008 `session_revoked` and its SSE stream ends, on every replica; a `live` route
  sends nothing more, and a request with `frames` is cut at its next message.
- **`blokctl cloud deploy` tells the panel which connections and accounts the app declares (BLOK-471).** The panel listed them only for an app it
  builds from GitHub, so a folder deployed from the terminal showed nothing to fill in. A database a step names with `"connect": { "db": ".." }` and
  nobody filled in now gets the app's managed database there too.
- **`blokctl add block` no longer leaves half a block in a project with access rules (BLOK-411).** A block's route that names no access rule stops
  the app from loading, and the files were already written. `add block`, `add block --with` and `add recipe` now read the routes first: they stop with
  `access_rule_needed` and write nothing, or take `--access <rule>` and name that rule on each one. `blokctl upgrade` keeps it.
- **A replica that is being removed no longer loses requests (BLOK-464).** `serve` closed its port at the instant of `SIGTERM`, while the
  load balancer goes on sending it requests for some seconds. In Kubernetes and Azure Container Apps the port now stays open for 5 s more,
  with `/ready` at 503 and no new job, cron or run taken; then it closes and the requests in flight end as before. `BLOK_STOP_DELAY_SECONDS`
  sets another time (0: none), also on other platforms. Ctrl-C, or a second signal, does not wait.
- **`blokctl test` runs in an app that uses `run/signal@1`, `run/start@1` or `run/cancel@1` (BLOK-465).** Every node test failed with "not a known node".
- `blokctl add block` no longer says that a block needs `@blok/queue` when it only uses the built-in `queue/enqueue@1`.
- **A queue job delivered again while its run was undoing no longer runs its steps again (BLOK-416).** It goes on with the undo.
- **Two `transaction` blocks side by side in a `parallel` both commit (BLOK-461).** They shared one mark in the journal, so the run never finished:
  `run_retrying` again and again on Postgres, an error on SQLite. Two `conditions` side by side with unnamed waits shared a wait the
  same way. Runs that are open during the upgrade keep the keys they already wrote.
- **`/__blok/health` says the BLOK version that runs**, not `3.0.0` (BLOK-433).

## [3.0.0-beta.40] — 2026-12-26

Every handler language writes logs and metrics that carry their run, a misspelled key in a workflow is refused, and replicas on Neon hear each other.

### Upgrade

- A workflow with a key BLOK does not know no longer loads. Run `blokctl check` before you publish: it names each one and the key it was
  likely meant to be. Such a key never did anything, so removing it changes nothing, and correcting it turns the rule on.
- If you open Studio or realtime of `blokctl dev` under another name (a tunnel, a name in `/etc/hosts`, a container's name), start it with
  `BLOK_DEV_ALLOWED_HOSTS=name,other-name`.

### Security

- **`blokctl dev` no longer answers other sites on `/__blok` (BLOK-432).** Dev has no sign-in, so any page open in the browser could signal,
  resume or abandon runs on the machine, and read them through a name of its own that resolves to 127.0.0.1. `/__blok` now takes only
  `localhost`, `*.localhost` and IP addresses as its `Host`, and only this machine's pages as the `Origin`; anything else gets `403`
  (`forbidden_host`, `cross_origin_request`). The app's own routes and `serve` do not change.

### Added

- **Percentiles that count every run (BLOK-406).** The project database counts each run by how long it took, in the new table
  `blok_run_durations` (host migration 25): a row per workflow and ten minutes, the buckets of `blok_workflow_duration_ms`, kept 8 days.
  Above the trace budget the rows of `blok_trace_runs` are mostly slow and failed runs, so a p95 taken from them was too high.
  The query is in the observability guide.
- **`ctx.log` in every handler language (BLOK-407).** `ctx.log.info("paid", { cents: 990 })` writes a JSON line with the run, the step, the
  workflow, the attempt and the trace filled by the host, and the fields named in `redact` hidden. In JavaScript, Python, Ruby, PHP and Dart
  what a handler prints is such a line too. Each language's form is in the observability guide.
- **`ctx.metrics` in every handler language (BLOK-408).** `count`, `gauge` and `time` feed metrics of the app, on `/metrics` and in the `blok`
  backend. Past 2,000 label sets a metric's new ones are summed under `__other__`.
- **`blokctl upgrade --db <postgres server>` (BLOK-402).** The check at the end describes `queries/*.sql` there, as `blokctl check --db` does. At
  the root of a project of services, `check --db` now reaches every service too.

### Changed

- **`console.log` of an object prints the object.** A JavaScript handler's `console.log({ a: 1 })` used to write `[object Object]`. Under `serve` a
  line printed during a request is now JSON on stderr, with its text in `msg`; a log filter on the bare text must look there.
- **A JSON object a handler prints is read by the host (BLOK-407).** The host writes where the line comes from, so a printed `runId`, `workflow`,
  `step`, `env` or `host` comes out as `field.runId`, `field.workflow` and so on: look for the run in `run_id`. A value under a key that ends in
  a name of `redact` is hidden there too (`"redact": ["sealed"]` hides `ledger_unsealed`): put such a name in a value instead.
- **A misspelled key in a workflow is refused (BLOK-413).** `ratelimit` for `rateLimit`, `retires` or `onErorr` used to load as if they were
  not there, so a route went out with no limit and `blokctl check` said nothing. Now `check`, `dev` and `serve` stop with
  `unknown_workflow_key`, where the key is and the name it was likely meant to have. JSON, TypeScript and Rust workflows alike; runs already
  stored go on.
- **`blokctl cloud deploy` refuses an app on a newer BLOK than the image it would run on (BLOK-400).** Before anything is sent, it names both
  versions and says to update `blokctl`. Such an app used to build and then not start.
- **The counts of runs left out of the history reach the database 5 s after the runs (BLOK-406).** They used to wait for a later run.

### Fixed

- **Replicas hear each other on Neon (BLOK-409).** Through a pooler in transaction mode, `LISTEN` answers without an error and hears nothing: with
  two replicas, a realtime event stayed on the one that sent it, `ctx.kv` read values up to 5 s old and queued jobs waited for the next poll.
  `serve` now opens its `LISTEN` connections (up to three a replica) at Neon's direct address, the same name without `-pooler`, and
  everything else keeps the pooler. For another pooler set `BLOK_DB_LISTEN_URL`; `serve` checks at boot, and warns when nothing is heard.
- **`blokctl upgrade` and `blokctl check` no longer empty `.blok/queries.json` and `.blok/queries.d.ts` (BLOK-402).** On an app whose tables exist
  only on Postgres, a check without `--db` described the few queries SQLite could run and wrote both files again with only those, and still said
  OK. When queries already typed would be lost, the files now stay as they are and the check says so.
- **`blokctl cloud deploy` ends when the deploy is staged (BLOK-460).** With automatic promotion off it kept waiting after `deploy staged`,
  up to 25 minutes, and then failed. It now ends well, says the version is not live and where to promote it.

## [3.0.0-beta.39] — 2026-12-26

A deploy from the terminal can go to a team, and `blokctl check` stops asking apps to fix our own blocks.

### Added

- **`blokctl cloud deploy --team <name or id>` (CLOUD-459).** A new project goes to that team instead of your personal one, and a project of the
  same name in another team is left alone. A panel that does not know the option yet stops the deploy before anything is uploaded.
- **`serve` logs who was refused for not coming through the edge (BLOK-399).** With `BLOK_ORIGIN_SECRET` set, each `403 forbidden_origin`
  writes a line with the method, the path without its query, the user agent and the address, up to 10 a minute; the next line counts the rest.

### Fixed

- **`blokctl check` no longer warns about the errors of our own blocks (BLOK-398).** An app with `@blok/mail` 1.5.0 (`maybe_sent`), `@blok/auth`
  with `oidc` or `@blok/audit` with `ship` got `Standard:` warnings on codes it cannot rename, and failed under `"standard": "strict"`. The
  codes a block's node was released with are accepted; one the app adds to it is still checked.
- **`maybe_sent` is a common error code (BLOK-398, ADR 0045):** sent, but nobody can confirm it. `check` warns when a node lists it in
  `"retryable"`, since a retry could send twice.

## [3.0.0-beta.38] — 2026-12-26

A mail and a handler say why they failed, an app that watches its own alerts loses no requests, and a queue costs Postgres far less.

### Upgrade

- An app with `@blok/mail` gets `mail/send-template@2` beside `@1`, and the block's own `mail/send` workflow moves to it. A workflow of
  yours that calls `@1` keeps working; move it to `@2`, and give the new errors a status in its trigger's `errors`, for the retries.

### Added

- **`blokctl cloud hosts add --no-ssh` (CLOUD-438).** It sends no SSH key and prints one command to paste on the machine, whose SSH then need not
  be open to the control plane.
- **`mail/send-template@2` says why a mail failed and is tried again when that is safe (BLOK-388).** `@blok/mail` 1.5.0. A server that is down or
  says "not now" fails with the retryable `upstream_unavailable` (over SMTP too, while the body has not gone out), a refused login with
  `unauthorized`, a refused mail with `provider_rejected`, and a connection lost after the body with `maybe_sent`, never tried again.
- **`blokctl cloud deploy` takes the base images from the panel's copies (BLOK-390).** The Dockerfile it uploads names the copies that BLOK
  Cloud's registry holds of `debian:trixie-slim`, `oven/bun:1` and the language images, so a deploy no longer depends on Docker Hub being up.
  The Dockerfile in your folder stays as it is, and a panel without copies builds as before.

### Changed

- **A step that only asks an outside service (`http.read`, `network.read`) before a route's one commit no longer makes the route durable
  (BLOK-393).** It did so for every call, even when an `if` skipped the step. A call that fails for a passing reason before its commit
  still goes on as a durable run. Queue jobs, crons and routes with `idempotency` stay durable.
- **A job wakes only the workers of its own queue (BLOK-392).** Every job woke the loop of every queue on every replica, and the replica that
  queued it twice, each time with a claim in Postgres. With 6 queues on 2 replicas, 300 jobs cost 4,500 to 4,650 claims (242 to 244 ms of
  Postgres) before and 500 to 510 (65 to 74 ms) now. A replica of an older BLOK beside a new one still wakes everything.

### Fixed

- **`${error.details}` holds what a handler put in `err.details` (BLOK-394, BLOK-395).** In every handler language. It was lost on the way from the
  worker, so `onError`, `catch` and `errorBody` read null from every node but `http/request@1`. A route's default answer does not show it.
- **A handler's worker is no longer killed with requests in flight in an app that evaluates its own alerts (BLOK-391).** Since
  `blokctl obs add alerting --backend blok`, a request now and then failed with `worker_lost` (503) on Linux: a worker died with the
  runtime thread it was started on. Workers now start on a thread that lives as long as the process.
- **An app whose blok.json `mcp.enabled` is `"${env.NAME}"` starts again (BLOK-396).** Since beta.36 `serve` and `dev` stopped with
  `invalid_mcp_trigger`, whatever the variable held, while `blokctl check` passed.

## [3.0.0-beta.37] — 2026-12-25

A queue job may wait, a small app keeps far less history, and an app hears of the requests BLOK refused for it.

### Upgrade

- The history of plain runs that succeeded is kept 7 days, not 30: an app that wants it as long as its runs sets
  `"retention": { "age": "30d", "traces": "off" }` in blok.json.

### Changed

- **A route that calls a workflow which only reads keeps no journal for its one commit (BLOK-383).** The called workflow, and the ones it
  calls, count as a step that reads (ADR 0059); until now any call made the whole run durable, about 9 KB of journal each time.
- **The run history kept for Studio takes less disk (BLOK-384).** One workflow keeps the history of at most 10 plain runs a second (a twentieth
  of `BLOK_TRACE_RUNS_PER_SECOND` when that is more), so a polled route does not fill the disk, and the history of plain runs that
  succeeded goes after 7 days instead of 30. A `"retention": { "traces": .. }` of the app wins, `"off"` included.

### Added

- **`"refused": { "run": .. }` on an `http` trigger hands a request BLOK refused to a workflow (BLOK-386).** It gets the answer's status, code and
  body, and the body as it was sent, for an app that keeps every request; the caller's answer stays the same.
- **`http/request@1` may refuse redirects and cap the answer (BLOK-385).** `"redirect": "error"` fails with `http_refused` instead of
  following one, and an answer over `"maxBytes"` fails with `http_too_large`: for a step that fetches an address somebody else gave.

### Fixed

- **A queue job whose run waits is no failure (BLOK-382).** In a queue with `"deadLetter": true`, a job that reached a `wait` or a
  `run/start@1` with `"wait": true` went to the dead letters at once, while its run went on and completed. It now ends when its run does, and
  is a dead letter only if that run fails for good; `blokctl queue ls` counts it as running meanwhile. Without dead letters it was logged as failed.
- **`blokctl node add` brings the shared modules a node declares (BLOK-387).** `anthropic/message@2` came without `anthropic/lib@1`, so it did
  not load. The modules in its contract's `uses`, and the ones those use, come with it; a pack without one refuses the node. A second node
  of the same connector no longer stops at the helpers the first one brought, and `blokctl node remove` leaves them while another uses them.
- **A path with an encoded slash reaches its route on BLOK Cloud (CLOUD-422).** Azure turns `/files/a%2Fb` into `/files/a/b`, so a route with
  a parameter there answered 404. An app behind an edge (`BLOK_ORIGIN_SECRET`) now takes the path as the caller wrote it from the edge's
  `x-blok-path` header, only in a request with the edge's secret and only when the two differ in nothing but such slashes.

## [3.0.0-beta.36] — 2026-12-25

The example apps' gaps: a step's failure can be data, an app can have a second MCP server, and `check` finds more before a call fails.

### Added

- **A step's failure as data (BLOK-378).** `"catch": { "as": "refused", "codes": ["provider_rejected"] }` takes the step's final failure,
  after its retries and its `onError`, and the run goes on: `${refused.code}` and the rest read under `"if": "${refused} != null"`, and the
  step's own output under `"${refused} == null"`. A refused send no longer goes to a queue's dead letters.
- **A step's `retries` may ask for more (BLOK-377).** It takes the place of its node's contract `retries` and of the queue's or stream's
  `maxAttempts`; until now it only lowered them.
- **A node that hears a Socket.IO client leave (BLOK-373).** `"disconnect": "inbox/leave@1"` in a namespace of blok.json `realtime.socketio`
  is called with `{ namespace, session, others }` however the client left, the death of its server included; `others` counts the
  connections of the same session still open. It adds the host tables `blok_sockets` and `blok_socket_hosts` (host migration 24).
- **More than one MCP server in an app (BLOK-381).** blok.json `"mcp": { "servers": { "admin": { "path": "/admin/mcp", "auth": {..} } } }`
  adds a server with a path, an `auth` and tools of its own, and `"server": "admin"` in an `mcp` trigger puts the tool on it. `/mcp` listed every
  tool to every caller, an operator's too. A tool that names a server blok.json does not have stops the app from loading.
- **`http/request@1` trusts a company's own certificate authority (BLOK-380).** Name its PEM file in `NODE_EXTRA_CA_CERTS` or
  `SSL_CERT_FILE`, as for a Bun or Node.js handler; it adds to the built-in ones, and the keys of `BLOK_JWT_JWKS_URL` are read with it too.
  `http_unreachable` now says why, and that the certificate is not trusted when that is the cause.
- **A realtime message may have up to 256 KiB (BLOK-374)**, up from 7 KiB, in `realtime/publish@1` and `ctx.kv.publish`. One too big for a
  Postgres `NOTIFY` waits a minute in the database, where each replica reads it, in the order it was sent.
- **`errorBody` reads `${details}` (BLOK-375)**, the error's own data.

### Fixed

- **A refused query string says which parameter is wrong (BLOK-367).** Its 400 `invalid_request` carries `fields`, as a refused body's
  answer does, so `${fields}` and `${problems}` of an `errorBody` are no longer empty for it.
- **A path no route has answers in the shape of its prefix (BLOK-375).** blok.json `defaults.errorBody` covered the 404 of a route, and an
  unknown path under the same prefix had BLOK's own body or none. A page the app has for its 404 stays.
- **`blokctl dev --workers` on Postgres starts a queued job at once (BLOK-368).** A job queued in a transaction, or by another process,
  waited for the next poll, up to a second.
- **`blokctl check` and `deploy init` write nothing outside the project (BLOK-369).** A generated file or folder that is a link out of the
  project (`Dockerfile`, `.blok/node.d.ts`) is refused with `link_outside_project`, and a migration can no longer `ATTACH` another file
  while `check` describes the queries. A link to another place in the project works as before.
- **An `onError` never fails over what its error lacks (BLOK-379).** `${error.details.status}` of an error with no details stopped it with
  `workflow_ref`, and the failure was not recorded. As an input it is now left out, and inside a text it is empty.
- **`blokctl check` reads the keys of an object written in a step (BLOK-376).** One its node's contract does not take there, or a required
  one that is missing, is an error at any depth; it failed each call with `invalid_input`.
- **`blokctl check` refuses a field `${auth}` does not have (BLOK-372)**, such as `${auth.rateLimit.key}`. The caller has `subject`, `tenantId`,
  `roles`, `scopes` and `claims`; one of the last that a caller lacks is left out at run time.
- **A queue job's tries are apart (BLOK-377).** One whose service was down was tried three times in 27 ms. Each try now waits as a durable
  run's does (2, 4, 8 ... seconds, up to 5 minutes), and a job's own `maxAttempts` (`queue/enqueue@1`) counts for its run too.
  A queue of one job at a time without `deadLetter` still keeps its order: the jobs behind wait for that try.
- **An `onError` in a workflow another one runs waits for the last retry**, as one of the outer workflow does; it ran on every try.

### Security

- **An app's code no longer reads the server's own secrets (BLOK-370).** Handlers never had `DATABASE_URL`, `BLOK_JWT_SECRET` and the
  other server secrets in their environment, but on Linux they could read them from the `blokctl serve` process, which has the same
  user. `serve` now closes its environment and memory to them. The SSR server starts without those variables too.

### Upgrade

- An SSR bundle or a handler that read one of the server's secrets from the environment or from `/proc` finds nothing: pass what the
  page needs as a prop, and give a node its secret with a connection.
- `blokctl serve` leaves no core dump, and a debugger needs root to attach to it. `blokctl dev` is unchanged.
- `blokctl check` may refuse a workflow it accepted: an unknown or missing key in an object written in a step, or an unknown field of
  `${auth}`. Each failed when the step ran.
- During a rolling deploy from an older release, a replica of the older one does not deliver a realtime message over 7 KiB.
- A step whose `"retries"` is above its node's contract or its queue's `maxAttempts` is now retried that many times.

## [3.0.0-beta.35] — 2026-12-25

An agent signs in to an app's MCP server by itself, and error answers carry what the clients of another server's API expect.

### Added

- **`blokctl cloud deploy` says a database is missing before it creates or uploads anything (BLOK-359).** It fails with
  `database_required` and lists the databases you can use, each with its flag: `--database managed|neon|supabase|prisma|external`
  (`external` reads `BLOK_CLOUD_DATABASE_URL`, `--database-account <id>` picks among several accounts). `blokctl cloud databases
  [--region <id>] [--json]` lists them any time. An app that has a database deploys as before.
- **`errorBody` can say when an error was, which path was asked for and each problem of a body as a list (BLOK-364).** Its templates
  also read `${timestamp}` (ISO 8601), `${path}` (as it was asked for, with its query) and `${problems}` (the texts of `${fields}`), for
  an app that keeps the API of a server whose clients require them.
- **A Socket.IO client may sign in with a token in its `query`, checked with a secret (BLOK-365).** `realtime.socketio` namespaces take
  `"query": ["token"]`, which gives the `connect` node those parameters as `query`, and `"connect": { "node", "connect" }`, which binds the
  node's connections as `auth.verify` does.
- **`auth.verify` may read a scheme that is not Bearer (BLOK-366).** `"header": "authorization"` gives the node the whole header, for a
  client that writes `Authorization: ApiKey <key>`; `blokctl check` refused it.
- **A route can require a body (BLOK-360).** `"requireBody": true` on an `http` trigger answers 422 `invalid_request` to a request
  with no body or whose body is `null`. Both are otherwise read as `{}`, which a `body` schema with no `required` field takes.
  `errorBody.codes` can give the case, `body_required`, a status and a body of its own.
- **`blokctl check` names the SQL functions Postgres plans on every call (BLOK-358).** A `LANGUAGE sql` function that Postgres
  before 18 cannot inline is planned again each time a query calls it. The list says why for each, and the
  [database guide](docs/guides/database.md#functions-in-postgres) what to write instead. It never fails the check.
- **An error answer may carry headers (BLOK-362).** `errorBody`, on a route or in blok.json `defaults`, takes `"headers"` for every
  error and for one of its `codes`, with the templates of `body`: `"codes": { "oidc_off": { "headers": { "x-should-retry": "false" } } }`.
- **An MCP server that agents connect to by themselves (BLOK-363).** blok.json `"mcp"` says who may talk to `/mcp` (`auth`, checked on every
  message and lent to the tools that name none) and where a client learns to sign in (`resourceMetadata`). A refused caller then gets HTTP 401
  with `WWW-Authenticate: Bearer resource_metadata="..."`, or 403 when a scope is missing, which starts the OAuth sign-in of clients such as
  Claude Code. It also holds the server's `name`, `title`, `version` and `instructions`, and `enabled`, which may read `${env.NAME}`.
  ([guide](docs/guides/mcp.md))
- A tool (`trigger.mcp`) takes `title`, `annotations` and a `body` schema for its arguments, and answers a plain text, or a refusal in its own
  words, with `"$http": { "rawText": "..", "status": 404 }` (BLOK-363).

### Changed

- `POST /mcp` answers 404 in an app without a tool; `"mcp": { "enabled": true }` in blok.json serves it anyway. `initialize` agrees on the
  protocol version the client asks for (2025-03-26, 2025-06-18 or 2025-11-25) instead of always answering the first (BLOK-363).
- A workflow with an `http` trigger that declares a `body` checks a tool call's arguments against it too, and a tool whose `response` or
  `$http` gives a status of 400 or more answers `isError: true` (BLOK-363).

### Fixed

- **A path may end in a wildcard (BLOK-361).** `/packets/*name` stopped `dev` and `serve` with a panic, and `check` did not know
  `${request.params.name}`. It now takes the rest of the address, slashes included. A path the router cannot hold, such as
  `/x/*name` beside `/x/:id`, is an error that names both routes, in `check` and at boot.
- **`/ready` names the deploy that answered (BLOK-357).** With `BLOK_DEPLOY_ID` set, `x-blok-deploy` was on every response but
  the ones `serve` gives around the app, `/ready` and `/__blok/freeze`.

### Upgrade

- `blokctl check` now refuses two workflows whose routes the router cannot hold together: the same method on `/x` and `/x/`, or a
  wildcard beside a parameter in the same place. Such an app already failed when it started.
- `POST /mcp` answers 404 in an app with no tool. Set `"mcp": { "enabled": true }` in blok.json to keep it answering.
- A workflow with both an `http` and an `mcp` trigger checks a tool call's arguments against the `body` schema of its `http` trigger.

## [3.0.0-beta.34] — 2026-12-25

A route sends its answer while a node still writes it, and a shared request limit keeps up with a busy caller.

### Added

- **A route sends its answer while a node still writes it (BLOK-350).** The node's contract declares `writes` and its handler calls
  `await ctx.write?.({ text })` (Python `ctx["write"]`), its step says what goes out (`"stream": { "data": "${chunk.text}" }`), and
  the trigger's `"stream": { "as": "sse" }` sends it, as `text/event-stream` or NDJSON. A caller that leaves stops the step. The built-in
  `answer/write@1` sends one piece by itself, and a node's test checks `"expect": { "written": [..] }`
  ([guide](docs/guides/streamed-answers.md), [ADR 0071](docs/architecture/adr-0071-streamed-answers.md)).
- **A live route's channel may come from its access rule (BLOK-349).** `"live": { "on": ["env:${access.id}"] }` reads what the
  rule named in `auth.access` returned, and so may `live.cursor`. The rule's node runs once more before the route listens, so
  nothing that changes meanwhile is missed.
- **`"ip": true` on a Socket.IO namespace** gives its `connect` node the caller's address, for keys that work from some addresses only, as in
  `auth.verify` (BLOK-354).

### Changed

- `blokctl dev --workers` runs an edited queue, cron, stream or channel workflow at once; it kept the old version until a restart. A
  job in progress finishes on the version it started with (BLOK-348).
- `blokctl check` warns (`money-guard`) about a number a form may leave empty on every route that requires an `Idempotency-Key`, not
  only where a node declares `payment` or `money`: a refund may be queued, or sent by a node with effect `http`. It also warns when the
  number is required but may be null, and no longer when it has a `default` (BLOK-347).
- The OpenAPI document shows a route's `accept` as its body's content type, and its 415 answer (BLOK-347).
- **`blokctl check` names a `pattern` the host cannot use (BLOK-355).** One that does not compile (a look-ahead like `^(?!no)`, a
  backreference, a mistake) lets every value pass, and nothing said so. The warning, like the one for keywords the host does not check,
  now also covers the workflows: a route's `body` and `query` and a step's `output`.

### Fixed

- A workflow called as a step takes null for what each of its reads tests first (`"if": "${request.body.key} != null"`): `blokctl check`
  refused a caller whose value may be null, though the run took it (BLOK-346).
- `blokctl check` no longer asks a trigger for a status for the errors of a step whose `onError` always ends in a `fail`, in a
  workflow called as a step too: only that `fail`'s code reaches the caller (BLOK-351).
- `blokctl doctor --reuse` counts a node that `blokctl node add` brought as ready-made; it asked the app why the catalog's own node
  existed (BLOK-352).
- `blokctl check` no longer warns that a route which answers in pieces holds its request open, and names a `stream` as a way out for the
  ones that do (BLOK-350).
- **A shared request limit no longer makes a caller's requests wait in line for the disk (BLOK-353).** With `"shared": true` in
  `rateLimits` or in a trigger's `rateLimit`, 32 clients of one key got about 2,800 requests per second, and 390 on a disk 2 ms slower. What
  arrives during a count is now counted together by the next one, without waiting for the disk: 22,700 and 23,600 on a route with one
  query. The limit stays exact over all replicas (ADR 0070, addendum).
- `blokctl test --properties` no longer lists nodes that only read an outside service (`http.read`, `network.read`) as changing state
  without a property (BLOK-356).

### Upgrade

- With `"verify": "strict"`, a route that requires an `Idempotency-Key` and has an optional or nullable number in its body needs
  `"accept": "application/json"`, or the number in `required` and not null, or `money-guard` in `verifyAllow`.

## [3.0.0-beta.33] — 2026-12-25

One request limit covers many routes, a money route can refuse a form whose amount came empty, and a node can read the query string as it was written.

### Added

- **`payment/refund@2`, a family interface that never guesses the amount (BLOK-341).** A call gives `amountCents` or `full: true`;
  with neither, or both, it is refused. `blokctl check` also asks a node to take every field its interface lets a caller choose
  between. `payment/refund@1` stays as it was.
- **`${request.rawQuery}`, the query string as it was written (BLOK-343)**: its order, encoding and repeated names, for a provider that
  signs the address it calls (Twilio). It enters a run only when the workflow reads it, and logs and Studio show it redacted.
- **One request limit for many routes (BLOK-342, ADR 0070).** blok.json `"rateLimits": { "api": { "paths": ["/api/*"], "limit": 750,
  "refill": 250, "per": "10s", "headers": "x-ratelimit", "shared": true } }` gives a caller one allowance over every route under its
  paths, and each counted answer says `x-ratelimit-limit`, `-remaining` and `-reset`. Unknown paths and wrong keys count too. An
  `auth.verify` node may answer `"rateLimit": { "key"?, "name"? }`: keys that share an allowance, or another limit
  ([guide](docs/guides/request-limits.md)).
- `errorBody` takes a `contentType` (whole, or for one code) and reads `${limit}`, `${remaining}` and `${reset}` (BLOK-342).
- **`"accept": "application/json"` on an `http` trigger (BLOK-345)** refuses a body of any other type, a form included, with 415
  `unsupported_media_type`, and checks a page's JSON as it came too. In a form an empty number counts as not sent, which on a refund
  could mean "all of it". `accept` was read and did nothing before.
- `limit/check@1` takes `refill`: `limit` calls at once, and that many back every `windowMs`, together (BLOK-342).

### Changed

- `blokctl check` warns (`money-guard`) about a money route whose body has an optional number and that still takes forms (BLOK-345).

### Fixed

- `blokctl check` no longer says a route waits on an AI node that calls nothing: one of the `llm`, `openai`, ... families whose contract
  has no connection and only effects on the app's own data (BLOK-344).

### Upgrade

- A trigger that already had an `accept` now refuses a body of another type with 415. Remove it from a route that takes forms.
- With `"verify": "strict"`, a money route with an optional number in its body needs `"accept": "application/json"`, or the number in
  `required`, or `money-guard` in `verifyAllow`.

## [3.0.0-beta.32] — 2026-12-24

A JSON body is checked as it came, a process takes only the runs it can open, the app's own log lines can be counted and added up, and a deploy
that stops says why.

### Added

- **Log lines counted and added up (BLOK-329).** `GET /__blok/api/logs/count?level=error&by=app&step=3600` answers errors per hour and app
  from the app's own log store, with no other database: by any field or label, over time or in total, and `sum=durationMs` adds up a
  number. A dashboard panel draws it with `"options": { "source": "logs", "by": "app", "every": "1h" }`. Lines by hour and level over 5
  million lines take 30 ms on 4 cores, also on the days already stored.
- **`"ip": true` in `auth.verify`** gives the node the caller's address beside the credential, for keys that work from some addresses
  only (BLOK-335).
- `${request.path}` is the path the request asked for, for a route with `aliases` or a `*` (BLOK-337).
- A cookie's `maxAge` takes a template, `"${org.sessionSeconds}"` (BLOK-336), and a `flash` value may be an object or a list
  (BLOK-338).
- A `fail` with a `"field"` names it in the JSON answer too, `"fields": { "email": "Taken." }`, as a refused body does (BLOK-334).

### Changed

- **A JSON body is checked as it came (BLOK-332).** The `"body"` schema of a route read every body as a form: `{"amount": ""}` passed
  as if the amount had not been sent, and `"100"`, `"0x64"` or `[100]` for an integer passed too. In a refund, where no amount
  means all of it, an empty one gave the whole sale back. Now only a form is read that way (a form post, an Inertia visit,
  a Precognition check), and JSON with such a value answers 422 `invalid_request`.

### Fixed

- `doctor --workflows` no longer asks for an alias between two routes whose path parameters differ, which an alias cannot serve
  (BLOK-339).
- **A trace write that failed is reported once.** When two in a row failed, Studio's list of runs still answered with the first error
  after the database was back (BLOK-333).
- **Two tests no longer fail because the machine was slow.** The fair queue's backlog test counts the rows a claim reads (593 of
  200,000 waiting) instead of its milliseconds (BLOK-325), and the test of apps that sleep takes a wake again when the machine itself
  paused during it, with the same limit of 1 s (BLOK-277). The test of `ctx.kv` writes made at once compares them with one write on
  the same machine, not with a fixed 1.5 s (BLOK-340).
- **A process no longer claims a run it cannot open (BLOK-331).** While an app gained or changed its `BLOK_JOURNAL_KEY`, the old
  process claimed runs the new one had sealed: the whole batch failed with `journal_sealed`, each of its runs lost an attempt and
  waited for the lease to end. It now leaves them to the process that has the key.
- `blokctl cloud deploy` says why a deploy stopped, in the panel's own words ("failed at database: Connect a database first: ..."),
  not only the step it stopped at (BLOK-330).
- **A host of BLOK Cloud that runs sandboxes shows no error of an edge it does not have (CLOUD-383).** `blokctl agent run --sandboxes` tried to
  give its routes to a `blokctl edge` that is not installed there, so a healthy host always carried an error. A route sent to it is still one.
- **A new BLOK Cloud host gets Podman's current network programs, `netavark` (CLOUD-385).** On Ubuntu 24.04 it got the old CNI plugins, with
  which 40 sandboxes asked for at once took 56 to 75 s and not 10 to 18 s on the same machine, and each one left firewall rules behind.
- The agent no longer logs `left behind` about the bridge of every sandbox it removes: it looks after Podman removed it (CLOUD-385).
- The agent says once, and not at every try, that the login of a new image repository is being made (CLOUD-387).

### Upgrade

- A client that sends JSON must send numbers and booleans as such: `{"amount": 100}`, not `{"amount": "100"}`, and leave an empty
  field out instead of sending `""`. Forms of a page app (`useForm`, `<Form>`, `router.post`) need no change; a page's own `fetch` does.
  A `<wf>.test.json` case that sends form text adds `"headers": { "x-inertia": "true" }`, or sends typed values.
- In a form, an empty input for a number still counts as left out. Where that would mean "all of it", list the field in
  `"required"`, or let it take null and refuse null in the workflow.

## [3.0.0-beta.31] — 2026-12-24

A workflow starts when a channel speaks, a step uses the connection each customer gave, names in brackets and repeated form fields are read as they were sent, `ctx.kv`
writes no longer wait for each other, and BLOK Cloud's variables come to your machine with one command. No host migration.

### Added

- **A workflow that starts when a channel speaks (BLOK-328, ADR 0069).** `"trigger": { "channel": { "on": ["jobs"], "every": "15s" } }` runs a
  background workflow a few milliseconds after a commit tells its channel, where a cron waits up to a second. One run at a time over
  every replica, messages gather while it runs, and `every` makes up for a lost one. `BLOK_CRONS=off` turns it off with
  the crons. Guide: [Background work that starts at once](docs/guides/channel-triggers.md).
- **A step made in every branch is read after the block (BLOK-313).** When every branch of a `conditions` block with an `else` makes
  a step of the same name, later steps and `result` read it. A field only one branch gives may be null; a branch that ends in a
  `fail` does not count. `check` refused it. The same holds inside a `parallel` block, whose engine lost the name.
- **Names with other characters (BLOK-305).** `${request.query['page[size]']}` reads a query, header or body field whose name is not
  only letters, digits, `-` and `_`, in templates, conditions and TypeScript workflows (`request.query["page[size]"]`), typed by the route's schema.
- **`crypto/hmac@1` and `crypto/hmac-verify@1` take a `secret`** instead of the `key` connection, for an app that keeps one per
  customer (BLOK-318).
- `blokctl run <node>` gives each handle the connection of its own name, or the one `--connect handle=name` says. A node with a
  connection always failed with `missing_connection` (BLOK-309).
- The reference and the authoring guides show how a route answers 204 or a text with `$http` (BLOK-295).
- **A connection for each customer (BLOK-323, ADR 0068).** `"sealed": { "slack": { "value": "${team.rows.0.token}", "key": "token-key",
  "field": "botToken", "aad": "${team.rows.0.id}" } }` on a step fills a node's connection from a row that `crypto/encrypt@1`
  encrypted. The host opens it right before the call, so any catalog connector works with customers' own accounts, and the journal
  never holds a token. Guide: [A connection for each customer](docs/guides/customer-connections.md).
- `${error.retryAfterMs}` and `${error.details}` in a step's `onError` and `undo`: how long the service asked to wait, and what the
  node said besides (`http/request@1`: the `{ status, body }` it was answered). Both are null when the error has none (BLOK-324).
- **`blokctl cloud vars pull` brings a project's variables to your machine (CLOUD-314).** It writes them into `.env.local`,
  staged changes included, keeps the lines you wrote there and adds the file to `.gitignore`; `--env staging` takes another
  environment's. Secrets are named, never downloaded. `blokctl dev` reads the file for what `${env.*}` may use (`BLOK_PUBLIC_*`
  and blok.json `"env"`) when the process does not set it; `serve`, `check` and `test` never do.
- **The page app's build gets the project's `VITE_*` variables (CLOUD-315).** `blokctl cloud deploy` sends the plain ones
  this deploy will have as `client/.env.production.local`, which Vite reads by itself. A secret never goes, and a line says so.
- The runs whose history the budget leaves out (`BLOK_TRACE_RUNS_PER_SECOND`) are counted in the database, by workflow and by ten
  minutes, so whoever counts an app's runs there counts them all (CLOUD-270, ADR 0059).

### Changed

- **`ctx.kv` writes no longer wait for each other on Postgres (BLOK-302).** The other replicas are told right after the commit, not
  inside it. If a replica dies between the two, the others may serve the old value for 5 seconds at most: a cached value is read
  again after that long.
- **A form field sent more than once is a list (BLOK-322).** `types=A&types=B` in an `application/x-www-form-urlencoded` body reads as
  `["A", "B"]`, as it does in a query and in `multipart/form-data`; only the last value was kept. A form that sends a hidden field before a
  checkbox of the same name now gets both.

### Fixed

- A number or a boolean in a connection (`BLOK_CONNECTIONS_JSON`, `.blok/connections.secret.json`, `cloud deploy --connections`)
  reaches the node as text. It was dropped without a word, or its value was printed in the error (BLOK-306).
- `blokctl cloud domains` and the guides say that a subdomain also works on Hibernate where the panel's edge serves customer
  domains; an apex needs Always-on (BLOK-311).
- The reference said that `onError` keeps the run from failing. It never did: its entries run, then the run fails with the step's error.
- An uploaded file whose name has a semicolon keeps its whole name; it was cut there (BLOK-327).
- `blokctl cloud deploy` tells the panel which streams a broker feeds, so it refuses Hibernate for such an app, as it does for one
  linked to GitHub (CLOUD-299). The app would have slept and stopped listening.
- `/` of an app with a `public/index.html` answers that page to a client that takes anything (`Accept: */*`, or none), as link
  previews and crawlers do; it answered a JSON 404 (CLOUD-293). Every other path without a route still answers JSON to them.

### Upgrade

- A connection field that is a list or an object, or a connection that is not an object, now stops the boot and names the
  connection and the field. It was ignored: write the value as text, or remove it (BLOK-306).

## [3.0.0-beta.30] — 2026-12-24

A client can keep one request open and talk both ways over it, a sign-in node reads the headers it needs, `@blok/auth` keeps
each tenant's users apart, and an app that wakes from a freeze keeps the runs it had under way. No host migration.

### Added

- **Requests that talk both ways (BLOK-319, ADR 0067).** `"frames": { "run": "workflows/chats/take@1", "prefix": { "bytes": 3 },
  "contentTypes": ["application/x-chat"] }` on an http trigger: the client keeps its request open and sends messages with their length
  in front (s2s, gRPC and Connect framing), and each one is a run whose answer goes back at once. A request of another content type is
  an ordinary one. A workflow test sends them with `"frames"`. Guide: [Requests that talk both ways](docs/guides/two-way-requests.md).
- `blokctl serve` and `dev` take HTTP/2 without TLS (h2c, prior knowledge) beside HTTP/1.1, on the same port.
- **An `auth.verify` node reads the headers its trigger names (BLOK-316).** `"verify": { "node": "keys/verify@1", "headers":
  ["x-project"] }` on an http route or MCP tool gives it `{ credential, headers }`, when the key says who calls and a header for
  which project. The caller it returns is then the project's, for `access`, `rateLimit` and `idempotency` too. `errorBody.codes`
  gives one of its errors another status than 401. Guide: [Sign-in](docs/guides/auth.md#callers-with-an-api-key).
- blok.json `realtime.socketio.namespaces.<name>.maxChannels`: how many channels one Socket.IO connection may join there, 1,000
  unless set (BLOK-315). It is counted per namespace; it was one count for the whole connection.
- **Users per tenant (BLOK-317).** `blokctl add block @blok/auth --db sql --with tenants`: the same e-mail in two resellers, shops or
  companies is two accounts, and a password, session, code, link, key or passkey of one opens nothing in the other. The tenant is the
  site that was called (`blok_auth_tenant_hosts`), checked by three access rules the command writes to blok.json. An app that opts in
  keeps its users, in the tenant `main`; one that does not changes nothing. Not together with `provider`.
  Guide: [Users per tenant](docs/guides/auth-tenants.md).

### Fixed

- An answer whose `"$http": { "rawBase64" }` is not base64 is a 500 `invalid_output`; it was an empty JSON answer with the route's
  status (BLOK-319).
- **An app that wakes from a freeze keeps the runs it had under way** (BLOK-320): in the instant a thaw was noticed, another
  thread could read that there had been none, so now and then a run gave up its lease (its caller got `202 retrying` instead
  of the answer) or was claimed again by its own process.

## [3.0.0-beta.29] — 2026-12-24

Never published on its own: 3.0.0-beta.30 carries it.

Traces, logs and metrics of outside services come in as OpenTelemetry sends them, an API key may have a header of its own, and the
official blocks pass every check BLOK has.

### Added

- **OpenTelemetry's three signals, in JSON and protobuf (BLOK-275).** `POST /v1/traces`, `/v1/logs` and `/v1/metrics` (and the same
  under `/__blok/otlp`) take what the official exporters send, up to 4 MiB, and answer in the same encoding. Traces took JSON only,
  and the other two had no route. Lines and series go to the stores of `obs add logging|metrics --backend blok`, beside the app's
  own, and Studio shows them. An app's own route on one of these paths keeps it.
  Guide: [Own observability](docs/guides/own-observability.md#telemetry-of-your-other-services).
- **`otlp/decode@1`** reads such a request into flat records, one per span, log line or data point, and gives the answer the
  exporter expects: for an app that takes the telemetry of its own users (BLOK-275).
- **`auth.header` takes the key from a header of its own (BLOK-303).** `"auth": { "mode": "required", "verify": "keys/verify@1",
  "header": "x-api-key" }` on an http route or MCP tool. A request that carries it signs in by it alone, one without it as
  usual. No run, log or Studio page shows its value, and OpenAPI declares it.
- The sign-in page of a page app (`inertia.login`) gets the path the visitor asked for as `?returnTo=`, and the blueprints'
  sign-in goes back to it (BLOK-282). Guide: [Sign-in](docs/guides/auth.md#back-to-the-page-they-asked-for).
- **Socket.IO clients (BLOK-274, ADR 0066).** blok.json `"realtime": { "socketio": { "namespaces": { "/workers": { "connect":
  "workers/connect@1", "channels": ["job:"], "on": { "job:follow": "jobs/follow@1" } } } } }`: a node lets a client in, a node per
  event says which channels it joins, and what `realtime/publish@1` sends there reaches it as an event, on every replica. For clients
  that speak nothing else, over WebSocket only. Guide: [Answer Socket.IO clients](docs/guides/socketio.md).
- `"response": { "absentAsNull": true }` answers null for a key of `result` that reads nothing, for a client that wants every key (BLOK-283).
- A test file's `setup` statement takes `"on": "sqlite"` or `"postgres"`, for one the other database refuses, like a trigger (BLOK-284).

### Security

- **An ended run no longer keeps its secrets in the database (BLOK-310).** Its output, step outputs, undos and signals lose the values
  under hidden names (`password`, `token`, ..., blok.json `"redact"`), as its input already did. They stayed until retention, 30 days
  later. Runs that ended before the upgrade keep theirs until then. `serve` without `BLOK_JOURNAL_KEY` says once when a run stores
  one in clear while it is open.
- The session cookie a route sets (`Set-Cookie` in its run's stored answer) is hidden from Studio and logs, and leaves the database with
  the rest (BLOK-310).

### Fixed

- A host of sandboxes goes on when Podman left a sandbox's network behind (CLOUD-339), and asks again when Podman gives up on
  a network while many start at once (CLOUD-346).
- The official blocks, the blueprints and the starter pass BLOK's own checks: `doctor --workflows`, and `test --properties` on SQLite and
  on Postgres (BLOK-284). Their workflows are named after their path, and every write declares its `body`. CI checks all of them.
- On Postgres, a query with a write inside its `WITH` returns `jsonb`, `timestamptz` and the other columns the driver
  refuses. It failed at run time (BLOK-280).
- `blokctl dev` types `.blok/pages.d.ts` from the database it runs on, as `check` does. It wrote every query's rows as
  `unknown` (BLOK-285).
- `check` lets a workflow that takes a route's `lines` read `${auth.*}` when every route that hands it lines requires a sign-in (BLOK-304).
- `doctor --workflows` no longer asks for a `body` schema on a route that takes `lines`, which may not have one (BLOK-307).
- An app route takes a body sent with `Content-Encoding: gzip`, expanded as it arrives, with `maxBodyBytes` counted on what it
  holds. It read the compressed bytes and answered 400 (BLOK-312).
- An outside span's negative integer attribute was kept as null (BLOK-275).

### Upgrade

- A node that reads another run's stored output or steps from BLOK's tables gets `"[REDACTED]"` under hidden names once that run has
  ended. A failed run whose steps held one cannot be replayed by hand (`run_input_redacted`): send the request again. A dead
  letter can be put back as before.
- Set `BLOK_JOURNAL_KEY` (`openssl rand -base64 32`) if `serve` logs `journal_unsealed`.
- A page app whose sign-in route (`inertia.login`) has a closed `"query"` schema (`"additionalProperties": false`) must add
  `returnTo` to it, or the redirect there answers 400.
- After `blokctl upgrade`, the blocks' routes that take a body (`/auth/login`, `/auth/refresh`, `/teams`, `/billing/checkout`, `/mail/send`, ...) refuse one with a
  field missing or of another type with 422 `invalid_request` and the `fields`, where some answered 400 `invalid_input`.

## [3.0.0-beta.28] — 2026-12-24

Many customers share one queue fairly, a route answers as things happen, and queueing work no longer waits for other commits. Host migrations 22 and 23.

### Added

- **A host of sandboxes (CLOUD-273, CLOUD-276).** `blokctl agent run --sandboxes` runs containers of any image for BLOK
  Cloud, each under gVisor with its own network, users, memory, processor, disk and time limit, and nothing private in
  reach. One can be frozen to disk and go on later with its memory. Its process starts at most once: a failed restore, a
  lost host or a lost data folder ends it, with the reason. For machines that run nothing else.
- **A queue shared by many customers takes turns between them (BLOK-271, ADR 0063).** `queue/enqueue@1` takes `group`,
  `lane` and `key`; claims go round them, whatever each has waiting. `queue/limit@1` caps the queue, a group, a lane or a key
  while jobs run, over every replica, with no restart. `"fair": true` on a `queue` trigger runs such a queue, and
  `queue/stats@1` counts it. Guide: [Queues](docs/guides/queues.md#fair-queues-many-customers-on-one-queue). Host migration 22.
- **A worker outside the app takes jobs in batches (BLOK-270, ADR 0063).** `queue/claim@1` takes them for a while,
  `queue/renew@1` keeps one longer, `queue/complete@1` ends it, `queue/release@1` gives it back and `queue/remove@1` takes one out.
  A worker that dies loses its jobs to the next claim.
- **Schedules people create while the app runs (BLOK-272).** `cron/next@1` says when a cron runs next in its time zone, and
  refuses a wrong one; `cron/due@1` takes a table's due schedules and answers the times to fire and when each is due next. The
  catalog recipe `schedules` puts them together, with no time fired twice or skipped when a server dies. A cron also takes `?`, `L`
  (last day of the month), `5L` (last Friday) and `1#2` (second Monday), in cron triggers too.
- **`auth.verify` reads its secret from a connection (BLOK-281).** `"verify": { "node": "keys/verify@1", "connect": { "key":
  "signing" } }` on an http route or MCP tool binds the node's connections as a step's `connect` does. `check` names one left unbound.
- **A route that answers as things happen (BLOK-269, ADR 0064).** `"live": { "on": ["run:${request.params.id}"] }` on an http
  trigger runs its workflow again each time a channel speaks, and streams what it finds (`text/event-stream`, or NDJSON) from the client's
  `Last-Event-ID`. `"as": "answer"` holds one answer back while `response.wait` is true (a long poll). Waiting holds no
  database connection and no worker, and it ends when the client leaves and at SIGTERM. `cutUnlessDone` serves a client that takes a clean end as the last of the stream, and
  `idleSeconds` in the result ends one that fell silent (BLOK-300). Guide:
  [Routes that answer as things happen](docs/guides/live-routes.md).
- **`realtime/publish@1`** tells channels from a workflow, at the commit when it is in a `transaction`; **`stream/read@1`** reads a stream after a
  cursor, with no consumer group; `response.status` picks the status from what the steps found (BLOK-269).
- **`cors` on a route, or by prefix in blok.json `defaults.cors` (BLOK-297, ADR 0065).** BLOK answers the browser's `OPTIONS`
  with no run and no sign-in, and every answer of the route, a 401 or a 429 too, lets the page of another site read it. Never with cookies.
- **`db/touch@1`** is `db/write@1` for a write that may be lost or repeated, like a sweep every second: its run writes no journal (BLOK-293).
- `"lines": { "contentTypes": ["application/json"] }` takes an NDJSON body a client sends under another name.
  `"linger": "50ms"` runs a batch that soon after its first line, and `"idle": "15m"` waits that long for a quiet sender (BLOK-301).
- `jwt/sign@1` takes the header's `typ` and `kid`, and `jwt/verify@1` can require a `typ` (BLOK-292).

### Fixed

- **Stopping a server no longer ends a run as failed (BLOK-308).** A step whose worker died because the process was told to
  stop (SIGTERM, as in a deploy) goes to the next replica even when that was the run's last attempt, and its `onError` does not
  run. The bound of `run_never_ended` still holds, and what allows one attempt only (`"retries": 0`) keeps it.
- A null or a text goes to a Postgres column of any type (`integer`, `timestamptz`, `uuid`, ...) without a `CAST` in the query.
  It was sent as `text` and Postgres refused it with `store_sql_error` (BLOK-279).
- A workflow called as a step reads `${request.ip}`, the address of the route's caller, however deep the call. It failed
  with 422 at run time while `check` passed; `check` now also names a called workflow that reads another part of the request (BLOK-278).
- `${request.body.options.key}` reads as absent when `options` was left out or null, as when only `key` was. It answered
  500 `workflow_ref` (BLOK-286).
- `check` knows that a query's row always carries every column, so a node that requires them takes the row (BLOK-287).
- `${auth.roles}` and `${auth.scopes}` are always lists for a signed-in caller. An empty one read as absent (BLOK-299).
- `blokctl test` applies the migrations for a node whose only effect is `db.touch` (BLOK-291).
- `data/omit@1` and `data/pick@1` take an empty list of fields (BLOK-296).
- **Queueing work no longer waits for other commits to reach the disk (BLOK-298).** On Postgres, the wake-up of the other
  replicas went out inside the transaction that queued a job, a stream record or a due run, and Postgres lets one such commit
  through at a time. It now goes out after the commit. With commits of 5 ms, 32 writers queue about 2,100 jobs a second
  instead of 173. Host migration 23; other programs that insert into BLOK's tables still wake the workers.

## [3.0.0-beta.27] — 2026-12-24

Who may use a route is written once, a workflow runs per broker message, and a route reads long and binary bodies. Host migration 21.

### Added

- **Who may use a route is written once (BLOK-268, ADR 0060).** blok.json `"access"` names the app's rules, each a node
  that only reads and fails when the caller may not go on (or whose answer an `allow` condition judges, else 403), and a route or MCP tool picks one in `auth.access`. The rule runs as the
  workflow's first step and reads as `${access.<field>}`. In a project with rules, a route that names none does not load; one that
  needs no check names an `open` rule, which says why. `doctor --reuse` counts a rule once, where it is written.
- **A workflow for each message of RabbitMQ, Kafka or MQTT (BLOK-264, ADR 0061).** A `stream` trigger takes a `source`: a
  node that listens to a broker (`rabbitmq/listen@1`, `kafka/listen@1`, `mqtt/listen@1` in the catalog, or your own with
  the effect `stream.source` and `ctx.deliver`). Each message is stored in the project database before the broker is
  acknowledged and then runs like any record of the stream, so a `kill -9` in the middle loses and skips none. An app with
  a source must stay running.
- **A route takes an NDJSON body of any length while it arrives (BLOK-273, ADR 0062).** `"lines": { "run":
  "workflows/batches/items@1", "batch": 100 }` on an `http` trigger hands the lines to that workflow, one batch after the
  other, and runs the route's own workflow once the body came whole. The sender is held back while a batch runs, so
  memory stays flat. Guide: [Long and binary bodies](docs/guides/streaming.md).
- **A route reads a body that is not text (BLOK-273).** `${request.rawBase64}` is its exact bytes in base64.
- **A route has its own body limit (BLOK-273).** `"maxBodyBytes"` on an `http` trigger answers 413 `payload_too_large` past it.
- **An app chooses the shape of its errors (BLOK-276).** blok.json `"defaults": { "errorBody": [{ "prefix": "/api/", "body": {
  "error": "${message}" }, "codes": { "invalid_request": { "status": 400 } } }] }`
  writes every error BLOK answers with, a step's, the body schema's, auth's and the rate limit's, as another server's API
  did; `"errorBody"` on one `http` trigger says only what differs there. A body that is not JSON (`invalid_json`) and the
  error an `auth.verify` node refused a credential with have their own code and message there. An answer the workflow
  itself gives is not touched.
- **A workflow test sends NDJSON or exact bytes (BLOK-273).** `"lines"` or `"rawBase64"` in a case's `request`, in place of `"body"`.

### Changed

- A body over 10 MiB is answered with JSON, `{ "error": "payload_too_large" }`, still with status 413. It was plain text.

### Fixed

- **`blokctl test --faults` sees the app's connections (BLOK-265).** It uses the `connections` and `setup` of the workflow's
  `<name>.test.json`. A clean run that fails now fails the command with its reason and runs no fault plan, instead of
  printing plans as `ok` that never reached the step.
- **A job or record delivered again never goes on in its old attempt (BLOK-267).** When a queue job's or stream
  record's run stopped without being given back (its claim was lost mid-step, or the database refused the
  release), the same process could take the delivery again under the lease it still held: the step ran again and
  read `ctx.stepStarts` 1, so a send that had gone out went out twice. That delivery is now refused like one on
  another replica and runs as a new attempt once the run's lease is over (30 s), with the start counted.

### Upgrade

- A CI job that runs `blokctl test --faults` with an input whose clean run fails now fails: give it a good `--input` and
  `--auth`, and put the connections in the workflow's test file.

## [3.0.0-beta.26] — 2026-12-24

A send the service or the host refused is sent later, and one that may have gone out is never sent twice. No migration.

### Fixed

- **A message refused with a 429 is sent on the retry (BLOK-259).** A node whose service takes no idempotency key sends
  only when `ctx.stepStarts` is 1, and a refused call counted as a start, so a durable run gave up on a send that never
  happened. The contract's new `"nothingDone": ["rate_limited"]` names the errors that mean the call never acted: a start
  that ended with one is not counted. `http/request@1` does it for `http_busy` and `http_unreachable`.
- **A call the app's own budget refused is sent on the retry (BLOK-261).** When blok.json `budgets` (or any refusal by
  the host before the handler runs) stopped a step, the start still counted, so `http/request@1` answered `http_lost`
  and a node without `nothingDone` answered `maybe_sent`, with nothing sent. A start whose handler was never called
  is not counted (run event `not_run`), whatever the contract lists.
- **A retry waits what the service asked (BLOK-262).** A durable run retried after about 1, 2, 4 and 8 s and gave up
  in half a minute, while a 429 asked for a minute and a spent budget for hours. An error can carry `retryAfterMs`:
  the budget sets it, `http/request@1` reads a 429's `Retry-After`, and a JavaScript or Python handler sets
  `err.retryAfterMs` (`err.retry_after_ms`) on the retryable error it throws. The run, the queue job or the stream
  record tries again only after it (up to a day).
- **Every handler language can pass the service's wait on (BLOK-266).** Only JavaScript and Python could set
  `retryAfterMs` on a retryable error. Go (`blok.NewRetryError(code, msg, ms)`), Rust
  (`BlokError::new(code, msg).retry_after_ms(ms)`), Ruby (`retry_after_ms:`), PHP, Dart and Swift (`retryAfterMs:`),
  Elixir (`retry_after_ms:`), Java, Kotlin and C# (`BlokError(code, msg, ms)`) now do too (ADR 0019). And
  `http/request@1` reads a `Retry-After` that is a date, counted from the answer's own `Date`.
- **`http/request@1` no longer takes two unsure answers for "nothing was done" (BLOK-263).** A 408 to a POST without
  `idempotencyHeader` is `http_lost` (some services answer it after starting the work), and so is a redirect whose
  next hop does not connect, or too many redirects: the first receiver had the request. Before, both let the POST
  go out again.

### Upgrade

- A node of yours that checks `ctx.stepStarts` keeps counting every start until its contract lists `nothingDone`. List only
  errors that mean nothing was sent on every path that raises them, never one a second call of the same handler can raise.
- A node of yours that gets a 429 can pass the service's wait on: `throw Object.assign(new Error(..), { code:
  "rate_limited", retryAfterMs })`. Without it the run retries on its own backoff, as before.
- A Rust handler that builds `NodeError { code, message }` by its fields gets a third one, `retry_after_ms`: use
  `NodeError::new(code, message)`.
- A workflow that mapped `http_busy` for a 408 on a POST without `idempotencyHeader` now gets `http_lost` there.

## [3.0.0-beta.25] — 2026-12-24

A route that only reads, or writes once, runs without the machinery of a durable run, with no change to its workflow.
No migration.

### Added

- **The engine sees that a route has one commit and runs it without the journal (BLOK-256, ADR 0059).** When the only
  change is one `db` step, or one `transaction` block, and an HTTP caller waits for the answer, there is no half-done work
  to resume. A passing error before the commit still goes on as a durable run. Routes with `idempotency`, queue jobs, crons, streams,
  MCP tools and workflows with more than one effect are durable as before.
- `blok_trace_writer_runs_left_out_total` on `/metrics`: the plain runs that left no history.

### Changed

- **Run history has a budget (BLOK-257).** Past 200 a second per process, a run that succeeded in under a second, kept no
  journal and came with no `traceparent` is not written to `blok_trace_runs`, so Studio does not list it. `/metrics` and the OTLP
  export still count every one. `BLOK_TRACE_RUNS_PER_SECOND` sets the number; `all` keeps every run.
- **Every request costs less (BLOK-257)**: no round trip to Postgres when a connection goes back to the pool, no layers or
  copies for what a step does not use, host middleware applied once, and mimalloc as `blokctl`'s allocator.

### Fixed

- **A page app that loses one of its files while the app starts keeps its page** (BLOK-258): the notice asks
  `/ready` first and loads the page once the app answers. It used to load it at once, and the browser showed
  the platform's bare answer instead.

### Upgrade

- A single-commit route whose database goes away during the commit answers 500 `write_outcome_unknown` instead of retrying: the
  write may or may not be there. If its callers send again by themselves, give the route `idempotency`.
- Those runs are no longer in `blok_runs`. Anything that counted rows of `blok_runs` or `blok_trace_runs` as traffic should read
  `/metrics`, or set `BLOK_TRACE_RUNS_PER_SECOND=all`.

## [3.0.0-beta.24] — 2026-12-23

An error no longer repeats without end: sign-in, runs, jobs and streams each stop, say why and leave a way out, and a page
app shows its errors in a notice. No migration.

### Added

- **A page and a sign-in page stop sending the browser to each other (BLOK-249).** When the server refused every session
  the sign-in page renewed, the two redirected for ever and no log said a word. After 5 trips, each within 10 seconds of
  the last, the page answers 401 `sign_in_loop` with a link to the sign-in page (`login` in the error page's props). The
  sign-in page reads `flash.session` (`expired` or `refused`), and the log says why a session was refused.
- **`serve` refuses an app that signs sessions with one key and checks them with another (BLOK-248)**: `session_keys_differ`.
  `blokctl doctor` warns about it when `BLOK_JWT_SECRET` is set.
- **`"maxAttempts"` on a `stream` trigger (BLOK-251).** A record that always fails moves to the stream `<name>.dead` with its
  error, and the group goes on. `blokctl check` warns (`blocked-stream`) about a stream without it.
- **Every page app shows its errors in a notice, not in a white window (BLOK-254).** A visit answered with something that
  is not a page (the app down or starting, a proxy's own JSON) opened Inertia's window with the raw answer. The host now
  puts a small script before the bundle: a read waits for `/ready` and opens again once, a write is never sent again, and
  every other case offers a button. It also covers a page that crashed or whose files did not load. Its texts follow the
  shell's `lang` (`pt`, else English) and its colors the `--blok-notice-*` CSS properties.
- **`blokctl add spa` writes an error page** (`client/src/pages/Error.tsx`) and names it in blok.json `inertia.errorPage`. An
  app without one gets a readable page with a way out instead of a bare status.

### Changed

- **A run or job that kills its process at every attempt ends (BLOK-250).** It was started again for ever. After 5 attempts
  more than its errors are allowed, it undoes what it did and fails with `run_never_ended`; a run that dies undoing too is
  left `stuck`.
- **A stream record that kills its process counts as an attempt (BLOK-252),** so on a trigger with `maxAttempts` it moves to
  `<name>.dead` with `run_never_ended`, after 5 attempts more than its errors are allowed.
- **A failing stream record is retried more slowly:** the wait between tries grows up to 5 minutes instead of 10 seconds.

### Fixed

- **A run that dies while undoing never runs its failed step again when that step writes the database (BLOK-253).** The
  resume ran a step with the effect `db`, or a `transaction` block, once more; if it passed then, the run went on past its failure.

### Upgrade

- An app that sets `BLOK_CONN_JWT__SECRET` (or a `jwt` connection) different from `BLOK_JWT_SECRET` no longer starts: remove
  the connection, since `serve` makes it. Nobody could stay signed in to such an app.
- A page app whose Content-Security-Policy does not allow scripts from its own origin (`script-src 'self'`) must allow
  `/.well-known/blok/page-errors.js`. To use your colors, set `--blok-notice-*` on `:root`.
- Under `"verify": "strict"`, give each `stream` trigger `"maxAttempts"`, or accept `blocked-stream` in `verifyAllow`.

## [3.0.0-beta.23] — 2026-12-23

One workflow can answer several routes, and `blokctl doctor` checks the rules of a modular project. No migration.

### Added

- **One workflow, several routes (BLOK-244).** An `http` trigger takes `"aliases": [{ "method"?, "path"? }]`: more routes for
  the same behaviour, which share its rate limit and idempotency keys and appear in the OpenAPI document. Before, each route
  needed a copy of the file.
- **The rules of a modular project, and commands that check them (BLOK-245).** `blokctl doctor --workflows` finds workflows
  copied for one more route, names that say nothing, missing descriptions and writes with no `body` schema.
  `blokctl doctor --reuse --min <percent>` fails when fewer steps than that run ready-made nodes. The guide
  `docs/guides/modular-projects.md` has the rules, and the script for comparing a port with its original.

### Fixed

- **`blokctl cloud deploy` writes a missing `.dockerignore` (BLOK-247).** It wrote one, but only after refusing the
  project's connections file because no `.dockerignore` kept it out of the image.

## [3.0.0-beta.22] — 2026-12-23

A queue that falls behind catches up again, a durable run writes less to Postgres, and traces can be deleted before
their runs. Two host migrations (19 and 20) run at boot.

### Added

- **Traces can go before their runs (BLOK-242).** `"retention": { "age": "30d", "traces": "3d" }` in blok.json, or
  `BLOK_TRACE_RETENTION_AGE`, deletes the traces of ended runs after 3 days and keeps the runs for 30. Traces were half
  of the database in a 24-hour load test. Nothing changes without it.

### Fixed

- **A queue that falls behind catches up (BLOK-243).** Without `deadLetter`, each claim read and sorted every waiting job,
  so a backlog made claims slower and grew: in a load test 404 waiting jobs became 31,771 in 8 minutes. A claim now reads
  one entry of an index of the live jobs (host migration 20): 21 ms to 0.02 ms with 30,000 waiting.

### Changed

- **A durable run writes less to Postgres (BLOK-242).** Host migration 19 drops an index over every run's status
  (its readers use the ones over unfinished runs) and leaves runs with no key out of the open-key index: 6.6 % less WAL per run with one effect (3,027 to 2,828 bytes).

## [3.0.0-beta.21] — 2026-12-23

An app can be frozen and restored: `serve` drops what a freeze would leave stale and repeats nothing, and BLOK Cloud
hosts of your own put idle apps to sleep this way. `ctx.kv` no longer misses a change when its `LISTEN` connection is cut.

### Added

- **`serve` survives being frozen and restored (BLOK-241, ADR 0057).** On a host that saves an idle app's memory and
  brings it back (gVisor, a microVM, the cgroup freezer), the first request is served on new database connections, no
  cached value from before the freeze is used, and no run, job or cron is started twice. With `BLOK_FREEZE_TOKEN` set,
  `POST /__blok/freeze` prepares it: `200 {"frozen": true, "nextAt", "nextCronAt"}` once nothing is under way and every
  database connection is closed, `409` otherwise.
- **Apps sleep on your own BLOK Cloud hosts (CLOUD-263, ADR 0058).** An instance with `"sleep": {"afterSecs": N}` in its
  host config runs under gVisor. Idle, the agent freezes it to disk and its memory is free; the edge holds the next
  request while the agent restores it, or starts it cold when that fails. It also wakes for its next run, job or cron.
  Needs gVisor on the host (`crates/blok-cloud-core/install-gvisor.sh`) and `blokctl edge`; without them it runs as before.
- **`blokctl edge`: `gates`.** An address the edge listens on for one instance, holding its requests until it is told the
  instance is up (`/gates` on the admin endpoint; docs/guides/edge.md).

### Fixed

- **`ctx.kv`: a replica whose `LISTEN` connection was cut empties its cache.** The driver reconnected by itself and told
  no one, so a change made by another replica in between (a revoked token) could be missed.

## [3.0.0-beta.20] — 2026-12-22

`serve` can wait at boot for a database that is still starting, so an app that sleeps together with its Postgres wakes
in one start instead of being restarted.

### Added

- **`BLOK_DB_WAIT_SECONDS`: `serve` waits at boot for a Postgres server that is still starting (CLOUD-252).** For a
  database that sleeps with its app: it tries again each second for up to that long, where it exited and was restarted.
  A refused password or an unknown database still fails at once. Unset, nothing changes.

## [3.0.0-beta.19] — 2026-12-22

A request header an app names in `"neverStore"` never reaches the database, not even while its run is open: apps that
take a card in a header should take this release. A statement that meets a locked table on Postgres waits for it.

### Security

- **blok.json `"neverStore": ["x-card-secret"]`: request headers no run stores, not even while it is open (BLOK-238).**
  Since 3.0.0-beta.11 an open run keeps the credential headers its workflow reads, so a retry can read them. An app
  that takes a card in such a header had it in clear in `blok_runs` until the run ended. A listed header is read by
  the first attempt only: a retry or a resume reads `"[REDACTED]"`.

### Fixed

- **Postgres: a statement first run while another transaction holds its table waits for it (BLOK-237).** It ran
  without the reading of `timestamptz`, `jsonb` and the like, and failed for good with `does not support the Postgres
  type`, so a queue job or a cron that met a migration or a `LOCK TABLE` ended failed.

### Upgrade

- If a request header carries something that must never be stored (a card number, a CVV, a certificate), name it in
  blok.json `"neverStore"`, and give the step that sends it `"retries": 0`.

## [3.0.0-beta.18] — 2026-12-22

A wrong sign-in code counts again and a replayed refresh token ends its session: apps with `@blok/auth` should take
this release. A refused request now leaves a log line, and a CLI deploy sends the app's crons and connections.

### Security

- **`@blok/auth` 3.4.1: a refused try counts again, and a replayed refresh token ends its session (BLOK-236).** A step
  that fails rolls its writes back (ADR 0027), so on a running app the five tries of a sign-in code or of a
  `pendingToken` were never spent (only the per-e-mail and per-IP limits held), and a stolen refresh token presented
  again did not end the session, nor the tokens of the OpenID Connect provider. `blokctl upgrade` brings the fixed
  contracts; an app that copied these nodes adds the same `keepsWrites` lines.

### Added

- **Contract `"keepsWrites": ["invalid_code"]`:** declared errors after which what the step wrote with `ctx.sql` is
  kept. Every other error still rolls it back. `blokctl check` warns (`kept-writes`) when such a step sits in a
  `transaction` block, which would roll it back.
- **The `logging` module writes a line for each refused request (CLOUD-245).** With `blokctl obs add logging`, a
  workflow route that answers 4xx or 5xx logs the route as declared, the status, the error's code, the signed-in
  caller and the workflow, so a sign-in, a body or a limit that was refused before any run leaves a trace. The real
  path, the message, the headers and the body are never written.

### Changed

- `blokctl test` runs a node's `ctx.sql` as a workflow step does, and journals the runs of a workflow test in its
  database, as `serve` does: a case that ends in an error sees its writes rolled back, unless the error is in
  `keepsWrites`. Before, a node that wrote and then failed passed its tests and lost the write in production.

### Fixed

- A workflow test (`<wf>.test.json`) can call a route that reads `${request.ip}`: the caller is 127.0.0.1, or the last
  address of the case's `x-forwarded-for` header. It answered 400 before.
- **A Hibernate app deployed with `blokctl cloud deploy` wakes for its crons (CLOUD-246).** The deploy never told
  BLOK Cloud about them, so no wake was planned and a cron ran only if the app happened to be awake. Deploys from
  GitHub were not affected.
- **`blokctl cloud deploy --connections` takes a file shaped like `.blok/connections.secret.json` (CLOUD-248).** Its
  outer `connections` key was sent as the name of one connection, so the app went live without any of them and
  answered `missing_connection`. A flat `{ alias: { field: value } }` file still works.

### Upgrade

- **Run `blokctl upgrade` if the app uses `@blok/auth`** (security fix above). It needs this version's `blokctl`: an
  older one ignores `keepsWrites`.
- A node test that now fails on `expect.sql` after an `expect.error` shows a write the app was already losing: list the
  error in the contract's `keepsWrites` if the write must stay.
- An app on the Hibernate tier with a cron, deployed with `blokctl cloud deploy`: run `blokctl upgrade`, then
  deploy it once more.

## [3.0.0-beta.17] — 2026-12-22

Deploying to BLOK Cloud without a sign-in now says to log in first, in place of an Azure error, and `cloud logs` reads
the panel.

### Changed

- **`blokctl cloud deploy` and `cloud logs` go through the panel unless `--direct` (BLOK-234).** Without a sign-in,
  `deploy` took the operator's path and asked for `az login`, also in CI with `BLOK_CLOUD_TOKEN`, and `logs` always
  did. Now both use the session or the token, and without either they say to run `blokctl cloud login`.

### Fixed

- `blokctl doctor --reuse` counts a node that a trigger's `auth.verify` or blok.json `realtime.authorize` names as used
  (BLOK-235).

### Upgrade

- An install's operator who deploys with `az login`, not the panel, adds `--direct` to `cloud deploy` and `cloud logs`.

## [3.0.0-beta.16] — 2026-12-22

Who may read and write each realtime channel is now the app's own rule, a repeated signal is never given to a later
run of its key, and a server of your own deletes the images it no longer needs.

### Fixed

- **A signal sent again by run key is never given to a later run of the key (BLOK-227).** When the run that took it
  had ended and another held the key, the repeated signal was stored again, in the new run. The answer now names
  the run that took it first.

### Added

- **A server of your own deletes the app images no release needs any more (CLOUD-243).** The control plane
  names the images to keep (`keepImages` in the host's config: each app's 10 newest and the one it runs),
  and the agent deletes the others it built or copied, and nameless build leftovers older than a week.
  With a control plane that sends no `keepImages`, it deletes none.
- **The app decides who may use a realtime channel (BLOK-233).** blok.json `"realtime": { "authorize": { "page:":
  "pages/channel@1" } }` gives the channels of a prefix to a node that gets `{ channel, caller }`, only reads, and
  returns `{ read, write }`. It holds for WebSocket, SSE, publish, presence and the list of channels; without a
  rule they stay open as before. New guide: `docs/guides/realtime.md`.

### Upgrade

- An `Idempotency-Key` sent with `POST /__blok/api/keys/:key/signals/:name` counts over every run of that key, not
  one run: a sender that repeats a fixed value (`approve`) for each new run must send a new one per event.

## [3.0.0-beta.15] — 2026-12-22

BLOK Cloud on servers you own: a command or an app's `VOLUME` cannot fill the disk, and apps come back
after a restart even while the control plane is away; `blokctl edge` can serve them
instead of Caddy. It adds host migration 18, applied at the next boot.

### Changed

- **BLOK Cloud's own hosts are served by `blokctl edge`, not Caddy (CLOUD-226).** `blokctl agent run --edge file`
  waits until the edge serves a new config before it stops the instances it replaces, reports a certificate the
  edge cannot serve, and with `--edge-user` runs with an edge that is not root (`--edge-file` and `--edge-socket`
  say where its files are). The default stays `--edge caddy`, so a host already installed changes nothing.
- **A request whose upstream refuses the connection goes to the route's next one**, body included, instead of 502.

### Added

- **A response names the deploy that gave it (CLOUD-241).** With `BLOK_DEPLOY_ID` set, which BLOK Cloud does
  on each release, every response of the app carries `x-blok-deploy`.
- **`edge.json` for a machine with many apps (CLOUD-226).** `"skipBadCerts": true` leaves out a certificate that
  fails its checks and serves the rest, `"retryFor": "5s"` waits for an app that is starting again,
  `"upstreams": []` answers 503, `"responseTimeout"` sets the wait for an answer (a minute before), and
  `POST /reload` on the admin endpoint reads the file at once and says whether it was taken.
- **`blokctl cloud deploy --region <id>` (BLOK-228).** It chooses where a new project runs, among the
  regions the panel lists.

### Fixed

- **`blokctl deploy init --target aws-lambda` writes a function that starts (BLOK-231).** Its template never passed
  a database, and `serve` cannot open SQLite on a function's read-only disk, so it stopped at boot. The
  template now asks for `DatabaseUrl`, keeps two connections per function and answers `/` too. CI runs the image
  under AWS's emulator.
- `fly.toml` of `blokctl deploy init` gives a stopping machine 30 s for the requests still running, not Fly's 5.
- **Two methods of one path may name its parameters differently (BLOK-230).** `GET /p/:project/:id` beside
  `POST /p/:project/:item` passed `blokctl check` and then `serve` panicked at boot. Each route now reads its own names.
- **A cold start on Cloud Run takes about 3 s instead of 10 (BLOK-229).** The `service.yaml` of `blokctl
  deploy init --target cloudrun` left the startup probe at Google's 10 s between tries, so an app that listens
  after 1.5 s waited for the second one. Measured on Cloud Run: 10.6 s before, 2.9 s now.
- **A one-off command can no longer fill a server's disk (CLOUD-232).** On your own hosts,
  `blokctl cloud run` gave a command a writable disk without a limit. The kernel now refuses a file over
  1 GiB, and `blokctl agent` stops a command once all it wrote is past 1 GiB or 200,000 files, with that
  reason in its result. It looks about five times a second, so a fast disk can take some more before the
  stop. A `VOLUME` of the image lives in the command's memory, inside its cap.
- **On Ubuntu, a restarted server no longer loses its apps' images (CLOUD-242).** Ubuntu runs
  `podman image prune` at every boot, which deleted an image copied from another server. The agent now
  names the images it copies, so the app starts from its own disk even with the other server away.
- **An app whose image declares a `VOLUME` can no longer fill a server's disk (CLOUD-233).** On your own
  hosts Podman gave each one a folder on the host's disk with no limit. It now lives in the instance's
  memory, inside its cap. As before, what is written there goes when the instance is replaced.
- **A server that restarts while the control plane is away brings its apps back (CLOUD-228).**
  `blokctl agent` keeps each app's environment and the edge's certificates sealed in
  `/var/lib/blok-agent/saved`, and uses them when the control plane does not answer. `systemd-creds` seals
  them with a key only root on that host can read, and with its TPM when it has one; without a TPM, a copy
  of the whole disk can open them. A copy of another version, or a refusal by the control plane, starts
  nothing.
- **A signal sent again by run key after its run ended is answered as taken (BLOK-225).** `POST
  /__blok/api/keys/:key/signals/:name` and `run/signal@1` with `key` answered 404 when the first answer was lost
  and the run had finished meanwhile; by run id this was fixed in beta.14. It adds host migration 18, an index on
  `blok_run_signals`, applied at the next boot.
- **`BLOK_MAVEN_REPOSITORY` also serves `blokctl deps lock` for Java and Kotlin (BLOK-226).** Only the jars'
  download used it: locking still asked Maven Central, which answers bursts with 429. A file Maven cannot get
  is given up after 50 s instead of 6 minutes.
- An IPv4 client of an edge listening on `[::]` reaches the app as `203.0.113.7` in `X-Forwarded-For`, not as
  `::ffff:203.0.113.7`.
- `blokctl cloud deploy` no longer asks for `centralus` every time: the panel refused a new deploy of a
  project in any other region (BLOK-228).

## [3.0.0-beta.14] — 2026-12-22

BLOK Cloud on servers you own: each app on its own network with its own users, one-off commands, builds
of private repositories and an install that starts from an empty database. Queues with dead letters claim
several jobs per trip to Postgres. It adds no host migration to the project database.

### Security

- **An app on your own hosts reaches the internet and nothing else (CLOUD-207).** `blokctl agent` gives each
  instance its own network and its own range of users: no other app, no port of the host, no mesh, no cloud
  metadata address.

### Changed

- **A queue with `deadLetter` is no longer limited to one claim per round trip to Postgres (CLOUD-221).** A claim
  takes a message for every free slot, and during a backlog each slot claims its own next one. With Postgres
  2.6 ms away, a queue of `concurrency: 16` went from about 340 to 630 jobs/s; on one machine it saves a few percent of
  CPU per job (`docs/benchmarks/queues.md`).

### Fixed

- **A signal sent again after its run ended is answered as taken (BLOK-224).** A sender that lost the 202 (the
  replica died right after storing the signal) and repeated it with the same `Idempotency-Key` got 404 once
  the run had finished; a repeated `run/signal@1` step failed the same way. Holds for signals sent by run id.
- **`blokctl cloud hosts add`, `cloud scale` and `cloud bootstrap` read the panel's real answers (CLOUD-210).**
  They looked for a host's id, an instance's health and an app by name where the panel does not put them.

### Added

- **`blokctl cloud bootstrap` starts from an empty database (CLOUD-210).** `--email` makes the owner's account
  (`BLOK_CLOUD_OWNER_PASSWORD`, or a random password shown once), a one-day API token, and the install's
  `root-key` and `jwt` when the control-plane folder has none. Run again after a failure or Ctrl+C, it goes on
  from the host and the app it made.
- **`blokctl agent` runs one-off commands and builds private repositories (CLOUD-208).** `blokctl cloud run` of
  a project on your own hosts runs in a container of its own there, with the app's image and environment; a
  build fetches with a short token that only reads the project's repository.

## [3.0.0-beta.13] — 2026-12-21

Durable writes that cost fewer trips to the database, an app's own metrics, logs and alerts with no
Prometheus or Loki, `blokctl objects` (S3-compatible object storage), JWT revocation, API keys checked
by the app before a run, budgets of calls per connection, a run journal sealed at rest and the host agent
tested on real servers. It adds no host migration to the project database.

### Changed

- **A route that writes once takes fewer trips to the database (BLOK-218, CORE-13).** A run's first execution no
  longer asks the journal for steps it cannot have run yet, and a step that writes the project
  database records its start together with the results before it, in one statement that does not
  wait for the disk (its own commit does). BLOK's own Postgres pool is now half of
  `BLOK_DB_POOL_MAX` instead of a quarter, so a replica opens up to 2.5 times that number (3 with
  busy queues, as before).

### Fixed

- **A list field sent as `null` stays `null` (BLOK-221).** A body or query field whose schema is
  `["array", "null"]` became `[null]` and the request was refused with 422.
- **`blokctl agent` on real servers (CLOUD-198), tested on Ubuntu 24.04 and Debian 13.** A host keeps its
  `WireGuard` key and gets a route when another joins the mesh; Caddy's admin API is on a Unix socket no app
  reaches; an image built on one host is copied to the others from the mesh; an app or an image build no
  longer reaches the cloud's metadata service, which would hand out the host's identity.
- **`blokctl check` names a field a closed input does not take (CORE-46).** A step's output that always
  carries an extra field, handed whole to an input with `additionalProperties: false`, directly or through a
  sub-workflow's `request.body`, passed the check and failed every run with `invalid_input`.
- **A queued job that ends in failure is logged (CORE-30)** with its queue, id, code and message, or that
  it went to the dead letters; before, `serve --workers` said nothing.
- **An open run keeps its `Idempotency-Key` past `ttl` (CORE-3).** The interim 202 expired with the
  `ttl`, so a retry sent a day into a longer run started a second one. The key is now held until the
  run ends, and `ttl` counts from there.
- **`/ready` covers Node.js, Bun and Python (CORE-12).** A new `interpreters` check needs a live worker
  for each of them that a handler of the project uses, so a replica whose Bun is dead gets no traffic.
- **Retention deletes finished queue jobs and dead leases (CORE-4).** A pass now removes completed
  `blok_dispatch` rows enqueued before the age and `blok_leases` rows past their end.
- **An edge on the same machine no longer opens the origin lock (CLOUD-50).** With `BLOK_ORIGIN_SECRET`
  and an `"edge"` section, every request reached the app from loopback and passed without the secret.
- **`serve` answers its edge until the edge has drained (CLOUD-50)**, so a request that arrives with
  SIGTERM is not refused.
- **`@blok/mail --db smtp` sends over SMTP (BLOK-220).** `@blok/mail` 1.4 ejects a client for it (STARTTLS or
  TLS, login, no package); before, the adapter had no code of its own and never reached a server. SMTP
  takes no idempotency key, so a step that started before in its run fails rather than mail twice.

### Added

- **An app keeps its own metrics, logs and alerts (CLOUD-200, ADR 0031 addendum).** `blokctl obs add
  metrics --backend blok` makes `blokctl serve` and `dev` scrape themselves every 15 s into
  `blok-tsdb`, and `obs add logging --backend blok` keeps the server's lines and what handlers print
  in `blok-logs`, both in `.blok/observability/` (`BLOK_OBSERVABILITY_DIR` puts them on a volume), so
  Studio's dashboards and log panels work with no Prometheus or Loki. Under `--workers` the replica
  holding a lease evaluates `alerts/rules.json` over its metrics and starts the notify workflow for
  each alert. New Studio API: `GET /__blok/api/metrics/query[_range]`, `/logs/search`, `/alerts` and
  `/alerts/silences` (list, create, end). Without `--backend` nothing changes. Each replica keeps its
  own series and lines ([guide](docs/guides/own-observability.md)).
- **`and`, `or` and `unless` in `blok-promql` (CLOUD-200)**, equal to Prometheus 3.5.0's on 1,961
  evaluations; the default `BlokWorkflowErrorRate` rule needs `and`.
- **Revoke a JWT before it expires (BLOK-222).** `jwt/revoke@1` takes a token's `jti`, or the token itself,
  and every route with `auth` refuses it from then on, on every replica. Apps that do not use the node
  look nothing up.
- **An app's own API keys as the caller: `auth.verify` (CORE-48, CORE-49).** `"auth": { "mode": "optional",
  "verify": "keys/verify@1" }`, on an http route or an MCP tool, gives the Bearer token the host does not know
  to a node of the app. The `subject` it returns is `${auth.subject}`, and `rateLimit` and `idempotency` count
  by it; a refused key answers 401 before any run.
- **`rateLimit.shared` (CORE-10).** Counts a caller over every replica, in the project database.
- **The run journal sealed at rest: `BLOK_JOURNAL_KEY` (CORE-11).** With 32 random bytes in base64, a run's input,
  output and caller, its steps' outputs, undos and signals are AES-256-GCM in the database; replay and Studio
  read them as before. `BLOK_JOURNAL_PREVIOUS_KEYS` keeps retired keys for a rotation (ADR 0030).
- **A note when a step writes another database (CORE-1).** `blokctl check` and the boot of `serve` name each
  `db/write@1` bound to a `db` connection: it does not commit with the journal, so make it safe to repeat.
- **A budget of calls per connection: blok.json `budgets` (CORE-14).** `"budgets": { "asaas": { "limit": 25000,
  "per": "12h" } }` counts, in the project database, every call all replicas make with that connection, retries
  included. A call over it is not sent: the step fails with the retryable `rate_limited` (503 over http).
- **Trace sampling: `OTEL_TRACES_SAMPLER` (CORE-2).** `traceidratio` with `OTEL_TRACES_SAMPLER_ARG=0.1` exports
  a tenth of the runs, and every one that failed, was retried or came with a sampled trace. The default still
  exports all.
- **The app's own gauges (CORE-7).** `blok.json` `observability.metrics` turns a query of `queries/` into a
  gauge read at each `/metrics` scrape, read-only.
- **`@blok/mail` 1.3 (CORE-31)** sends the caller's `html`, `text` and `replyTo`, and passes the step's key (or
  `idempotencyKey`) to Resend, so a step that runs again mails nobody twice. The connection takes a `baseUrl`.
- **Exclusive branches may name their steps alike (CORE-28).** Two branches of one `conditions` can both have
  a step `charge`; each reads its own.
- **Webhooks that send the secret itself: `"scheme": "token"` (CORE-16).** `"signature": { "scheme":
  "token", "secret": "ASAAS_WEBHOOK_TOKEN", "header": "asaas-access-token" }` compares the header (after
  an optional `prefix`) in constant time and answers 401 before the run. It signs nothing, so the run
  still reads the event again at its source. For every scheme, `<NAME>_PREVIOUS` in the environment is
  accepted beside the secret, for a rotation with no lost delivery.
- **`idempotency.cookie` and `idempotency.retryOn` (CORE-50, CORE-27).** `"cookie": "sid"` scopes the
  keys of a caller BLOK did not sign in by the session cookie the app sets itself, so a stored answer
  goes to that session only. `"retryOn": ["refund_unavailable"]` frees the key after an error that means
  nothing was done, so the retry runs again; `blokctl check` wants each code in the trigger's `errors`.
- **`blok_http_guards_total{route, outcome}` (CORE-8)** counts what a route's guards answered without a
  new run: `replayed`, `key_in_use`, `key_reused`, `key_missing`, `rate_limited`, `invalid_signature`.
- **Declared error codes are exported at 0 from boot (CORE-36)** in `blok_node_errors_total`, so
  `increase()` sees the first failure of a node.
- **`"effects": ["db.touch"]` (CORE-40)**: a `ctx.sql` write that may be lost or repeated without harm
  (`last_used_at`) and does not make its run durable, so a read route can record it.
- **`blokctl run --db <url>` (CORE-20)** runs a node or workflow once on that database (`DATABASE_URL`
  when absent), journaled like a run of `serve`; so does `blokctl cloud run <app> -- blokctl run ..`.
- **`BLOK_CRONS=off` (CORE-25)** keeps `--workers` (queues, durable runs) without firing crons, for a
  test that runs a sweep itself or a replica that only takes jobs.
- **blok.json `observability.alerts` (CORE-32)**: `"ignoreCodes": ["card_declined"]` leaves business
  codes out of the error-rate alert and `"severity": { "BlokStepRetries": "critical" }` changes a rule's
  severity, kept when `blokctl obs add` writes the rules again.
- **`blokctl objects`: BLOK's own S3-compatible object storage (CLOUD-18, ADR 0049 in the BLOK Cloud
  repository).** `objects serve --data <folder>` speaks the S3 subset apps use: put, get with ranges
  and conditions, head, delete, copy, list, multipart uploads, presigned URLs, SigV4 in headers and
  chunked bodies, `x-amz-checksum-*`. What it does not do answers `501 NotImplemented`. Every 1 MiB
  block carries its BLAKE3 hash and is checked on every read; an upload is synced to disk before it is
  acknowledged. With `--replica zone/name=<folder or http://host:port>` each blob gets 3 copies in
  different zones, acknowledged at 2; reads go on from another copy, and bad or missing copies are
  made again. A weekly scrub reads every copy. Buckets, keys and object metadata live in SQLite or
  Postgres (`--db`). `objects keys` issues access keys limited to buckets or to reading, and
  `objects backup` (beside a running store) and `objects restore` move a store. `@blok/storage --db
  s3` works with it through the connection's `endpoint`. `scripts/s3-parity.sh` runs the same cases,
  boto3, `@blok/storage` and Bun's client on a MinIO fork and on BLOK
  ([guide](docs/guides/objects.md), [benchmark](docs/benchmarks/objects.md)).
- **The edge counts requests per upstream (CLOUD-209).** `blokctl edge`'s `GET /load` lists each
  upstream's requests so far and in flight, and `blokctl agent run --edge file` sends the control plane
  the requests per second of each instance. The `edge.json` that agent writes is now one `blokctl edge`
  accepts. New in `edge.json`: `listen.admin` on a Unix socket (`unix:<path>`), `challenges` (HTTP-01
  answers for certificates issued elsewhere), a route's `redirectHttp`, and an empty `routes` list.
- **The edge in front of `serve` behind a proxy with TLS (CLOUD-50).** `blok.json`
  `"edge": { "behindProxy": true }` puts it on `serve`'s own port, for every host, for an app on BLOK
  Cloud or behind a load balancer.

### Upgrade

- `blokctl check` may now refuse a step that hands an object with an extra field to a closed input. That step
  failed at run time: pass the fields the input takes, or let `data/pick@1` choose them.
- `blokctl run` now uses `DATABASE_URL` when it is set, as `serve` and `migrate` do; unset it (or pass
  `--db .blok/dev.sqlite`) to run on the dev database.
- BLOK's own Postgres pool is half of `BLOK_DB_POOL_MAX`, was a quarter: a replica at the default 10 opens up to
  25 connections. On a small Postgres with many replicas, lower `BLOK_DB_POOL_MAX`.

## [3.0.0-beta.12] — 2026-12-21

BLOK's own edge (`blokctl edge`, `blok.json` `"edge"`: TLS, ACME, routes by host), `ctx.kv`, streams and
a Queues page on the project database, dashboards in Studio without Grafana, `@blok/auth` as an
OpenID Connect provider, SQL rows typed from the database, `blokctl` on Windows, KEDA manifests that
scale on a real cluster, and the BLOK 3 documentation. Read `### Upgrade` before taking it: it adds
host migrations 14 to 17, which run at boot and only add tables and two columns, and `blokctl check`
refuses mistakes it used to miss.

### Changed

- **Queues run about three times as many jobs per second (CLOUD-5).** `serve --workers` on default settings
  went from about 850 to 2,500 jobs/s on the benchmark machine (`docs/benchmarks/queues.md`). BLOK's own
  Postgres pool grows to one connection per queue slot and stream partition, up to
  `BLOK_DB_POOL_MAX`, so a replica with busy queues opens up to 3 times that number instead of 2.25. A job's claim,
  the start of its run and its acknowledgement no longer wait for the disk; the results of its steps and
  the end of its run still do. A new database's queue table gets its statistics within 5 seconds.

### Fixed

- **The KEDA manifests scale on a real cluster (BLOK-44).** `deploy init --target keda` now writes one
  `ScaledObject` for the app, with every trigger in it, since KEDA refuses a second one for the same
  Deployment; HTTP scaling uses the HTTP Add-on's `InterceptorRoute` in place of the deprecated
  `HTTPScaledObject`; the query counts only work that is due (a job for next week no longer keeps a
  replica up) and also running and due durable runs; and the Deployment has no `replicas`, so
  applying it again does not undo KEDA's scaling. `scripts/keda-e2e/run.sh` proves it on kind, in CI.
- **Java and Kotlin apps without Maven packages build their image again (BLOK-219).** `blokctl build
  --out`, which the generated Dockerfile runs, no longer asks for the `deps/` folder that only
  handlers with `uses.packages` have.
- **BLOK runs on Windows (BLOK-42).** Projects open their SQLite files (`sqlite://C:\...` was read
  as a host and a port), tools that ship as `.bat` or `.cmd` are found (`kotlinc`, `mix`,
  `composer`, `az`), and Java and Kotlin nodes get a `;` class path. A Windows job in CI builds
  `blokctl` and takes one app in ten languages through check, test, dev and serve.
- **`blokctl check` finds more mistakes before they run (BLOK-216).** It refuses a path that reads a
  field a step's output does not have, a query-string field the trigger's `"query"` schema does not
  declare and a column the migrated database lacks.
- **`blokctl check` refuses an http path without a leading `/` (BLOK-42)**, which made `serve`
  panic at boot.
- **`blokctl` builds on Windows again (BLOK-42).** `blokctl agent`, which runs a Linux host of BLOK
  Cloud, is left out of the Windows binary.
- **`blokctl cloud verify` accepts workflow tests (BLOK-217).** A `<wf>.test.json` beside its
  workflow no longer makes the folder "not a BLOK app".
- **A refused SQL statement is not retried (BLOK-173).** A syntax error, an unknown column or
  type (SQLSTATE 42), a value the database cannot read and other statement errors fail a durable
  run at once; only a passing failure (connection lost or refused, pool timeout, deadlock or
  serialization victim, SQLite busy or locked, SQLSTATE 08/40/53/57/58) is still retried.
- **A busy database retries the step (BLOK-170).** A `ctx.sql` call that waited out the pool, lost
  its connection or was a deadlock victim fails with `sql_busy`, which the host lets through as a
  retryable error though no contract declares it, so a durable run retries the step instead of
  failing it with an undeclared `sql_error`.
- **`"retries": 0` means never retry (BLOK-179).** A node's contract `retries` of 0 fails the run
  on its first retryable error; leaving `retries` out keeps the default of 5 attempts.
- **`BLOK_RUN_LEASE_MS` (BLOK-177).** `serve`, `dev` and `run` take the lease a replica keeps on
  its durable runs from it (3000 to 3600000 ms, default 30000), so another replica can resume the
  runs of one killed with SIGKILL sooner.
- **The outbound guard works behind a proxy (BLOK-175).** With `HTTP(S)_PROXY` or `ALL_PROXY` set,
  the proxy resolves each name, so `serve` now resolves the host of every `http/request@1` call
  itself first, refuses one that answers with an internal address, and follows redirects hop by
  hop, checking each (credentials dropped when a hop changes host).
- **A long `each` is linear again (BLOK-171).** A durable run looked up each item's step in its
  deferred steps by scanning them all, so 50 000 items took 2.5 times longer per item than 5 000;
  the lookup is now by key (`crates/blok-store-sql/tests/each_scale.rs`, `--ignored`).
- **`blokctl check` refuses sub-workflow chains past 16 nested calls (BLOK-172)**, naming the
  workflow where the chain goes past the limit, instead of the run failing later.

### Added

- **Guide: one Linux server (BLOK-43).** `docs/guides/vps.md` takes an app from a clean Ubuntu or
  Debian to HTTPS with Postgres, a `systemd` service that restarts it, and a nightly backup that is
  restored; CI runs every step on a fresh Ubuntu. The docs site now also serves the edge, OpenID
  provider, query builder and Studio dashboard guides.
- **Three complete example apps (BLOK-5).** `examples/taskhub` (projects and tasks with login, on
  Postgres), `examples/saas-pilot` (the `saas` blueprint, page app included) and
  `examples/polyglot-chain` (one workflow in ten languages) start with `docker compose up --build`,
  and CI checks, tests and uses each one.

- **The origin secret rotates without a refused request (CLOUD-115).** While
  `BLOK_ORIGIN_SECRET_NEXT` is set, `blokctl serve` takes that secret as well as
  `BLOK_ORIGIN_SECRET`: set it on every app, switch the edge to it, then make it the current one.

- **The edge compresses and serves files like Caddy does (CLOUD-47).** `blokctl edge` and the
  `"edge"` section of `blok.json` send text-like responses of 512 bytes or more as brotli or gzip by
  `Accept-Encoding` (`"compress": false` on a route turns it off), and files of a `static` folder
  carry `ETag` and `Last-Modified`, answer `304` and one `Range` per request (`206`, `416`), and are
  streamed instead of read whole into memory.

- **A runbook for the edge, tested (CLOUD-49).** `docs/runbooks/edge.md` covers running it under
  systemd, upgrades without downtime, a crash, backup, restore and renewals that fail; the parity
  suite runs the upgrade under load, `kill -9` and the restore on the real process.

- **`ctx.kv`: a key-value store with TTL, atomic counters and publish (CLOUD-17, ADR 0050 in the
  BLOK Cloud repository).** A node that declares `"effects": ["kv"]` (`["kv.read"]`: `get` only,
  and its runs need no journal) gets `ctx.kv` in Node.js, Bun and Python handlers: `get(key,
  { fresh })`, `set(key, value, { ttlMs })`, `del(key)`, `incr(key, by, { ttlMs })` (atomic; the
  TTL starts with the counter, a fixed window) and `publish(channel, payload)` (Python
  `ctx["kv"].get/set/delete/incr/publish`, `ttl_ms=`). It goes over the same worker call frame as
  `ctx.sql` (`{"call": "kv", "op": ..}`), so the database credential stays in the host. Values
  (JSON, up to 64 KiB) live in the project database's new `blok_kv` table (host migration 15):
  Postgres under `serve`, `.blok/dev.sqlite` in `dev`, so every replica and restart sees them, and
  a write is answered after its commit. Each process caches what `get` read
  (`BLOK_KV_CACHE_ENTRIES`, default 10,000); on Postgres every write sends `NOTIFY blok_kv` in its
  own statement and every replica `LISTEN`s and drops the key, and a replica that loses `LISTEN`
  reads the table until it is back. Counters never come from the cache. `publish` reaches the
  realtime subscribers of `/ws/<channel>` and `/sse/<channel>` on every replica (at most once,
  stored nowhere). Expired keys are swept every minute. `blokctl check` refuses a JS, TS or Python
  handler that calls `ctx.kv` without the effect, and `.blok/node.d.ts` types `ctx.kv`.
  Benchmark against Redis in `docs/benchmarks/kv.md` (`scripts/bench/kv_bench.sh`): from a
  Node.js handler, p99 `get` 0.15 to 0.19 ms from the cache and 0.6 to 0.9 ms from the Postgres
  table, `set` 1.2 to 1.3 ms on Postgres with `synchronous_commit` on (the 1 ms bar is missed
  there) and 0.31 ms on SQLite; Redis 0.07 to 0.08 ms.
- **Dashboards in Studio, without Grafana (CLOUD-12).** `blokctl obs add dashboards --backend blok`
  writes the BLOK overview as `dashboards/blok-overview.json` (the same 16 panels as the Grafana
  one, which stays the default), and Studio draws every `dashboards/*.json` of the app: time
  series, stat, gauge, bar, table, logs, runs and text panels on a 24-column grid, a time range
  picker, auto refresh and variables, querying the metrics backend's Prometheus API
  (`/__blok/api/metrics/query[_range]`) and the logs search. `blok-server` serves the files at
  `GET /__blok/api/dashboards[/:name]`; the format is `schemas/v1/dashboard.schema.json`, copied to
  `.blok/dashboard.schema.json` by `blokctl check` ([guide](docs/guides/studio-dashboards.md)).
- **`blokctl obs import-grafana <file.json>` (CLOUD-13)** converts a Grafana dashboard into that
  format (panels, PromQL targets and legends, grid, rows, units, thresholds, variables); a panel
  type Studio does not draw becomes a text placeholder listed in the warnings. Studio's
  Dashboards page has the same converter under **Import Grafana JSON**.

- **`blok-promql`: PromQL with Prometheus' numbers (CLOUD-11, ADR 0047).** A new crate,
  `crates/blok-promql`, the query side of BLOK's own metrics. It parses and evaluates a subset of
  PromQL (selectors with `= != =~ !~`, range selectors, `offset`, `rate`, `irate`, `increase`,
  `delta`, `idelta`, `histogram_quantile`, `sum`/`avg`/`max`/`min`/`count` with `by`/`without`,
  arithmetic and comparisons between scalars and vectors, one-to-one `on`/`ignoring`) with
  Prometheus 3's semantics: 5 m lookback, staleness markers, `extrapolatedRate` with counter resets
  and the zero floor, `BucketQuantile`, Kahan sums. Anything else is `unsupported_query` (422), never
  a different number. It reads series through a `SeriesSource` trait, answers instant and range
  queries in the Prometheus HTTP API JSON byte for byte, and parses the text exposition of other
  services' `/metrics` with Prometheus' target labels (`job`, `instance`, `exported_*`, `up`,
  staleness markers). 1,702 evaluations equal Prometheus 3.5.0's (`promtool`) within 1e-9 on a
  fixture shaped like BLOK's `/metrics`; `blokctl serve` wires it in a later change.
- **`blok-logs`: log ingest and search (CLOUD-14, BLOK Cloud ADR 0048).** A new crate,
  `crates/blok-logs`, the storage and search library of BLOK's own log store. It ingests NDJSON
  (the lines `blokctl serve` writes on stderr and the BLOK Cloud `http` log drain sends) and
  OTLP/HTTP logs in JSON or protobuf; appends each batch to the team's raw log and `fsync`s it
  before acknowledging; indexes it into one tantivy index per day and team (time, level, app,
  environment, replica, source, trace and run ids, `key=value` labels, the message as full text,
  the whole line stored), skipping on re-index the ingest sequence numbers a day already committed,
  so a crash loses no acknowledged line and indexes none twice; and searches one team by filters,
  time range and text (terms, phrases, `AND`/`OR`/`NOT`, `field:value` on the allowed fields only),
  newest first. Retention in days and a disk cap per team delete the oldest closed day first and
  record each deletion in the team's own logs. HTTP routes and Studio's views come next.
- **Outside services in a run's trace (CLOUD-15).** `blokctl dev` and `serve` take OTLP/HTTP JSON
  spans on `POST /v1/traces` (and `/__blok/otlp/v1/traces`; gzip allowed, protobuf answered 415,
  4 MiB and 1,000 spans per request) and keep them by trace id in `blok_trace_external_spans`
  (host migration 16, aged out with the traces); Studio's run view draws the run's whole trace as
  one tree: BLOK runs, their steps and the outside spans between them. Under `serve` the routes
  answer a `BLOK_OTLP_INGEST_TOKEN` bearer or a `blok:studio` token (ADR 0038 addendum).

- **`blok-router` issues and renews certificates with ACME (CLOUD-43, plan P1-4).**
  `blok_router::acme::AcmeManager` keeps one certificate per configured hostname set from any
  RFC 8555 CA (`AcmeConfig`: directory URL, contact, store directory, domains, challenge kind,
  extra CA roots, backoff). HTTP-01 is answered by the proxy on the plain listener
  (`/.well-known/acme-challenge/<token>`, before routing; other tokens still reach the app) and
  TLS-ALPN-01 by the TLS resolver (ALPN `acme-tls/1` gets a self-signed certificate with the
  `acmeIdentifier` extension and the connection is closed after the handshake), both through a
  `ChallengeStore` trait (`MemoryChallenges` for one process). Certificates are renewed two thirds
  into their lifetime (or now, with `force_renewal`), a failed order is retried with exponential
  backoff and reported in `status()` (names, validity, renewal time, last error), and a new
  certificate is checked, written to the `CertStore` and fsynced before `TlsCerts::replace` swaps it
  in without a restart; open connections keep theirs. The store (`account.key.pem`, one
  `certs/<name>.json` per certificate, `0600` files in `0700` directories) is written with a
  temporary file, fsync, rename and a directory fsync, so `kill -9` loses nothing and a restart
  serves from disk at once. Tested against Pebble with `scripts/edge-pebble-test.sh` (Docker, or Go
  without it; `BLOK_CI_PEBBLE=1` runs it in `scripts/ci-rust-local.sh`). New crates:
  `instant-acme` (Apache-2.0) and `rcgen` (MIT OR Apache-2.0) with their dependencies `pem`,
  `yasna`, `time`, `async-trait` and `httpdate` (MIT, or MIT OR Apache-2.0), all on the `ring` provider;
  `hyper-rustls` and `webpki-roots` were already in the lock file.
- **BLOK's edge in front of apps: `blok.json` `"edge"` and `blokctl edge` (CLOUD-46, plan P1-7).**
  An `"edge": { "domains", "certs", "acme"?, "static"?, "httpsPort"?, "httpPort"?, "listen"?,
  "maxRequestBody"?, "drainTimeout"? }` section makes `blokctl serve` listen on :443 (TLS by SNI)
  and :80 (308 to https, except `/.well-known/acme-challenge/`) in front of its own listener,
  proxied on loopback with `X-Forwarded-Proto: https`. `blokctl edge --config edge.json [--check]`
  serves several apps from one process (`listen` `{ https, http, admin }`, `routes` `[{ hosts,
  upstreams, static?, maxRequestBody? }]`, `certs`, `acme`, `drainTimeout`, `trustedProxies`;
  schema `schemas/v1/edge.schema.json`); it polls the file and its certificate files and swaps
  routes and certificates together, refusing an invalid edit with the reason logged and the old
  table kept. A certificate's hosts default to its own DNS names. `listen.admin` serves `GET
  /status` on loopback (`BLOK_EDGE_ADMIN_TOKEN` guards it with a bearer token elsewhere). Studio
  gets an Edge page (`/__blok/api/edge`: routes, upstream health, certificates and their expiry,
  the last refused file; "the edge is off" without one), and `blokctl check` refuses a bad `edge`
  section (a domain that is not a hostname, an ACME email that is not one, a certificate file
  that is missing or does not parse) and notes a domain no certificate covers. The `acme` section
  is parsed and checked; issuance waits for `blok-router`'s ACME manager (P1-4), and until then
  the edge logs that it is unavailable and serves the files. Guide: `docs/guides/edge.md`.
- **Edge upgrades without downtime (CLOUD-49, lifecycle).** `blok_router::bind_reuseport` binds
  with `SO_REUSEPORT`, so a new edge starts on the ports the old one holds; the new
  `serve_draining`, `serve_tls_draining` and `serve_redirect_draining` stop accepting on
  shutdown, take the connections already queued, close the listener, let every request in flight
  finish (`Connection: close` / `GOAWAY`; an idle connection gets `IDLE_GRACE` for a request on
  its way) and cut what is left after the drain timeout. A test keeps 16 clients sending through
  the edge while a second one starts and the first drains, with zero failed requests.
- **`blok-router` serves a route's static folder** (`RouteOptions::static_dir`): a `GET` or `HEAD`
  for a file in it is answered by the edge before the upstreams (no hidden files, no `..`, no
  link out of the folder); a route with only a folder answers 404 for anything else.
  `Proxy::upstream_resting` tells whether passive health is skipping an upstream.
- **`@blok/auth` as an OpenID Connect provider: one sign-in for all your apps (CLOUD-20, ADR 0054).**
  `blokctl add block @blok/auth --db sql --with provider` serves discovery, JWKS, `/oauth/authorize`
  (code flow, PKCE `S256` required), `/oauth/token` (code, rotating single-use refresh tokens, device
  code), the device grant, userinfo, RP-initiated logout and revocation, with ES256 keys a daily
  cron rotates without signing anyone out. Other BLOK apps sign in through it with `--with oidc`,
  each keeping its own `BLOK_JWT_SECRET`; the provider never makes an account. Clients are added
  with `blokctl run workflows/auth/oauth-client-add@1`; the `oauth` connection holds the issuer and
  the key that seals the private keys. Guide: `docs/guides/oidc-provider.md`; end to end:
  `scripts/oidc-sso/run.sh`.

- **Queues in Studio (CLOUD-6).** Studio's Queues page lists every queue the app holds or consumes,
  with its ready, delayed, in-flight and dead jobs, the age of the oldest ready one and its rate
  (runs of the consuming workflows per minute over the last 5 minutes, from the traces). Selecting
  a queue lists its newest dead letters with the error, attempts and a payload preview (redacted
  like the run API, ADR 0030), and Retry one, Retry selected or Retry all put them back after a
  confirmation, as `blokctl queue retry` does. The server serves `GET /__blok/api/queues`,
  `GET /__blok/api/queues/:queue/dead?limit=N` and `POST /__blok/api/queues/:queue/retry`
  (`{"ids": [..]}` or `{"all": true}`; an id that is not a dead letter of that queue is listed as
  `missing`, never moved), behind Studio's `blok:studio` scope under `serve`.
- **Streams on the host database (CLOUD-8, preview).** `stream/append@1` appends a record to a
  stream at the next offset of its partition (`key` keeps one key in one partition and in order,
  `partition` picks one, `id` defaults to the step so a replay appends nothing; inside a
  `transaction` block it commits with the block). A workflow with `"trigger": { "stream": { "name",
  "group", "partitions"?, "from"?: "earliest" | "latest", "retention"?: { "maxAge", "maxBytes" },
  "compact"? } }` runs once per record under `serve --workers` / `dev --workers`, in offset order
  per partition, one worker per partition across replicas (a lease on the group's offset row);
  the group's offset moves past a record only once its run succeeded, so a failing record runs
  again (backoff up to 10 s) before any later one, and after `kill -9` the record in flight runs
  again as the same run and nothing is lost (`tests/stream_kill_e2e.rs`, SQLite and Postgres).
  Retention by age and by bytes per partition, and compaction by key, are swept every minute.
  `blokctl stream ls` (offset, head, lag, holder and failing record per group and partition),
  `stream tail <stream>` and `stream reset <stream> <group> --earliest | --latest | --to-offset N
  | --to-time T` (replay or skip). Host migration 14 adds `blok_streams`, `blok_stream_heads`,
  `blok_stream_records` and `blok_stream_offsets`, and on Postgres a `NOTIFY blok_wake 'streams'`
  at each append. `.blok/runtime-profile.json` lists the streams.
- **File-segment tier for streams (CLOUD-9, preview).** With `BLOK_STREAM_SEGMENTS_DIR` set,
  `serve --workers` moves each partition's records past `BLOK_STREAM_TIER_KEEP_RECORDS` (10000) or
  older than `BLOK_STREAM_TIER_KEEP_AGE` from the database into append-only segment files
  (`<dir>/<stream>/<partition>/<base offset>.log` + a sparse `.index`; `BLOK_STREAM_SEGMENT_BYTES`,
  64 MiB, per file; a CRC-32 per record; `BLOK_STREAM_FSYNC=always|never|<interval>`). Consumers
  read by offset across segments and database; a crash between the move's append and delete
  leaves no duplicate, and opening a segment cuts it after its last record whose CRC holds.
  Retention deletes whole segments (age, then bytes over both tiers). One process writes a
  directory (lock file). `blokctl stream ls` shows the segments and `stream reset --to-time`
  finds offsets in them. `docs/benchmarks/streams.md` and `scripts/bench/streams_vs_kafka.sh`
  measure it against Kafka 3.9 and Redpanda 25.1.
- **`stream/append-batch@1` (CLOUD-9, preview).** Appends up to 10,000 records to a stream in one
  transaction, all or none, each partition in the batch's order: about 55,000 to 63,000 records/s from one
  producer on Postgres, against about 900/s with one `stream/append@1` per record.
- **Appends to a new stream stay fast (CLOUD-9).** On a stream created after Postgres last
  gathered the table's statistics, the check for a repeated id could read the whole stream for each append; the
  unique index now does it. A repeated id leaves its offset unused, as retention does.
- **`blok-router` terminates TLS, choosing the certificate by SNI (CLOUD-42, plan P1-3).**
  `serve_tls` serves the proxy over `rustls` (TLS 1.3 and 1.2, ring provider) with ALPN `h2` then
  `http/1.1`, and requests go upstream with `X-Forwarded-Proto: https`. Many hostnames share one
  port: `TlsCerts` resolves each handshake's SNI name from a `CertTable` (exact name, then
  `*.parent`, then an optional fallback) behind an `ArcSwap`, so `TlsCerts::replace` swaps the
  whole table at once; new handshakes get the new certificates and open connections keep theirs.
  A certificate enters a table only when its PEM parses, its key matches the leaf, its names cover
  every host it is given for, it is valid now, its extended key usage allows server authentication
  and its chain reaches the leaf's issuer (upload the full chain); otherwise building the table
  fails with the reason (`CertError`) and the table in use stays. `CertEntry::from_files` refuses a
  key file others can read (it must be `0600`). `serve_redirect` answers the plain port with `308`
  to the same host and path on `https`, except ACME HTTP-01 challenges
  (`/.well-known/acme-challenge/`), which go through the proxy. No new crates: `rustls`,
  `tokio-rustls` and `rustls-webpki` were already in the lock file.
- **`blok-router`: the edge's proxy by host (CLOUD-41, plan P1-2).** A new crate,
  `crates/blok-router`, the first piece of BLOK's own edge (ADR 0021 piece 1). It routes each
  request by `Host` (HTTP/2 `:authority`; case, port and a trailing dot ignored) to one of the
  route's upstreams in round robin, skips for a few seconds an upstream that refused a connection,
  passes WebSocket upgrades through as a byte tunnel and streams bodies frame by frame, so an SSE
  event reaches the client as soon as the app writes it. An unknown host gets `421 Misdirected
  Request` unless the table has a fallback route; an upstream that is down gets `502`, one that
  does not answer in time `504`, and a body over the route's limit `413`. It sets
  `X-Forwarded-For` (kept and extended only from a trusted proxy), `-Proto` and `-Host`, and drops
  hop-by-hop headers both ways. Clients speak HTTP/1.1 or HTTP/2 (h2c) on one port. The route table
  sits behind an `ArcSwap`: `Proxy::replace_routes` swaps it whole, so a request sees the old table
  or the new one and requests in flight keep their route. TLS (P1-3), ACME (P1-4) and `edge` in
  `blok.json` (P1-7) come next; nothing from the crate enters the engine.

- **Rows typed from the database** (BLOK-211/212, ADR 0046 as built). `blokctl check` applies the
  project's migrations to a scratch SQLite file (or, with `--db <postgres server>`, to a fresh
  database it drops after) and describes every `queries/<name>.sql` there. A `db/query@1` or
  `db/write@1` step that runs a query by name, on the project's database and with no `output` of
  its own, gets its rows as a closed object of the query's columns, so `${order.rows.0.totl}` is a
  check error; a column the database proves never null is typed (`integer`, `string`, ...), the
  others are any value. `.blok/queries.d.ts` gives TypeScript handlers each query's row
  (`QueryRow<"orders/get">`, nullable columns `T | null`) for `ctx.sql<Row>(..)`. A query the
  database cannot describe stays untyped, and migrations the scratch database refuses (Postgres-only
  SQL without `--db`) skip the typing with a note, never an error.
- **Query rows for compiled handlers** (BLOK-215). `blokctl check` also writes
  `.blok/queries.json` (each query's row as a JSON schema; commit it, since an image builds
  without a database), and a Go, Java, Kotlin, C#, Swift or Dart node whose `effects` name `db` or
  `db.read` gets a row type per query beside its `Input` and `Output` (`queries/orders/get.sql` is
  `OrdersGetRow`, a nullable column optional; Go also gets `DecodeRows[T](res.Rows)`), so a handler
  that reads a column the query does not return fails its build.
- **Guide: your own query builder through `ctx.sql`** (BLOK-213, `docs/guides/query-builders.md`):
  when a builder fits, how it renders text and parameters for `ctx.sql` and never connects, with a
  Kysely node and its test.
- **Connections sealed at rest (BLOK-7).** `blokctl connection seal` encrypts
  `.blok/connections.secret.json` with AES-256-GCM under `BLOK_SECRETS_KEY` (32 bytes, base64)
  or a key file it makes in `~/.blok/keys/` (0600), outside the project; every later save stays
  sealed and `dev`, `run`, `test` and `connection list` open it with that key. A sealed file
  without its key fails to load and says where the key goes. `blokctl connection unseal` writes
  it back as plain JSON.
- **The public folder is served like a CDN edge (CLOUD-44, CLOUD-45).** `blokctl serve` and `dev` compress
  responses with gzip or Brotli when the client accepts them (not small bodies, already encoded ones,
  SSE, `Cache-Control: no-transform`, 204/206/304), and every file under `public/` carries a strong
  `ETag` (answers `If-None-Match` with 304) and `Accept-Ranges: bytes` (one `Range` gets 206, past
  the end 416, an `If-Range` of another version the whole file).

### Upgrade

- A replica with busy queues opens up to 3 times `BLOK_DB_POOL_MAX` Postgres connections (2.25 before,
  CLOUD-5). Near the server's `max_connections`, lower `BLOK_DB_POOL_MAX`.
- `blokctl check` is stricter (BLOK-216, BLOK-172): a typo in a step's output, an undeclared query
  field or a missing SQL column that passed before now fails. Run it before you deploy and fix what
  it names; those paths read nothing or failed at run time.
- Deployed with KEDA: `blokctl upgrade` rewrites `deploy/keda/`. Before applying it, delete the
  objects it replaces (`kubectl delete httpscaledobject/<app>-http scaledobject/<app>-queue`), then
  `kubectl apply -f deploy/keda/`. The HTTP Add-on must be 0.14 or later.
- Apps with `@blok/auth` get migration `blok_auth_3_4.sql` (the provider's tables) on
  `blokctl upgrade`; it only adds tables. `--with provider` is opt-in.

- A node contract with `"retries": 0` used to get 5 attempts; it now gets one. Remove the key to
  keep the old behaviour. A handler that matched `sql_error` to catch a busy database matches
  `sql_busy` too.

### Internal

- **Soak test (BLOK-57).** `scripts/soak` puts two replicas and Postgres under load for hours and
  fails unless memory, connections and latency stay flat and every order ends once.
- **BLOK against NestJS, Laravel, Temporal and Inngest (BLOK-51).** `docs/benchmarks/comparison.md`: the
  same API and the same durable workflow, with throughput, latency, memory and lines of code
  (`bench/compare`).

- **Plane on BLOK against the official Plane, in memory (BLOK-52).** `docs/benchmarks/plane-ram.md`: the
  same web app and work in 184 MiB and 2 containers against 1278 MiB and 12 (`bench/plane-ram`).
- **Releases check the supply chain and ship an SBOM (BLOK-8).** The `Rust Core Release` workflow
  runs `cargo deny check advisories bans licenses sources` before any build, so a known
  vulnerable dependency stops the release, and publishes CycloneDX SBOMs (`blok-cli.cdx.json`,
  `blok-napi.cdx.json`, `blok-pyo3.cdx.json`) with the binaries.

## [3.0.0-beta.11] — 2026-12-21

A large beta: workflow tests and JUnit, `blokctl db seed|reset`, queue model 2 behind `"deadLetter"`
(priority, TTL, backoff, dead letters, `blokctl queue`), Postgres `NOTIFY` wake-ups, `ctx.now` in
every language, `@blok/auth` passkeys, a CI attack suite and many hardening fixes. Read `### Upgrade`
before taking it: it adds host migrations 9 and 10, which run at boot.

### Fixed

- **`blokctl dev` reloads an edited workflow without rebuilding the engine** (BLOK-181). At 3000 workflows a workflow edit rebuilt everything (about 600 ms here); now only the edited files are read again, and only those workflows and the ones that call them (ADR 0035) are checked and get a new plan, so the reload takes about 60 ms at 3000 workflows and 6 ms at 300. Route, queue and tool conflicts are still checked across every workflow, a deleted or renamed file loses its route, and a run already going keeps the plan it started with (ADR 0022). Contract, handler, `schemas/`, `queries/`, `templates/`, `blok.json`, `blok.lock` and connection changes still rebuild the whole engine. `/openapi.json` is written on its first request instead of on every server build. Numbers in [docs/architecture/dev-hot-reload-at-scale.md](docs/architecture/dev-hot-reload-at-scale.md).

- **`blokctl upgrade` no longer breaks a project's own signup route (BLOK-208).** On an app made
  by `blokctl new <app> --blueprint api` with beta.9, the upgrade moved `@blok/auth` to 3.x, whose
  `auth/verify-credentials@1` had gained `totp_required` and `invalid_totp`; the app's
  `workflows/v1/auth/signup/signup.json` (the app's, so the upgrade leaves it) mapped neither, and
  `blokctl check` and `blokctl test` failed. A released contract never gains an error under its
  id now: `@blok/auth` 3.4.0 gives `auth/verify-credentials@1` back its one error
  `invalid_credentials` (a user with two-factor sign-in on is refused there, never let in
  without the code) and adds `auth/verify-credentials@2` (`nodes/v2/auth/verify-credentials/`)
  with `totpCode`, `totp_required` and `invalid_totp`, which the block's `POST /auth/login` and
  a blueprint's sign-in page use. A blueprint's `signup` keeps `@1` (a new user has no second
  factor). A test in `blok-registry` (`released_contracts`) fails when any block node gains an
  error under the same id (`blocks/released-errors.json` records them), and `blokctl upgrade`
  exits non-zero with `upgrade_broke_check` when `blokctl check` passed before it and fails
  after, naming each block node that gained an error and the app's workflows that call it.
  The old-projects e2e test (beta.1 and beta.9 fixtures, BLOK-19) passes with it.

- **An off-site `redirect` answers 400 `invalid_input`, not 500 (BLOK-176).** The target usually
  comes from the request (`?next=//evil.example`), so it is the caller's fault; it is still refused.

- **A step whose output is over the worker protocol's 16 MiB line fails once with `output_too_large`** (BLOK-184), instead of `worker_lost`, which killed the worker and made a durable run retry the step 5 times. The error is not retryable, names the size and the limit in `details` (`bytes`, `limitBytes`) and says to return a reference to stored data instead; the host skips the oversized frame, so the worker and the requests beside it keep running, in every language (Node.js, Bun, Python, Ruby, PHP, Elixir, Go, Rust, Java, Kotlin, C#, Swift, Dart). An input over 16 MiB fails with `input_too_large` before it is sent. The Java and C# workers now write a frame's `id` first, so the host finds it in a frame cut short.

- **Handler workers die with `blokctl serve`/`dev`, even one killed with SIGKILL** (BLOK-182). A worker stuck in an endless loop never read the closed stdin, so it kept a CPU busy as an orphan. On Linux every worker of the 13 languages now starts with `PR_SET_PDEATHSIG = SIGKILL`; elsewhere a worker still exits when its stdin closes. A Go, Java, Kotlin, C# or Elixir worker with a request looping past its timeout (it still answers others) is now killed once its other requests are done, instead of spinning on.
- **A worker hung on a request that timed out takes no new request** (BLOK-183). A Node.js or Bun worker looping in a handler kept receiving requests for 2 s, each failing with `worker_lost` when it was killed. The moment a request on a worker is abandoned (step timeout, client gone), that worker gets no new request until it answers, and the next request goes to another worker, started at once if needed (about 100 ms for Node.js). A worker that takes many requests at once is pinged rather than judged by its silence, so a healthy one whose requests are all slow is no longer killed. `crates/blok-cli/tests/worker_faults_e2e.rs` SIGKILLs a real `serve` under a looping request and checks every worker is gone.
- `serve` on SQLite now says on its `Store:` line what SQLite holds (one connection: about 850 durable runs/s and 2,500 reads/s here, and a durable step that writes holds the connection until it ends, so slow ones run one at a time) and when to move to Postgres (BLOK-54). The trace writer's 10 ms window stays: 0 and 50 ms measured the same; writing run history costs 10-20% on SQLite (BLOK-55). Numbers and the rerunnable `bench/hardening/run.sh` in [docs/performance/hardening-2026-12.md](docs/performance/hardening-2026-12.md).
- **A chain of about 40 nested sub-workflow calls no longer aborts the whole server** with a stack overflow (BLOK-53): the engine stops a chain past 16 nested calls with `workflow_too_deep`, failing that run only, and `blokctl` runs its tokio threads on 8 MiB stacks. `each` over 10,000 items, 5 MB step outputs and 16-deep chains run without errors; the times, memory and journal sizes are in [docs/performance/hardening-2026-12.md](docs/performance/hardening-2026-12.md).
- **`serve` on Postgres no longer starves its own journal behind slow steps** (BLOK-56). A durable step that writes the database holds its transaction's connection while its node runs, and the journal, lease renewals and queues took connections from the same pool: 4 replicas with `BLOK_DB_POOL_MAX=2` and 128 clients on a two-step workflow whose node held 1 s finished **0** runs, every one losing its lease after 25 s. BLOK's own statements now have a pool of their own of a quarter of `BLOK_DB_POOL_MAX` (at least one connection), beside the nodes' read-write and read-only pools of `BLOK_DB_POOL_MAX` each (so a replica opens up to 2.25 × `BLOK_DB_POOL_MAX`, 9 for BLOK Cloud's 4), and `blok_db_pool_*` reports the two read-write pools together. Numbers and limits in [docs/performance/hardening-2026-12.md](docs/performance/hardening-2026-12.md).
- A step that runs past its contract's `timeoutMs` now answers **504 `timeout`** naming the node, like `worker_lost` answers 503, instead of a bare 500 "The server could not complete the request." (BLOK-49). `crates/blok-cli/tests/worker_faults_e2e.rs` kills, loops and crashes Node.js, Bun and Python workers behind a real `blokctl serve` and checks every answer is declared and the next request is served by a fresh worker; the numbers are in [docs/performance/hardening-2026-12.md](docs/performance/hardening-2026-12.md).
- **`blokctl upgrade` never loses an edit to an ejected block** (BLOK-38). A file the app deleted
  or moved is no longer brought back: when the release changed it, its new version goes to
  `.blok/upgrade/<path>` and it is reported as a conflict. An edited file whose eject copy
  (`.blok/blocks-base/`) is missing now conflicts as a whole instead of being replaced by the new
  version. A conflict that leaves a JSON file unparsable no longer stops the upgrade of the
  blocks after it. Every conflict is listed as `CONFLICT <path>`, and `blokctl upgrade` and
  `blokctl upgrade block` exit non-zero (`upgrade_conflicts`) while one is left, with everything
  else already written. An e2e test ejects all 8 blocks at an older release, edits handlers,
  contracts and workflows, deletes, moves and adds files, upgrades, and checks each edit.
- **`blokctl init --force` in another language leaves one starter handler** (BLOK-40): the
  `greet` handler an earlier `init` wrote in another language is removed (one the developer
  edited stays, with a warning). `init --runtimes runtime.go` (or any compiled language) already
  wrote only that language's starter; e2e tests now hold both.
- **`blokctl dev` reloads edits in `schemas/`, `queries/` and `templates/`** (BLOK-39): the engine
  reads them when it is built, but the watcher only looked at `nodes/` and `workflows/`.
- **`blokctl dev` idles at a few % of a core on big projects** (BLOK-39): the watcher's full scan
  now runs at most every 50 times its own duration (250 ms to 2 s), while the 32 files edited
  last are still checked every 250 ms. At 3000 nodes + 3000 workflows idle CPU went from 17 % to
  3 %; at 300 + 300 nothing else changes. Numbers and the benchmark script in
  `docs/architecture/dev-hot-reload-at-scale.md`.
- **`http/request@1` sends each run's own idempotency key.** Its `idempotencyHeader` carried the
  step's name alone (`capture`), the same in every run, so a payment provider that honours the key
  took every run's charge after the first for a repeat: it answered the first charge again and
  charged nothing. The header now carries `<runId>:<step path>`, as `ctx.stepKey` does in
  handlers (found by the BLOK-50 replica kill test).
- **JSON Schema `const` is checked (BLOK-141).** The validator read no `const`, so a `oneOf` of
  `const` branches matched every branch ("matches more than one allowed schema") and a `const`
  held nothing. `const` (null included), `uniqueItems`, `minProperties` and `maxProperties` are
  now checked everywhere a schema is (contracts, `body`/`query` schemas, `validate/schema@1`), and
  `blokctl check` warns, under "Schemas", about any other keyword in a contract (`not`, `if`,
  `patternProperties`, ...), which the host does not check.
- **`"default": null` is a default (BLOK-150).** It was read as no default; an absent field with
  `"default": null` is now filled in with null.
- **An `if` reads a missing path as null (BLOK-143).** `${x.list.0} != null` was true on an empty
  list (a missing value did not equal null) and `${x.list.0.field}` failed the run with
  `workflow_ref`. In a condition, a path that reads nothing (a missing key, an item past a list's
  end, a field under a null) is now equal to `null` and unequal to anything else.
- **`blokctl check` narrows by the `if` in force (BLOK-141, BLOK-145).** A step's `if`, a
  `conditions` branch and the earlier parts of an `&&` prove a path is there (`!= null`, `==` a
  value, an ordering, a bare `${flag}`), so a nullable `${x.id}` passes as a string under
  `${x.id} != null`.
- **A step reads a step its `if` may skip under the same `if` (BLOK-151).** `blokctl check`
  refused every read of such a step but an object `result` key's; it now lets one through where
  the `if` in force implies the skipped step's (the same condition, a stronger `&&`, or a
  `!= null` test of its output), and in any `== null` / `!= null` test.
- **`blokctl check` asks a status only for errors a step can raise (BLOK-144).** A contract can
  name the inputs an error needs, `"errorInputs": { "unknown_timezone": ["timezone"] }`; `time/now`,
  `time/add`, `time/diff` and `time/format` do, so a step that sets no `timezone` no longer needs a
  status for `unknown_timezone` (`db/query` and `db/write` declare their `expect` the same way).
  `blokctl check` refuses an `errorInputs` naming an error or input the contract lacks.
- OTLP traces: each run execution is now a SERVER span, so trace backends list it as a request (Application Insights `requests`), also when no `traceparent` came in; before, such runs showed only as dependencies.

- **A SQLite `BOOLEAN`, `DATE`, `TIME`, `DATETIME` or `TIMESTAMP` column reads back (BLOK-71).**
  `db/query@1`, `db/write@1 ... RETURNING` and `ctx.sql` failed on such a column with "Any driver
  does not support the SQLite type", after the statement ran, as a retryable `store_sql_error`: the
  route answered `202 retrying` forever. sqlx-sqlite 0.9.1 is patched in `crates/vendor/` to read
  them, a `BOOLEAN` answers `true`/`false` on SQLite as on Postgres, and a value the store cannot
  read is no longer retried.
- **`BLOK_CONN_ADMIN__EMAIL` fills connection `admin`, field `email` (BLOK-59).** The alias of a
  `BLOK_CONN_<ALIAS>__<FIELD>` variable matched only in the exact case, so the upper-case names
  deploy tools write filled nothing. The alias now matches in any case (`_` for `-`), an
  all-upper-case field reads in camelCase (`API_KEY` is `apiKey`), the variable joins the fields
  the connections file holds instead of replacing them, and `blokctl doctor` warns about a
  `BLOK_CONN_*` variable no workflow binds.
- **`blokctl node publish` and `node add` print `text/slugify@1 version 1.0.0`, not
  `text/slugify@1@1.0.0` (BLOK-146).** And `blokctl doctor --reuse` no longer says a handler
  "calls an HTTP endpoint itself" for words in its comments ("safe across concurrent requests.")
  or inside other names (`prefetch(`, `forgot(`): `image/transform@1` was flagged for its comment.

- **A retried durable run reads the real cookies (BLOK-148).** The run header stored cookies and
  credential headers already redacted, so a retry or resume of a workflow reading
  `${request.cookies.*}` or `${request.headers.*}` saw `"[REDACTED]"`. The journal now keeps the
  ones the workflow reads while the run is open and redacts them when it ends, as ADR 0030's
  addendum says for the rest of the input; the Studio shows an open run's ones redacted.

- **`ctx.stepStarts` is 1 for one execution only, on Postgres too (BLOK-101).** A worker that lost
  its lease could append its `started` event after the new holder counted the step's starts (the
  fenced insert read a snapshot under READ COMMITTED and locked nothing), so both sent the step's
  effect with `ctx.stepStarts` 1. The fenced `started` and step writes now take a share lock on the
  run's row: a claim waits for them, or they find the generation moved on and answer `lease_lost`.
  Found by the new TLA+ model of durable runs (`verify/tla`, `scripts/verify-tla.sh`).

- **`blokctl dev` and Safari.** Dev on plain `http://localhost` drops `Secure` from the cookies it
  sets (Safari refuses a Secure cookie there, so a page app could not sign in); a
  `SameSite=None` cookie keeps it, and `serve` is unchanged.
- **`serve` after `dev` shows the built client.** `blokctl dev` set aside the client build's
  `.blok-vite.json` and SSR URL when its Vite took over `public/`; stopping it now puts them back.

- **A ready API in every compiled worker (BLOK-92).** Handlers no longer cast `ctx["sql"]` or declare
  their own error type: Go `blok.Sql(ctx, text, p1, p2)`, `blok.SqlBatch`, `blok.NewError`,
  `blok.CtxOf(ctx)` (`import "blokworker/blok"`); Java and Kotlin `Blok.sql(ctx, text, p1, p2)`,
  `Blok.sqlBatch`, `Blok.ctx(ctx)`, `BlokError` (`import blok.Blok;`); Swift `try sql(ctx, text, [p])`,
  `sqlBatch`, `Ctx(ctx)`, `BlokError` (`import Blok`); Dart the same from `package:blok/blok.dart`;
  C# `BlokError` and `BlokCtx.Of(ctx)` beside `Blok.Sql`; Rust `BlokError` (the same type as
  `NodeError`) and a handler may take `ctx: Ctx`; Elixir `Blok.sql(ctx, text, params)`. The ctx types
  carry `stepKey`, `attempt`, `stepStarts`, `connections` and `traceparent`. The API is generated with
  the worker, nothing to install; `blokctl new node` starters use it, and handlers written the older
  way keep working.

- **Every polyglot handler is typed by its contract (BLOK-91).** From the same schema walk as
  `.blok/node.d.ts`, `blokctl check` writes each node's input, output, error codes and connections
  to `.blok/types/<lang>/<domain>/<name>_v<major>/`, and a compiled worker (`blokctl build`, `dev`,
  the `deploy init` image stages) builds them beside the handler, so a handler that reads a field
  its contract does not have fails the build with the compiler's message on its own file. Go
  (`func Execute(input Input, ctx map[string]any) (Output, error)`, `Fail(ErrX, msg)`) and Java
  (`static Output execute(Input input, Map<String, Object> ctx)`, `ErrorCode.X.fail(msg)`) take the
  typed signature or the map one; Kotlin, C# and Swift decode with `Input.from(input)` and Dart with
  `Input.fromJson(input)` (importing `.blok/types/dart/<node>/types.dart`); PHP, Ruby and Elixir get
  PHPStan array shapes, RBS and typespecs. A handler that already declares an `Input` of its own
  builds as before.
- **A page app blueprint signs in and serves its resources as pages.** `blokctl new <app>
  --blueprint saas|internal-tool` now also writes `/login`, `/signup` and `POST /logout` (the session
  in the `blok_session` cookie, `inertia.login` in blok.json, the history cleared on sign-out) and,
  for each resource, the pages `/app/<r>` (a page of rows at a time), `/app/<r>/new` and
  `/app/<r>/:id/edit` with the routes their forms post to, all on the built-in nodes and the
  resource's queries (`workflows/v1/<r>/page-*`, React pages in `client/src/pages/`).
- **A form's text is typed by the `"body"` schema.** `"3"` for an integer is 3, `true`/`false`
  are booleans, and an empty input for a field that is not text counts as left out; a refused page
  form goes back with `The title field is required.` under each field.
- **Precognition.** A request with `Precognition: true` (Inertia's `<Form validate>`, Laravel
  Precognition clients) is checked against the route's `body` schema without running the workflow:
  204 with `Precognition-Success: true`, or 422 with `errors` (only the fields named in
  `Precognition-Validate-Only`, when sent).
- **`encryptHistory` and `clearHistory`.** `"response": { "encryptHistory": true }` keeps a page
  encrypted in the browser's history (blok.json `inertia.encryptHistory` for every page), and
  `"clearHistory": true` (next to a `redirect`, as on a sign-out) clears it on the next page.
- **`rescuedProps`.** A deferred prop whose step fails no longer replaces the page with the error
  page: the page stays, the prop is named in `rescuedProps` (Inertia v3) and the error is logged.
- **The error page renders a 404**, for a path no route or file serves, and gets the shared props
  (`inertia.share`, rendered with the request, `auth` and `env`) like any page.

- **`blokctl cloud deploy` uploads a context ACR can extract from a Mac (CLOUD-105).** The
  upload archive was packed with the system `tar`, so on macOS it could still carry
  `AppleDouble` `._*` files, `.DS_Store` and `LIBARCHIVE.xattr.*` pax records for
  `com.apple.*` attributes, and the ACR build failed to download the context. blokctl now
  writes the `.tar.gz` itself on every host: plain ustar headers (a pax `path` record only for
  a path too long for ustar), no extended attributes, and never a `._*` or `.DS_Store` file.

- **`blokctl cloud deploy --direct` reads older and hand-written install profiles (CLOUD-79,
  CLOUD-80).** A profile written before blokctl read the install from it (only `postgres` and
  `apps`) now fails with "the profile has no azure object" and says how to write it: in a
  well-prado/blok-cloud checkout, `bun scripts/configure.ts azure <profile>`, which keeps the
  stored logins. `azure.environments` takes `alwaysOn` as well as `always_on` (the form Terraform
  writes, as the panel names plans), and the other keys of `azure` their `snake_case` spelling too.
- **JSON Schema `"format"` is checked (BLOK-198).** `email`, `uuid`, `date`, `date-time`, `time`
  and `uri` refuse a value that is not one (`must be an email address`, 422/`invalid_input` like
  any schema error); other formats stay annotations. `email` is the rule `validate/email@1` applies.
- **`@blok/mail` 1.2.0 never loses mail in a file under `serve` (BLOK-199, BLOK-200).** Without an
  `apiKey`, `blokctl serve` fails the step with `mail_not_configured` (503 on `/mail/send`) instead
  of writing `.blok/mail-outbox/` and answering success; `blokctl test` writes nothing to the
  project; `blokctl dev` and `run` still write the outbox. Workers now get `BLOK_MODE` (`serve` or
  `test`) in their environment.
- **`serve --db sqlite:<file>` creates the file (BLOK-202).** A `sqlite:` URL gets `mode=rwc` and
  its folder, like a bare path, unless it sets a mode or is in memory.
- **`blokctl run <workflow> --input` takes the request body (BLOK-203).** `--input '{"name":"x"}'`
  is `${request.body.name}`; an object whose keys are all `body`, `query`, `params`, `headers`,
  `cookies` is still the whole request.

- **`@blok/storage` 1.2.0 signs real S3/R2 URLs and deletes objects (BLOK-197).** The `s3` and
  `r2` presign is an AWS Signature V4 query-presigned PUT (path-style `<endpoint>/<bucket>/<key>`)
  from the `storage` connection's `accessKeyId`, `secretAccessKey`, `bucket` and `region` or
  `endpoint` (`r2`: `accountId`); new `storage/delete-object@1` and `POST /storage/delete` send a
  signed DELETE. Shared code is the module `storage/lib@1`. The `local` adapter stays a signed URL
  for tests (no server takes uploads on it). Upgrade: add those fields to the `storage` connection;
  `secret` alone now fails with `invalid_input` on `s3`/`r2`.
- **A BLOK app verifies another BLOK app's webhooks (BLOK-201).** Webhook signature `"scheme":
  "blok"` checks `@blok/webhooks`' `x-blok-signature: t=<ts>,v1=<hex HMAC(<ts>.<body>)>` (5 minutes
  of skew) and keys `idempotency` on `x-blok-delivery`.

- **`blokctl cloud verify` and `cloud deploy` run `blokctl check` (BLOK-193).** A folder shaped
  like a BLOK app that fails the check is refused with the check's problems, before the cloud
  build would break on it.
- **`blokctl run <workflow>` checks the request like its route (BLOK-194).** The http trigger's
  `query` and `body` schemas type the values and fill their `default`s, as under `dev`/`serve`.
- **Per-step `retries` in TypeScript and Rust workflows (BLOK-178).** `step(node, input, {
  retries: 0 })` and `step(node, Input { .. }).retries(0)` lower to the step's `"retries"`.
- **`auth/issue-session@1` takes a null `userId` or `email` (BLOK-165, @blok/auth 3.1.1).** A
  step can pass both (`${found.id}` may be null) and the node goes by id, else by e-mail.
- **@blok/privacy 1.1.0 (BLOK-166).** `/privacy/export` and erasure fill a map row's `email`
  identifier from @blok/auth's users when the step passed none, so a map that matches by e-mail
  works for the signed-in user's own routes; `privacy/consent-record@1` reads `previous` after its
  insert, so two decisions recorded at once each name the one really before them; new
  `GET /privacy/consents` lists the user's current decision per purpose (`db/query@1`).
- **@blok/webhooks 3.1.0 signs each endpoint with its own secret (BLOK-174).** `webhooks/deliver@1`
  takes `secret`, the endpoint's own signing secret; the connection's secret stays the fallback.

- `blokctl check`: a later `conditions` branch, `else` included, knows every earlier condition failed, so `else` after `if: ${x} == null` reads `${x}` as present; `!(a || b)` proves what `!a` and `!b` prove. A field read through an object that may be null (`${c.customer.id}` with `customer` nullable) may be null too, until a condition proves the object is there (BLOK-180).

### Security

- **A cross-site write that carries `Basic` credentials next to the cookie is refused.** The
  cookie guard left alone any request with `Authorization`, but a browser sends the `Basic`
  credentials it keeps for a site (a staging app behind a password) with another site's form
  post, so the write went through signed in by the cookie. Only a `Bearer` token lifts the
  guard now, and a bearer token that fails no longer falls back to the cookie next to it (401).
- **`http/request@1` refuses internal IPv4 addresses behind the NAT64 prefix** (`64:ff9b::/96`,
  `64:ff9b:1::/48`): on an IPv6-only host with DNS64, `64:ff9b::a00:5` reaches `10.0.0.5`.
- **`@blok/webhooks` 3.0.0 and `@blok/notifications` 4.0.0 refuse IPv4-mapped IPv6 URLs.** URL parsing
  writes `http://[::ffff:169.254.169.254]/` as `[::ffff:a9fe:a9fe]`, which their guard read as a
  public IPv6 address, so the metadata service, loopback and private ranges were reachable from
  a host with IPv6. Mapped, compatible and NAT64 addresses are now read by the IPv4 inside.

### Added

- **Queue model 2, behind `"deadLetter": true` on a queue trigger (CLOUD-4, ADR 0051, preview).**
  Such a queue claims the highest `priority` first (0 to 9) with one `FOR UPDATE SKIP LOCKED`
  statement on Postgres, skips a job past its `ttl` and moves it to the dead letters as `expired`,
  retries a retryable failure after a backoff (`min(2^attempt × 1 s, 5 min)`, jittered) instead of
  at once, and moves a job that fails for good (not retryable, or out of `maxAttempts`) to
  `blok_dispatch_dead` with its error, where it no longer counts as completed. `queue/enqueue@1`
  takes `priority`, `ttl` and `maxAttempts`, and the trigger `maxAttempts`. `blokctl queue ls`
  shows each queue's ready, delayed, running and dead jobs, `blokctl queue dead [<queue>]` lists the
  dead letters and why they died, and `blokctl queue retry <id>... | --all <queue>` puts them back.
  A queue without the flag works exactly as before. Throughput against RabbitMQ quorum queues is
  in `docs/benchmarks/queues.md`: about the same, but the p99 is not there yet.
- **`ctx.now` in every language (BLOK-189).** The fixed clock of BLOK-162 reaches every handler,
  not only Node.js, Bun and Python: Ruby, PHP and Elixir read `ctx["now"]`, and the typed ctx of
  the compiled languages carries it (Go `blok.CtxOf(ctx).Now`, Rust `ctx.now`, Java/Kotlin
  `Blok.ctx(ctx).now()`, C# `BlokCtx.Of(ctx).Now`, Swift and Dart `Ctx(ctx).now`), so a test
  file's `"now"` fixes the time of a node and its properties in any language.
- **An attack suite runs against a real `blokctl serve` in CI** (`crates/blok-cli/tests/attack_e2e.rs`,
  BLOK-37): forged, expired, unsigned, `crit`, `kid`-confused and HS/ES-confused JWTs; SQL
  injection through `db/query@1`, `db/write@1` and `ctx.sql`; path traversal on `public/`, the
  Studio assets and `@blok/storage` presign keys; SSRF through `http/request@1` (literals,
  decimal/hex/octal IPv4, mapped IPv6, NAT64, DNS names and redirects); open redirects and
  header splitting; cross-site cookie writes; oversized, deep and malformed bodies; oversized
  headers, duplicate `Content-Length` and `Transfer-Encoding` smuggling; MCP batch limits. It
  boots one server and takes about 2 seconds.

- **`${request.rawBody}` on http routes (BLOK-142).** A webhook route reads the body's exact bytes
  as text, so a step can check the sender's signature over them (`webhook/verify@1`, the catalog's
  `*/verify-webhook@1`); `${request.body}` still holds the parsed JSON or form fields (Twilio's
  `application/x-www-form-urlencoded` included). It enters the run only when the workflow reads it,
  like `${request.ip}`; a body that is not UTF-8 gets 400 `invalid_request` on such a route; `rawBody`
  is a default redacted key, so Studio, the logs and an ended run's stored input hide it.
  `blokctl check` refuses it where a number is needed or a field is read into it.
- **A step's `"retries"` (BLOK-149).** `"retries": n` on a workflow step lets a durable run retry
  that step's retryable error at most `n` times; `"retries": 0` fails the run at once, so an http
  route answers the error now (an OIDC callback that sets cookies) instead of
  `202 {"status": "retrying"}`. Typed in `.blok/project-workflow.schema.json` (ADR 0028 addendum).

- **`doctor --reuse` no longer calls a block's own `blok_*` tables the queue (BLOK-164).**
  `@blok/ledger`'s post, hold and release nodes were flagged `builtin_queue` because they insert
  into `blok_ledger_*`; only `blok_dispatch` (the queue's table) counts now.
- **`scripts/acr-build.sh` builds the repository's images in ACR from a `git archive` (CLOUD-78).**
  `az acr build` at the repository root walks every folder before it applies `.dockerignore`, so it
  opened `target/` (24 GB) and failed with `[Errno 2] No such file or directory: ./target/release/deps/...`
  while cargo was writing there. The script sends only the files git tracks at a ref:
  `scripts/acr-build.sh <registry> blokctl:<tag> [dockerfile] [ref]`.
- **A blueprint's sign-in page asks for the TOTP code (BLOK-168).** A user with @blok/auth's
  two-factor sign-in on could not sign in through `/login`: the form had no code field and the
  error came back as `errors.totp_required`, which the page never showed. The sign-in workflow
  now passes `totpCode` and sends `totp_required`/`invalid_totp` back as `errors.totpCode`,
  and the page then shows the authenticator code field (email and password kept).
- **An edit page clears an optional field left empty (BLOK-169).** A blueprint's edit form saved
  through the API's `update` query (`COALESCE(:field, field)`), and an empty number or yes/no input
  was dropped from the body, so the old value stayed. The page form's optional fields now admit
  `null`, a form's empty input for a field that is not plain text becomes `null` when its schema
  admits null (`coerce_form_fields`, also for a text field with a `format`, such as a date, and a
  `[type, "null"]` field's text is typed as `type`), and the form saves every field through
  `queries/<r>/save.sql`. The API's `PATCH` still keeps the fields it is not sent.

- **Cron schedules with seconds (CLOUD-39).** A cron trigger's `"schedule"` takes six fields, the
  second first, so a reconciler can run every 10 to 30 s: `"*/15 * * * * *"` fires four times a
  minute. Five-field schedules keep their meaning (second 0). Each tick still runs once across
  replicas, since its lease is keyed by the tick's time in milliseconds, and a replica back from a
  long downtime finds the latest missed tick without walking every second of the gap.

- **`blokctl deploy init --target azure` (CLOUD-71).** For a deploy to Azure Container Apps by
  hand, without BLOK Cloud: the Dockerfile as for the other targets, plus
  `deploy/azure/containerapp.json`, the ARM body of `Microsoft.App/containerApps` (api-version
  2026-07-01) that `blokctl cloud deploy` sends (external ingress on 8080, readiness on `/ready`,
  liveness on `/health`, min/max replicas with an http rule, min 1 when the app has a cron), with
  placeholders for the location, environment, registry and every secret, never a real value; and
  `deploy/azure/README.md` with the `az rest --method put --body @...` command. It is JSON because
  `az containerapp create --yaml` fails with the current API versions.

- **TypeScript and Rust workflows call a workflow as a step (BLOK-96, ADR 0035).**
  `step(workflows.billing.charge, { cents })` in a `.ts` workflow and `workflows::billing::charge`
  in a `.rs` one lower to `workflows/billing/charge@1`, checked against the child's body and result
  like a JSON step. `.blok/workflow.d.ts` gets a typed handle per workflow, and workflow files load
  in rounds, so one may name another whatever their order.

- **Studio draws a run's spans as a tree (BLOK-97).** A Spans tab on the run page nests each
  span under the sub-workflow call it ran inside (`within` = its parent's `path`), so a child
  called twice shows two subtrees that open and close; older spans without them stay at the top.

- **`blokctl check` writes `.blok/runtime-profile.json` (BLOK-138).** Version 1: the triggers the
  app uses, its shortest cron interval, queues, durable waits, realtime, runtimes, pages and SSR,
  for a platform (BLOK Cloud) to pick on-demand, always-on or split. It also warns about a
  synchronous http route (no `wait`) that calls `http/request@1` or an AI node.

- **Workflow tests over HTTP and JUnit reports (BLOK-12, BLOK-14).** A `<wf>.test.json` beside a
  workflow file holds requests (`auth` subject, `body`, `query`, `headers`, `path`) and what the
  app answers (`status`, `headers`, a `body` subset, `sql` rows). `blokctl test` sends each one
  through the app's own router (auth, body schema, idempotency, status map) on a fresh database
  with the file's connections, next to the node tests; `--junit <file>` writes the whole report
  as JUnit XML for CI.

- **`blokctl check` warns about destructive migrations (BLOK-135).** A migration not applied yet
  (not in `.blok/dev.sqlite`, else the newest file) that drops or renames a table or column, changes
  a column type or truncates is a warning (an error under `"verify": "strict"`): the release still
  serving breaks while the new one migrates. Expand/contract instead, or mark the file
  `-- blok:allow-destructive`.
- **`blokctl db seed` and `blokctl db reset [--no-seed]` (BLOK-16).** Seeds are `seeds/*.sql`, run
  in name order after the migrations, each in one transaction; `reset` recreates `.blok/dev.sqlite`.
  Both work on the dev database only and refuse to run while `DATABASE_URL` is set.

- **A fixed clock for node tests and properties (BLOK-162, ADR 0040).** A test file's (or a
  case's) `"now": "2026-01-01T00:00:00Z"` fixes the time every handler reads as `ctx.now`
  (milliseconds; the host clock otherwise) and built-in time nodes use, in `blokctl test` and
  `test --properties`. `auth/totp-challenge@1` gets its properties back on known codes, and
  `auth/issue-session@1`'s memory property now sees outputs.
- **Balanced property inputs (BLOK-164).** A test file's `"balance": { "list": "entries",
  "amount": "amount", "by": "currency" }` makes generated lines sum to zero per group (one input in
  five left as generated), and the shrinker keeps them balanced.
- **`@blok/ledger` 1.1.0 (BLOK-164).** A cron workflow (`workflows/ledger/expire-holds@1`, every
  five minutes) releases holds past their expiry with `time/now@1` + `db/write@1`.
- **`@blok/audit` 1.1.0 (BLOK-163).** Feature `ship` (`--with ship`): `audit/ship@1` sends each
  unsent seal out of the database, to an HTTP store (`Idempotency-Key`) or an S3 bucket (SigV4,
  Object Lock COMPLIANCE) from the `seal-store` connection, on a cron. On Postgres the app role
  loses UPDATE, DELETE and TRUNCATE on `blok_audit_events` (a superuser still bypasses it).
- **Database-only migrations (ADR 0029).** `migrations/NNNN_name.postgres.sql` runs only on
  Postgres and `.sqlite.sql` only on SQLite; on the other database it is recorded as applied.
- **`@blok/auth` 3.1.0 (BLOK-161).** TOTP recovery codes (ten, single use, sign in in place of
  `totpCode`), `POST /auth/totp/recovery-codes`, `POST /auth/totp/disable`, the TOTP secret
  encrypted at rest with the optional `totp-key` connection, `GET /auth/api-keys`, and OpenID
  Connect sign-in (`--with oidc`: `GET /auth/oidc/start`, `GET /auth/oidc/callback`; authorization
  code with PKCE, discovery, id_token checked by `jwt/verify@1` against the provider's JWKS).
  `jwt/verify@1` takes a `jwks` input, and its `key` connection is optional when it is given.
- **`add block --with <feature>` on an ejected block (BLOK-161).** Adds that feature's files by the
  3-way merge of `upgrade block`, with no `--force`, keeping the app's edits and features.
- **`blokctl cloud` drives the panel's API (CLOUD-75).** Signed in (`blokctl cloud login`, or
  `BLOK_CLOUD_TOKEN` + `BLOK_CLOUD_URL`), the CLI now does from the terminal what the panel does:
  `cloud ls` (projects), `cloud deploys [app] [--env <name>]`, `cloud rollback <app> <n>`,
  `cloud promote [app] --to <env> [--n N]`, `cloud env ls|add <name>|rm <name> --yes`,
  `cloud vars ls|set KEY=VALUE..|unset KEY..` (staged like the Settings page and applied on the
  next deploy, or now with `--apply`; `--secret` seals each value for the panel's CLI key before
  it leaves, as `cloud deploy --connections` does), `cloud backups ls|create|restore <backup>|switch <restore>`
  and `cloud open [app] [--env <name>]` (the app's URL and its panel page). Each prints a short
  table, or the panel's JSON with `--json`.

- **`serve` reports its next wake (BLOK-136).** When a scale-to-zero platform sets `BLOK_WAKE_URL`
  and `BLOK_WAKE_TOKEN` (BLOK Cloud does for Hibernate apps), `blokctl serve` sends `POST
  $BLOK_WAKE_URL` with `Authorization: Bearer $BLOK_WAKE_TOKEN` and `{"next_at": "<RFC 3339>"}`
  (or `null` when nothing is scheduled): the soonest durable run retry, resume or `wait` timeout
  and queued job (a delayed job's `run_after_ms`, a pending one at once, a claimed one when its
  lease runs out). It checks every 5 s and sends only when that time changes (always at boot), and
  once more after the `SIGTERM` drain, so the platform wakes the app before the work falls due.
  Crons are left to the platform, which knows the schedule. A hint has a 5 s timeout; a failed one
  is logged as a warning and retried, never stopping a run or `serve`. Without both variables (or
  with `--memory`) nothing changes.

- **`blokctl dev --vm` runs every language (BLOK-154).** Ruby, PHP and Elixir workers now run in the
  VM like Node.js, Bun and Python. A Go, Rust, Swift, Java, Kotlin, C# or Dart worker is built for
  Linux in a VM of the build image `deploy init` uses for that language (one table in `deploy.rs`
  for both), into `.blok/vm/build/<lang>/`, with its locked packages (ADR 0042) installed there;
  hot reload rebuilds it there. Go, Rust, Dart, Java and Kotlin workers then run on the production
  base, C# and Swift on their build image. The host needs none of these toolchains (ADR 0026
  addendum).

- **Test benches on Postgres (BLOK-155).** `blokctl test --db postgres://..` and `blokctl prove --db` (or `BLOK_TEST_DATABASE_URL`): each test file and property check gets a fresh Postgres database on that server, with the migrations applied, dropped afterwards even when a case fails, so a node of an app whose migrations are written for Postgres only (a ledger) can carry tests, properties and a proof. The login needs CREATEDB.

- **Proved nodes (ADR 0043, BLOK-100).** A contract may declare `"proof": { "prover": "lean",
  "spec": "proofs/Split.lean", "theorems": [..] }`. `blokctl prove` checks the Lean 4 spec in a
  fresh folder, accepts each theorem only when it rests on Lean's own axioms (a `sorry` or an axiom
  of the spec's own is refused, and so are `#eval`, `#print` and other commands that could fake the
  verdict), runs the node's properties on its handler, and writes the receipt to `blok.lock`
  `"proofs"`; a spec or theorem list that changed since the receipt needs `--update`. `blokctl
  check` warns when a proved node has no receipt or changed after it.

- **Ruby gems and PHP Composer packages in handlers (ADR 0042, BLOK-157).** A Ruby or PHP node
  lists what it imports in `uses.packages` (`"mustermann": "~> 3.0"`, `"nesbot/carbon": "^3.8"`,
  ranges in the ecosystem's own syntax); `blokctl deps lock` writes `locks/ruby/Gemfile.lock` or
  `locks/php/composer.lock`, and every build installs from it into `.blok/build/<lang>/`
  (`bundle install --standalone` frozen, `composer install --no-dev`), once per lock. The worker
  loads Bundler's standalone setup or `vendor/autoload.php`, so the image needs neither Bundler nor
  Composer at run time. `deploy init` installs them in a `debian:trixie-slim` stage with the final
  image's Ruby (`ruby-dev`, `build-essential` for native extensions) or PHP (Composer from
  `composer:2`); a lock requiring an `ext-*` the PHP lacks fails naming the extension and package.

- **Java and Kotlin handlers use Maven packages (ADR 0042, BLOK-159).** A node lists
  `"uses": { "packages": { "org.apache.commons:commons-lang3": "3.17.0" } }` (`group:artifact`, an
  exact version; ranges, `LATEST` and SNAPSHOTs are refused; `blokctl deps add` without a version
  takes the newest release). `blokctl deps lock` resolves both languages' packages together with
  Maven and writes `locks/jvm/jars.lock`, every jar of the closure with its SHA-256, so a Java and a
  Kotlin node asking for two versions of one artifact are refused. A build fetches exactly those
  jars from `~/.cache/blok/deps/jvm` or Maven Central (`BLOK_MAVEN_REPOSITORY` for a mirror),
  refuses any whose hash differs, compiles with them on the classpath and keeps them in `deps/`
  beside the classes, which `blokctl build --out` and the `deploy init` image carry. Maven is needed
  only to lock; the image's build stage needs only `curl` and the lock.

- **Third-party packages in Go and Rust handlers (ADR 0042, BLOK-156).** A node lists what it
  imports in its contract's `uses.packages` with the ecosystem's own name and version
  (`"github.com/google/uuid": "1.6.0"`, an exact version for Go; `"uuid": "1.11 features=v4"`, a
  Cargo requirement for Rust). `blokctl deps add <node id> <package>[@version]` writes the entry
  (the newest version when none is given) and locks it; `blokctl deps lock [--lang ..]` merges every
  node's packages into the generated worker's manifest, resolves them once with the language's own
  tool (`go mod tidy`, `cargo generate-lockfile`) and writes `locks/<lang>/` (`go.mod` + `go.sum`,
  `Cargo.toml` + `Cargo.lock`, and `packages.json`); `blokctl deps ls` lists them. Every build
  (`dev`, `build`, `test`, `serve`) installs from the lock alone (`go mod download`, `cargo fetch
  --locked`) into `~/.cache/blok/deps/<lang>/` (`BLOK_DEPS_CACHE`), and the lock's bytes enter the
  worker's fingerprint. `blokctl check` fails while a contract and its lock differ ("run `blokctl
  deps lock`"), `serve` refuses to build from a stale lock, and `blokctl dev` relocks by itself; a
  Go handler that imports a module no contract declares fails `deps lock`. The `deploy init`
  Dockerfile downloads the locked packages in each build stage before copying the project, so a
  code change reuses that layer. Other languages follow in their own slices.

- **Elixir handlers use Hex packages (ADR 0042, BLOK-160).** A node declares them in its contract,
  `"uses": { "packages": { "jason": "~> 1.4" } }` (Hex name, Mix requirement), and
  `blokctl deps lock` resolves them with `Mix.install` into `locks/elixir/mix.lock`. The Elixir
  build installs from that lock alone into `.blok/build/elixir/mix` (Hex in `archives/`, downloads
  in `~/.cache/blok/deps/elixir`), and each worker calls `Mix.install(deps, lockfile: ...)` before
  loading handlers, offline. `blokctl build --out` ships the install; the `deploy init` image gets
  a `build-elixir` stage on `debian:trixie-slim` with Debian's Elixir, the same as the final image,
  so the compiled packages load there. With no package declared the worker starts exactly as
  before and the stage builds nothing.

- **Third-party packages in C#, Dart and Swift handlers (ADR 0042, BLOK-158).** `uses.packages`
  and `blokctl deps add|lock|ls` now cover a NuGet id with a version or range (`"Humanizer.Core":
  "2.14.1"`), a pub name with a constraint (`"collection": "^1.19.0"`) and a Swift package URL with
  an exact version and the products the handler imports (`"https://github.com/apple/swift-collections":
  "1.1.4 Collections"`). The lock is `locks/csharp/packages.lock.json`, `locks/dart/pubspec.lock` or
  `locks/swift/Package.resolved`; builds install from it alone (`dotnet restore --locked-mode`,
  `dart pub get --enforce-lockfile`, `--force-resolved-versions`) into
  `~/.cache/blok/deps/<lang>/`. A C# worker targets the framework its lock was made for and rolls
  forward to a newer runtime, so a lock made with one .NET SDK builds in the image's newer one.

- **Formal checks of the core (BLOK-101).** `scripts/verify-tla.sh` model-checks durable runs
  (leases, `started` events, `ctx.stepStarts`, first-write-wins steps) with mutations that must
  fail; `scripts/verify-kani.sh` runs exhaustive cron checks and Kani proofs of property
  arithmetic. Each has a project skill (`.claude/skills/verify-durable-runs`,
  `verify-domain-bounds`).
- **`blokctl dev --vm` runs the Python worker in the VM too** (BLOK-94), like Node.js and Bun: the
  VM's image already had the production image's `python3`, from the same steps, and
  `requirements.txt` now installs there with the image's own pip command into
  `.blok/vm/python/site-packages`, put on the guest's `PYTHONPATH` (installed again only when the
  file changes). Python no longer has to be on the host for `dev --vm`. Ruby, PHP, Elixir and the
  compiled languages still run on the host's toolchains (ADR 0026 addendum).

- **`webhook/sign@1` signs with a secret per endpoint (BLOK-152).** Standard Webhooks gives every
  endpoint its own secret: input `secret` signs with the one the app stored for the endpoint (the
  `key` connection may then be unbound), and `derive: "<endpoint id>"` signs with
  HMAC-SHA256(key, `webhook-endpoint:<endpoint id>`) and answers it as `secret` (`whsec_<base64>`)
  to give that receiver. A step without either signs with the connection's key as before.

- Apps with `@blok/webhooks` or `@blok/notifications`: `blokctl upgrade` takes them to 2.3.1.

- A Swift app with a Dockerfile from an older `deploy init`: run `blokctl upgrade` (or
  `blokctl deploy init` again) to get the trixie Swift stage.

- **Resilience tests in CI** (BLOK-46, BLOK-47, BLOK-48, BLOK-50): Rust Core CI runs real
  `blokctl serve --workers` replicas on a private Postgres: a replica killed with SIGKILL in the
  middle of runs is taken over by the other one, which sends a held keyed call again with the same
  key and never an unkeyed one (`resilience_replica_kill`); `@blok/queue` with replicas killed
  mid-job; durable wake-ups and signals raced for by three replicas; Postgres restarted under load.
  `wakeup_claims` races four store replicas for 400 due wake-ups (each taken once, none lost, the
  dead replica's runs taken again once), and every `blok-store-sql` Postgres test now runs in CI,
  not only `sql_conformance`. `scripts/resilience/run.sh replica` runs the new scenario locally.
- **Catalog node standard in `blokctl check` (ADR 0045, BLOK-72).** A node with a connection
  declares the common error codes (`invalid_input`, `unauthorized`, `forbidden`, `not_found`,
  `conflict`, `provider_rejected`, `quota_exceeded`, `rate_limited`, `upstream_unavailable`,
  `timeout`, `invalid_signature`) or ones prefixed with its provider (`asaas_*`), never a renamed
  common one (`asaas_unreachable`), and keeps `rate_limited` / `upstream_unavailable` retryable.
  `check` warns (`Standard:`); blok.json `"standard": "strict"` fails, `"off"` silences.
- **Family interfaces (ADR 0045, BLOK-73).** The core ships the catalog's 36 interfaces
  (`email/send@1`, `payment/charge@1`, `storage/put@1`, `llm/chat@1`, …); a project adds its own in
  `interfaces/<family>/<verb>@1.json`. A contract's `"implements": "email/send@1"` is checked: the
  node takes what the interface requires, requires nothing it lacks, and answers what it answers. A
  step may name the interface (`"node": "email/send@1"`) and blok.json `"providers": {
  "email/send@1": "resend/send-email@1" }` picks the node, so changing provider is one line; with
  no provider `check` fails with `interface_without_provider` and lists the nodes that implement it.
- **Interfaces in search, Studio and the editor (ADR 0045 addendum, BLOK-204..206).**
  `blokctl node search email` lists `email/send@1  interface` first, with the catalog nodes that
  implement it under it, then the nodes; `--json` adds each node's `implements`. The Studio's node
  library shows "implements email/send@1" and reads BLOK 3's `/__blok/nodes` contracts. The
  workflow editor schema (`.blok/project-workflow.schema.json`) accepts and suggests the interfaces
  the project provides (blok.json `providers` keys and nodes' `implements`).

- Realtime rooms across replicas (BLOK-137): blok.json `"realtime": { "backplane": "postgres" }` sends every event a replica's rooms emit (`/__blok/realtime/publish`, chat and `presence.*`) through the project database's `NOTIFY` and delivers every replica's through `LISTEN`, so a message published on one replica reaches the WebSocket and SSE subscribers of all of them, once. `local` (the default) keeps rooms on their replica; without a Postgres database `postgres` warns and stays local; an event of 8000 bytes or more stays on its replica. The presence roster stays each replica's own. `blok_server::RealtimeBackplane` is the trait another backplane implements (`RealtimeHub::set_backplane` / `receive`). Checked by `resilience_realtime_replicas` (two `serve` replicas on one Postgres) in the CI resilience step.

- ADR 0046 (accepted, BLOK-15; follow-ups BLOK-211..213): raw SQL stays the only way to the database, with no query builder or ORM in core; types for `queries/*.sql` rows are to come from describing them against the migrated database, sqlc-style.

- **`@blok/auth` 3.2.0: OpenID Connect sign-in stops at the second factor (BLOK-190).** The
  callback of a user with TOTP on opens no session: it answers `totpRequired: true` and a
  `pendingToken` from the new `auth/mfa-pending@1` (five minutes, five tries, single use, bound to
  the user; only its SHA-256 is kept, in `blok_auth_mfa_pending`). `POST /auth/mfa/verify` takes it
  with the authenticator code or a recovery code and opens the session with the new
  `auth/mfa-verify@1` (the session `auth/issue-session@1` opens; `invalid_pending` once the token
  expired, was used or ran out of tries; a wrong code keeps it). Before, the callback spent the state and then failed `totp_required`, so such a user
  could not sign in with the provider at all.
- **Several OpenID Connect providers in one app (BLOK-191).** `GET /auth/oidc/start?provider=google`
  signs in with the `oidc` connection's `google.issuer`, `google.clientId`, `google.redirectUri`
  (and the other fields under that name); the state keeps the provider, so the callback trades the
  code with the same one, and answers `provider`. A name the connection does not hold answers 400
  `unknown_provider`. The plain fields stay the default provider; identities stay keyed by
  `(issuer, subject)`.

- **`@blok/auth` 3.3.0: passkeys (WebAuthn, BLOK-188).** `blokctl add block @blok/auth --db sql
  --with passkeys` adds `POST /auth/passkeys/register/options` and `POST /auth/passkeys/register`
  for the signed-in user, `POST /auth/passkeys/login/options` and `POST /auth/passkeys/login`, `GET
  /auth/passkeys` and `DELETE /auth/passkeys/:credentialId`, with the nodes
  `auth/passkey-register-options@1`, `auth/passkey-register@1`, `auth/passkey-login-options@1` and
  `auth/passkey-verify@1` (CBOR, authenticator data and COSE parsed on `node:crypto`, no package;
  ES256, EdDSA, RS256 of 2048 bits or more; attestation `none`; single-use five-minute challenges,
  only their SHA-256 kept; a sign count that does not grow is refused as `possible_clone`). The
  site comes from `BLOK_PUBLIC_WEBAUTHN_RP_ID` and `BLOK_PUBLIC_WEBAUTHN_ORIGINS`, never from the
  request. A passkey sign-in opens the session like the others; a user with TOTP on gets
  `totpRequired: true` and a `pendingToken` for `POST /auth/mfa/verify`, as after an OpenID
  Connect sign-in (ADR 0044 says why).

- **Durable runs and queued jobs wake their workers at once** (CLOUD-36, ADR 0022 as built). The
  run claimer and the queue workers of `serve --workers` / `dev --workers` still poll every
  `--poll-ms`, but now also wake when a signal arrives or a job is queued: in process through
  `Engine::signal`, `queue/enqueue@1` and the dispatch store, and across replicas on Postgres
  through host migration 9, whose triggers `NOTIFY blok_wake` when a run with no holder falls due
  or a row enters `blok_dispatch` (so jobs inserted in plain SQL count too); `serve --workers`
  listens on it. Signal to resume over two replicas: p50 118 ms to 8 ms, p99 920 ms to 14 ms
  (docs/benchmarks/engine-durable.md). `BLOK_PUSH_WAKE=0` goes back to polling only.

- **`run/start@1`: child runs and one run per key** (CLOUD-33, ADR 0022 as built). A step starts
  a workflow as a run of its own, a child of the calling run, with the id `<runId>:<step>`, so a
  replay of the step never starts a second child; `each` with `concurrency` fans out. With
  `"wait": true` (the default) the step suspends the parent until the child ends and answers
  `{ runId, status: "completed", output }`, or fails with `child_failed`; the child's end signals
  the parent (`run.ended:<child>`) and a safety wake-up a minute later reads the child again should
  that signal be lost. With `"wait": false` it answers `{ runId, status }` at once. A `key` an open
  run holds queues the child (`"onBusy": "queue"`, status `queued`, made `running` by the next
  claim once the key is free, oldest first), skips it (`"skip"`) or fails with `run_key_busy`
  (`"fail"`). Host migration 11 adds `blok_runs.parent_run_id` and an index of queued runs.

- **Step deadlines** (CLOUD-34, ADR 0022 as built). A step's `"deadline": "15m"` records, when a
  durable run first reaches the step, the time it is due (host migration 12,
  `blok_run_deadlines`); its end clears it. The run claimer of `serve --workers` / `dev --workers`
  takes overdue deadlines of open runs once per poll, across replicas exactly once each, and logs
  `run.deadline_missed` with a `deadline_missed` run event; a step that ends after missing it
  records `deadline_resolved`. `blokctl check` refuses a deadline that is not a duration.

- **Resumable unwinding, `stuck` runs and abandon** (CLOUD-35, ADR 0022 as built). A durable run
  whose step failed for good is `unwinding` while its undo steps run (host migration 13): a crash
  among them leaves it claimable, and the claim resumes the undos (the finished ones are not run
  again) and never runs the failed step again. An undo that fails no longer ends the run
  `compensated`: the other undos still run, and the run ends `stuck`, its error naming the undo,
  with an `undo_failed` event. `POST /__blok/api/runs/:id/abandon {"reason"}` (and an Abandon
  button on the Studio run page) moves a `stuck` or `failed` run to `abandoned`, recording the
  reason, the Studio principal and the time; any other status answers 409 `run_not_abandonable`.
- **Fault kit: `blokctl test --faults`** (CLOUD-37, ADR 0022 as built). `blokctl test --faults
  <workflow id> --input '{"body":{..}}' [--auth <subject>] [--json]` runs a workflow once cleanly,
  then once per fault on its real nodes and a fresh test database: a crash before and after each
  step with effects, the step delivered twice, the lease lost to another holder, the step failing
  for good, and each undo delivered twice. Each run is resumed the way a claim would, and the
  command fails when a run did not end, ended otherwise than the clean run (status and output
  shape), was run again after it finished, ran a step with effects twice or failed an undo. The
  kit is `blok_engine::testkit` (`FaultKit`, `run_with_faults`, `EngineBuilder::outer_layer`) for
  tests in Rust. `scripts/resilience/run.sh chaos` (also in CI) runs three `serve --workers` on one
  Postgres under timers, signals and fan-outs of child runs while killing one replica with
  `SIGKILL` every 2.5 s: every run completes, none is doubled and every charge happens once.

- **`blokctl test` serves a fake HTTP service for a test file (`"http"`).** A test file lists
  answers, `"http": [{ "method": "POST", "path": "/token", "status": 200, "body": {..} }]`, the
  bench serves them on a loopback port of its own for the file's cases and `--properties`, and
  every `{{http}}` in the file (connections, setup, inputs, the answers) becomes its base URL. A
  node that calls an outside service now reaches an output in its own tests, so its properties
  can be checked on outputs (ADR 0040). `auth/oidc-exchange@1` uses it: three properties (only a
  live sign-in's state gives an output; the answer carries that state's nonce and returnTo; the
  code goes to the provider the sign-in started with, as its client) and cases for a code traded
  and the state spent, the same state twice, a second provider and a token endpoint that refuses
  (BLOK-209), so `blokctl test --properties` no longer lists it as changing state with no property.

### Upgrade

- Host migration 10 (`queue_model_2`) adds nullable or defaulted columns to `blok_dispatch`
  (`priority`, `expires_at_ms`, `max_attempts`, `last_error_json`), the table `blok_dispatch_dead`
  and one partial index. It runs at boot like the others. Every `INSERT` into `blok_dispatch`
  written before still works. Nothing changes for a queue until its trigger sets `"deadLetter": true`.

- **`@blok/auth` sign-in with two-factor codes is `auth/verify-credentials@2` (BLOK-208).**
  `blokctl upgrade` moves the block's own `POST /auth/login` to it. A workflow of your own on
  `@1` keeps working unchanged; it refuses a user who turned TOTP on (`invalid_credentials`),
  so a sign-in route of your own for such users moves to `@2` and maps `totp_required` and
  `invalid_totp`. `blokctl upgrade` now exits non-zero (`upgrade_broke_check`) when it leaves
  `blokctl check` failing on a project it passed.

- **`@blok/webhooks` and `@blok/notifications` 2.3.1 refuse IPv4-mapped IPv6 URLs.** URL parsing
  writes `http://[::ffff:169.254.169.254]/` as `[::ffff:a9fe:a9fe]`, which their guard read as a
  public IPv6 address, so the metadata service, loopback and private ranges were reachable from
  a host with IPv6. Mapped, compatible and NAT64 addresses are now read by the IPv4 inside.
- **Frozen v1 schemas for the files an app is written in (BLOK-21).** `schemas/v1/` publishes the
  JSON Schemas of `blok.json`, a workflow, a node contract and a `<name>.test.json`, each with a
  versioned `$id` (`https://raw.githubusercontent.com/well-prado/blok/main/schemas/v1/<name>.schema.json`)
  and a description on every field. `docs/reference/schemas.md` says what may change in them: a
  minor only adds optional fields, enum values and descriptions, a patch only fixes, anything else
  is v2. `.blok/project-workflow.schema.json` is now the v1 workflow schema with the project's node
  ids, so an editor checks every entry kind (conditions, parallel, fail, wait, transaction) and
  flags a misspelled key. `blokctl init` writes `"$schema"` in `blok.json` (kept when blokctl
  saves it again) and `blokctl new node` in the contract and the starter test.
- **Generated reference pages (BLOK-23).** `docs/reference/cli.md` (every command, from the CLI's
  own definitions) and one page per schema (`blok-json.md`, `workflow.md`, `contract.md`,
  `node-test.md`) are written by `cargo run -p blok-cli --bin blokctl -- reference`; a test fails
  when a committed page or schema is stale, and checks that the schemas accept every file the
  blocks, the standard library and a blueprint app ship.
- **Guides per topic, tested in CI** (Plane BLOK-24). `docs/guides/` holds one guide each for
  auth, the project database (migrations, `ctx.sql`, transactions), queues and crons, mail,
  storage, webhooks, teams, billing, deploy (`keda`, `cloudrun`, `fly`, `aws-lambda`),
  observability, the 13 handler languages and MCP, each with an example that runs. A block
  marked `guide-test` is a shell step and one with `file=<path>` writes that file;
  `crates/blok-cli/tests/guides_e2e.rs` runs every guide's steps in order with the `blokctl`
  just built (starting `dev`/`serve` on a free port and calling the routes), so a guide that
  no longer works fails `cargo test`. The polyglot CI job runs the languages guide with every
  toolchain; elsewhere a language step without its toolchain is skipped.

- **`@blok/notifications` 4.0.0 (ADR 0044, BLOK-86).** Notifications that reach each user on the
  channels they accepted per type: `notifications/send@1` resolves in-app, e-mail, SMS, push and
  chat from the user's choice for the type, then for every type, then the app's default, then the
  block's (in-app and e-mail on), records the notification with one delivery row per channel and
  answers each channel's outcome (idempotent by key, by default the step's `ctx.stepKey`);
  `notifications/preferences@1` reads and writes choices (`GET`/`PUT /notifications/preferences`,
  admins `PUT /notifications/defaults`); `notifications/inbox@1` pages the caller's in-app inbox
  and marks it read (`GET /notifications`, `POST /notifications/read`). `POST /notifications`
  (`workflows/notifications/notify@1`, also callable as a step) hands each accepted channel to
  `workflows/notifications/deliver-<channel>@1`, which renders the message: the app adds the step
  that sends it with its provider and `notifications/record-delivery@1`. No provider is built in.
- **`@blok/privacy` 1.0.0 (ADR 0044, BLOK-85).** LGPD/GDPR data-subject rights:
  `privacy/consent-record@1` (insert-only consent history per subject and purpose),
  `privacy/export@1` (every mapped row of a subject in one JSON document) and `privacy/erase@1`
  (delete, anonymize or keep per table in one transaction, with a receipt in
  `blok_privacy_requests`; idempotent). The app lists its tables in `blok_privacy_map` with its
  own migrations, never from a request; identifiers are checked and quoted, values bound. The erase
  and export workflows append to `@blok/audit` by the subject's SHA-256: add both blocks.
- **`@blok/ledger` 1.0.0 (ADR 0044, BLOK-84).** A double-entry ledger in the project database:
  `ledger/post@1` (lines summing to zero per currency, idempotent by key, optional per-line
  `floor` checked atomically against the available balance), `ledger/balance@1` (balance, held,
  available, `asOf`), `ledger/hold@1`, `ledger/release@1` (release or capture, settles once) and
  `ledger/entries@1` (keyset-paged statement). Balances are always `SUM` of entries. Admin routes
  that move money require an `Idempotency-Key` and are rate limited.
- **`@blok/audit` 1.0.0 (ADR 0044, BLOK-82).** An append-only, hash-chained audit trail:
  `audit/append@1` (gap-free sequence per stream, one write per step), `audit/seal@1` (cron),
  `audit/verify@1` (names the first altered, missing or truncated event) and `audit/query@1`.
- **`@blok/flags` 1.0.0 (ADR 0044, BLOK-83).** Feature flags in the project database:
  `flags/evaluate@1` (rules per subject, team or attribute, then a stable percentage rollout by
  `sha256(key:subject)`), `flags/set@1`, `flags/list@1`.
- **`@blok/auth` 3.0.0 (ADR 0044, BLOK-81, BLOK-58).** `auth/issue-session@1` opens a session (the
  15-minute access token and single-use refresh token of `auth/verify-credentials@1`, same claims
  and `kid`) for a user the workflow already verified, by `userId` or `email`, with
  `createIfMissing` making a passwordless user (`password_hash` `!`). `blokctl add block @blok/auth
  --db sql --with code,magic-link,api-keys,totp` adds sign-in modes as workflows over small nodes
  that own their tables: login by code (`POST /auth/code`, `/auth/code/verify`), magic links
  (`POST /auth/magic-link`, `/auth/magic-link/verify`), API keys (`POST /auth/api-keys`, `DELETE
  /auth/api-keys/:keyId`, `auth/api-key-verify@1`) and TOTP two-factor sign-in (`POST
  /auth/totp/enroll`, `/auth/totp/confirm`), enforced by every sign-in path once confirmed. Codes,
  link tokens and keys are stored only as SHA-256. Delivery of a code or link is the ejected
  `workflows/auth/deliver-code@1` / `deliver-link@1`, which renders the message: add the step
  that sends it.
- **A documentation site that is a BLOK app (BLOK-25):** `docs/site/` serves the docs index,
  getting started, concepts, every guide, the generated reference and the release policies as an
  Inertia page app built from built-in nodes only, plus the v1 schemas at
  `/schemas/v1/<name>.schema.json`. `blokctl reference` also writes its content
  (`docs/site/templates/content/`), and `docs_site_e2e` runs it under a real `blokctl dev`.
- **Versioning and support policy, and an upgrade guide template (BLOK-20)** in `docs/releases/`
  (accepted 2026-12-21).
- **Getting started and concepts pages** (`docs/getting-started.md`, `docs/concepts.md`) and a
  docs index (`docs/README.md`).

- A client that checked for 400 when a route's `"body"` schema refused the request checks for 422
  (and can show `fields.<name>`).

- `blokctl upgrade block @blok/notifications` (3.0.0 to 4.0.0) adds
  `migrations/NNNN_blok_notifications_2.sql` (new tables only: `blok_notifications` keeps every
  row) and the new nodes, workflows and templates; `notifications/dispatch@1` and `POST
  /notifications/send` are unchanged. Apply it (`blokctl migrate up` or the next boot), then add
  each channel's send step in `workflows/v1/notifications/deliver-<channel>/`. The `memory`
  adapter keeps the 3.x files only.
- Run `blokctl upgrade block @blok/<billing|notifications|webhooks|teams>`: it adds the block's
  migration; the next `dev`/`serve` boot (or `blokctl migrate up`) applies it. It creates the tables
  `IF NOT EXISTS`, so tables a 2.x handler already made keep every row.
- `blokctl upgrade block @blok/auth` adds the two migrations (`CREATE TABLE IF NOT EXISTS`: users
  and sessions stay), `auth/issue-session@1`, `auth/verify-credentials@2` and the `auth/lib@1`
  module, and no new route. A workflow of your own that calls `auth/verify-credentials@1` (a
  blueprint's `signup`) needs no edit: `@1` keeps its one error `invalid_credentials` (BLOK-208).
  To let users with two-factor sign-in on through a route of your own, move its step to
  `auth/verify-credentials@2`, pass `totpCode` and map `totp_required` and `invalid_totp` (401).

- `@blok/storage` 1.2.0 on `s3` or `r2`: give the `storage` connection `accessKeyId`,
  `secretAccessKey`, `bucket` and `region` (or `endpoint`; `accountId` for R2), for example
  `blokctl connection add s3 --name storage --field accessKeyId=.. --field secretAccessKey=.. --field bucket=.. --field region=..`.

- Apps with `@blok/auth --with oidc`: `blokctl upgrade` takes it to 3.2.0, which adds the migration
  `blok_auth_3_2.sql` (table `blok_auth_mfa_pending`, column `blok_auth_oidc_states.provider`),
  `auth/mfa-pending@1`, `auth/mfa-verify@1` and `POST /auth/mfa/verify`. A page that reads the callback's answer shows
  the TOTP prompt when `totpRequired` is true and posts `pendingToken` with the code there; the
  callback no longer reads `totpCode`. A second provider: `blokctl connection add oidc --name oidc
  --field google.issuer=https://accounts.google.com --field google.clientId=.. --field
  google.clientSecret=.. --field google.redirectUri=..`, then `/auth/oidc/start?provider=google`.

- `@blok/auth` 3.3.0 adds the migration `blok_auth_3_3.sql` (tables `blok_auth_webauthn_challenges`,
  `blok_auth_passkeys`); `blokctl upgrade` adds it to every app with the block and adds no route.
  To turn passkeys on: `blokctl add block @blok/auth --with passkeys`, then set
  `BLOK_PUBLIC_WEBAUTHN_RP_ID` (the site's domain, e.g. `app.example.com`) and
  `BLOK_PUBLIC_WEBAUTHN_ORIGINS` (comma separated, e.g. `https://app.example.com`; optionally
  `BLOK_PUBLIC_WEBAUTHN_RP_NAME`). Without them the passkey routes answer 500 `not_configured`.

- `@blok/auth` 3.4.0 changes `workflows/v1/auth/code-verify` and `magic-link-verify` (an `mfa`
  step before the session, and an object `result`) and `auth/mfa-pending@1`; `blokctl upgrade`
  merges them and adds `auth/mfa-pending@1`, `auth/mfa-verify@1` and `POST /auth/mfa/verify` to an
  app with the `code` or `magic-link` feature. A login page that posts the code or the link's
  token now shows the TOTP prompt when the answer has `totpRequired: true` and posts
  `pendingToken` with the authenticator code to `POST /auth/mfa/verify`, as after an OpenID
  Connect sign-in; it no longer needs to ask for the authenticator code before the sign-in code.

### Changed

- **An Elixir pool runs one BEAM instead of one per CPU** (BLOK-41). A BEAM already runs each request in its own Erlang process on every CPU, so the extra processes cost about 58 MiB each and served nothing more. In the 13-language deploy image the Elixir pool used 118 → 60 MiB at 2 CPUs and 235 → 62 MiB at 4, with the same or higher throughput, p99 14 → 9 ms and 12 → 8 ms, and Node.js loaded beside it served 20-27% more requests. A crash or a stuck handler that gets the BEAM killed now fails every in-flight Elixir request with the retryable `worker_lost`. The busy-wait flags Elixir workers already pass (`+sbwt none`, …) hold in that image too: BEAM CPU per request −30%, p99 21 → 13 ms, no CPU at idle. Method, tables and `bench/elixir-image/` in [docs/performance/elixir-full-image.md](docs/performance/elixir-full-image.md).

- **GitHub CI runs a handler in all 13 languages.** A new `Polyglot Workers E2E` job of Rust Core
  CI installs every toolchain (Node.js, Bun, Python 3, Ruby, PHP, Elixir, Go, Rust, Swift, Java,
  Kotlin, C#, Dart) and runs the persistent-worker tests on each. Before, a missing toolchain
  printed `skip <lang>` and passed, so a regression in nine of them reached `main` green.
  `BLOK_POLYGLOT_REQUIRE=all` (or a comma list such as `go,java,ruby`) turns that skip into a
  failure naming the language, in `polyglot_e2e`, the worker fault tests and
  `dev_hot_reload_e2e`.
- **`blokctl test --properties` counts outputs apart from declared errors, and a test file can narrow
  the inputs.** A property held only on declared errors (every generated input refused by the node)
  used to pass; it now fails as "never checked on an output", and the report reads "held on 79 outputs
  (121 declared errors, 0 discarded)". A test file's `"generate"` JSON schema replaces the contract's
  `input` schema for the generated inputs, and a test file may hold only `generate` (no `cases`).
  A node whose effects never touch the project database gets no migrations on its test bench, so it
  runs in apps whose migrations are written for Postgres only (ADR 0040, PAG-185).

- **The Swift build stage of `deploy init` is `swift:6.4-trixie`** (was `swift:6.2-bookworm`), the
  Debian release of the final image (`debian:trixie-slim`), so the Swift run-time libraries the image
  copies were built against the same system. Override with `--build-arg SWIFT_IMAGE=...`.

- **Go, Java, Kotlin, C# and Elixir workers take many requests at once (BLOK-93, ADR 0025).** Each
  request runs on its own goroutine, thread (a virtual thread on Java 21+), or BEAM process, and its
  frames carry its id, so a request waiting on `ctx.sql` no longer holds a worker process: one JVM or
  .NET process serves what took a pool of them. Module-level state in those handlers must now be safe
  to share between requests. Python, Ruby, PHP, Swift and Dart still take one at a time.
- **A body its `"body"` schema refuses answers 422, not 400.** The answer stays
  `invalid_request` and now carries `fields`, one message per field (`The name field is required.`),
  which a page app's form shows under each field.

- **Block tables come from migrations (BLOK-58, ADR 0044).** `@blok/billing`, `@blok/notifications`,
  `@blok/webhooks` and `@blok/teams` 3.0.0 eject `migrations/NNNN_blok_<slug>.sql` (numbered after
  the app's own) and their `sql` handlers no longer run `CREATE TABLE`: on Postgres a rolled-back
  first call used to leave the worker believing the table existed. `blokctl run` now applies pending
  migrations first, like `dev` and `serve`. Block sources live as files under
  `crates/blok-registry/blocks/<slug>/`.
- **`@blok/auth`'s tables are migrations** (`migrations/NNNN_blok_auth.sql`,
  `NNNN_blok_auth_3.sql`); its handlers run no DDL any more, so a refused first sign-in inside a
  Postgres transaction no longer leaves the worker without tables (BLOK-58).
- **TypeScript-era architecture documents moved to `docs/history/architecture/` (BLOK-22):** ADRs
  0016 to 0018, the runtime sidecar ADRs, the agent harness program and the observability,
  security, trigger and runtime adapter documents of Blok 1/2. `docs/architecture/` now holds only
  BLOK 3 decisions, indexed in its README.

- `blokctl dev` hot reload wakes on the operating system's file events (inotify, FSEvents, kqueue, ReadDirectoryChangesW through the `notify` crate, CC0-1.0, and its `xxhash-rust`, BSL-1.0, both now allowed in `deny.toml`) instead of polling four times a second: an idle `dev` scans once every 5 s, and the first edit of a file nobody touched before is seen at once even in a project of thousands of files. Where events cannot be had (some network and container mounts) the old poller runs; `BLOK_DEV_WATCH=poll` asks for it (BLOK-195).

- **`@blok/auth` 3.4.0: a sign-in code or magic link of a TOTP user is held, not refused
  (BLOK-210).** `POST /auth/code/verify` and `POST /auth/magic-link/verify` used to spend the code
  or link and then fail with `totp_required` when the user had TOTP on, so the user started over.
  They now end like the OpenID Connect and passkey sign-ins: `auth/mfa-pending@1` holds a TOTP user
  and the answer is `{ totpRequired: true, pendingToken }` for `POST /auth/mfa/verify`; any other
  user gets the session at once, with the fields it always had plus `totpRequired: false` and
  `pendingToken: null`. A client that already sends `totpCode` with the code still gets the session
  in one request. `auth/mfa-pending@1` takes an `email` as well as a `userId` (an e-mail no user
  has yet needs no second factor: the session step makes the user), and the `code` and
  `magic-link` features now ship `auth/mfa-pending@1`, `auth/mfa-verify@1` and `POST
  /auth/mfa/verify` too. `auth/issue-session@1`'s contract is unchanged.

### Internal

- **Projects made by older releases run in every CI build** (BLOK-19).
  `crates/blok-cli/tests/old_projects_e2e.rs` opens the projects in
  `crates/blok-cli/tests/fixtures/old-projects/` (made by the real `blokctl` 3.0.0-beta.1 and
  3.0.0-beta.9) with the `blokctl` being built: `check`, `test`, `upgrade --check` and a `serve`
  that answers their routes, then `upgrade` with no conflict and the same checks on the result.
  `scripts/old-project-fixture.sh <tag> <blueprint|init>` adds the fixture of each new release
  (ADR 0033, "Old projects in CI").
- **The `deploy init` image is tested per language** (BLOK-89). `scripts/deploy-image-e2e/run.sh`
  generates an app with one node per language (all 13), each reading Postgres through `ctx.sql`,
  builds the image `deploy init` writes, serves it against a Postgres container and calls every
  route. The `Deploy Image E2E` workflow runs it weekly and on pull requests that touch
  `deploy.rs`, the worker shims or the script.

## [3.0.0-beta.10] — 2026-12-20

Security hardening for apps on the open internet (SSRF, CSRF on cookie writes, guarded block routes, realtime channel authorization, deployment protection, replayed webhooks refused), the caller's address kept out of runs that never read it, `onError` that waits for a durable step's last attempt, page apps that work end to end, `"body"` schemas on http triggers, 55 more standard library nodes with `blokctl test --builtin`, and `blokctl cloud domains` / `cloud verify` for BLOK Cloud.

### Security

- **`user:` and `tenant:` realtime channels belong to their owner.** Any signed-in caller could
  join, publish to and list any channel. `user:<subject>[:...]` is now that user's alone and
  `tenant:<id>[:...]` that tenant's members' alone (403 `forbidden_channel` for anyone else; an
  operator with `blok:studio` reaches both), and `/__blok/realtime/channels` lists only the
  channels the caller may use. Other channel names stay open to every caller let in.
- **A signed webhook runs once per delivery.** A copy of a signed request an attacker captured
  passed the check again (within 5 minutes for `standard` and `stripe`, at any time for `github`
  and `hmac`, which sign no time). The delivery's id (`webhook-id`, `X-GitHub-Delivery`) or its
  signature is now kept in the idempotency store once its run succeeds, for 7 days: a copy gets
  `200 {"status": "duplicate"}` (`idempotent-replayed: true`) and runs nothing. A delivery that
  failed is not kept, so the provider's retry runs again; one still running answers 409.
- **A write another site sent with the browser's cookie is refused in every app** (403
  `cross_origin_request`), not only in page apps: an API whose clients sign in with the
  `blok_session` cookie could be driven by a page on a sibling subdomain (`SameSite=Lax` lets
  same-site requests carry it). A request with `Authorization` is left alone. The Studio API and
  the operator endpoints refuse the same, and `/__blok/realtime/*` refuses a channel another
  site's page opens with the cookie (cross-site WebSocket hijacking).
- **Behind Cloudflare, `rateLimit` and `${request.ip}` see the caller, not the edge.** The last
  `X-Forwarded-For` entry was a Cloudflare edge address, so every caller that edge served shared
  one bucket (one abuser could lock out a region; spreading over edges evaded the limit). With
  `BLOK_ORIGIN_SECRET` set, a request that carries the edge's secret header is read by its
  `CF-Connecting-IP`; without the secret that header is never trusted. Buckets are still per
  replica.
- **`http/request@1` and webhook deliveries no longer reach the server's own network.** A URL
  that comes from a caller (a webhook endpoint, an avatar) could reach cloud metadata
  (`169.254.169.254`, which hands out the app's managed identity token), loopback or a private
  address. Under `blokctl serve`, `http/request@1` refuses loopback, private, shared (CGNAT),
  link-local and metadata addresses (in the URL, in what DNS answers, and on every redirect)
  with `http_unreachable`, not retried, unless the host is one of the project's services;
  `BLOK_HTTP_ALLOW_PRIVATE=1` opens it again. `@blok/webhooks` (2.3.0) and `@blok/notifications`
  (2.3.0) refuse the same addresses with `invalid_input` (400), metadata always, and no longer
  follow redirects.
- **Ejected blocks no longer act for anyone who calls them.** `POST /mail/send`,
  `/notifications/send` and `/webhooks/deliver` (`@blok/mail`, `@blok/notifications`,
  `@blok/webhooks`) answered an anonymous caller: an open mail relay, and signed webhooks to any
  URL with the app's own secret. They now need a signed-in caller with the role `admin`;
  `/storage/presign` and `/billing/checkout` need a signed-in caller. `/auth/login` and
  `/auth/refresh` (`@blok/auth`) are rate limited to 10 a minute per address.
- **`blokctl serve` closes realtime to anonymous callers.** `/__blok/realtime/*` let anyone read,
  publish to and list every channel. In production it now needs a token (off when the app has no
  `BLOK_JWT_SECRET`); `BLOK_REALTIME_REQUIRE_AUTH=0` opens it again. Channel names are 1 to 128 of
  `A-Z a-z 0-9 - _ . :`, a WebSocket message is at most 64 KiB, and a closed WebSocket no longer
  leaves its room in memory.
- **A redirect with a tab no longer leaves the site.** `/\t/evil.test` passed the local-path
  check, and the browser's URL parser reads it as `//evil.test`.
- **Handler workers no longer inherit the server's secrets.** `BLOK_JWT_SECRET`,
  `BLOK_JWT_PREVIOUS_SECRETS`, `BLOK_CONNECTIONS_JSON`, `BLOK_METRICS_TOKEN`, `BLOK_ORIGIN_SECRET`
  and `BLOK_CLOUD_TOKEN` are removed from their environment, as `DATABASE_URL` already was: a
  handler gets the connections its contract declares, and nothing else.
- **The Inertia flash cookie is signed with a key derived from the JWT secret**, not with the
  secret itself. Flash cookies set before the upgrade (5 minutes at most) are dropped once.
- **An MCP JSON-RPC batch holds at most 32 messages.**

### Added

- **Workflow verification over every path (ADR 0041, BLOK-99).** `blokctl check` walks every path of
  every workflow and warns, naming the path, when a step with an outside effect is followed by a step
  that can end the run with no `undo` (`no-undo`), when a workflow that moves money lacks idempotency
  or a rate limit (`money-guard`), when a `wait` for an event has no timeout (`wait-forever`), and
  when entries follow an unconditional `fail` (`unreachable`). blok.json `"verify": "strict"` makes
  them errors; `"verifyAllow": { "<workflow id>": ["<rule>"] }` accepts one on purpose. Effects named
  `<kind>.read` (`http.read`) count as reads.
- **Node properties, checked on generated inputs (ADR 0040, BLOK-98).** A contract may declare
  `"properties": [{ "name", "holds": "sum(output.postings[*].amount) == input.grossCents", "when"?, "errors"? }]`
  in a small closed expression language. `blokctl test --properties [--seed N] [--cases N]` calls the
  real handler, in any of the 13 languages, on inputs generated from the `input` schema (200, seed 1),
  shrinks a breaking input to the smallest one (`counterexample` in `--json`), and lists the nodes that
  change state but declare no property. `blokctl check` refuses a property that does not parse.
- **Claude Code plugin marketplace.** The repository is now a Claude Code marketplace (`.claude-plugin/marketplace.json`):
  `claude plugin marketplace add well-prado/blok && claude plugin install blok-3@blok` installs the
  `blok-builder` skill.
- **Deployment protection under `serve`.** `BLOK_PROTECTED_HOSTS` (host patterns, `*` wildcard)
  and `BLOK_PROTECTION_SECRET` make those hosts answer only a caller that sends the
  `x-blok-protection-bypass` header (the secret or a signed token), opens a signed link (a
  `?x-blok-protection-bypass=v1.<expiry>.<hmac>` that leaves a 12-hour cookie), or holds that
  cookie. Everyone else gets 401 `deployment_protected`. `/health` and `/ready` stay open, and every
  answer from a protected host carries `X-Robots-Tag: noindex`. Other hosts are untouched. BLOK Cloud
  sets both on Always-on apps, so a deploy's own `---d<n>` URL is private while production stays
  public (CLOUD-140).
- **Cache headers on `public/` files.** A page app's hashed build files (`public/assets/<name>-<hash>.<ext>`,
  as Vite writes them) answer `Cache-Control: public, max-age=31536000, immutable`, so a CDN and the
  browser keep them and an app that scales to zero is not woken for them; every other `public/` file
  answers `no-cache`. `.webp`, `.jpg`, `.gif`, `.woff`, `.txt`, `.map` and `.wasm` get their own
  content types (CLOUD-73).
- **`blokctl cloud verify`: is this folder a BLOK app?** BLOK Cloud deploys only BLOK apps
  (ADR 0039): `blok.json` naming its BLOK 3 release (`"blok": "3.x.y"`), the app and a runtime, at
  least one workflow, and an own Dockerfile only on the BLOK base image starting `blokctl serve`.
  The command prints the verdict (`--json` too) and fails with every rule the folder breaks;
  `blokctl cloud deploy` runs it first and refuses anything else.

- **55 more standard library nodes (batches 2 to 8, BLOK-74..80),** each with its
  `src/nodes/tests/*.test.json` (`blokctl test --builtin`): data (`data/filter`, `pick`, `omit`,
  `merge`, `sort`, `group`, `dedupe`, `diff`, `flatten`, `chunk`, `json/parse`, `json/stringify`,
  `validate/schema`), text (`text/template`, `truncate`, `normalize`, `mask`, `chunk`,
  `markdown/render`, `html/sanitize`, `html/to-text`, `phone/parse`), money in integer minor units
  (`money/format`, `parse`, `allocate`, `apply-fee`, `convert`, `sum`), tokens and signatures with
  keys only from connections (`jwt/sign|verify`, `otp/code`, `otp/totp-setup|totp-verify`,
  `crypto/encrypt|decrypt`, `url/sign|verify`, `webhook/sign|verify` in the Standard Webhooks
  format), files (`csv/parse|write`, `xlsx/read|write`, `qr/generate`, `zip/create`), Brazil
  (`br/pix-payload`, `br/pix-key`, `br/boleto-parse`, `validate/cep`) and six nodes with effect
  `db` on BLOK's own tables, for SQLite and Postgres (`db/claim` with `SKIP LOCKED`,
  `lock/acquire|release`, `limit/check`, `once/claim`, `counter/incr`).

- **`"body"` on an `http` trigger: a JSON schema the request body must fit** (BLOK-103). A body it
  refuses (a `required` field missing, a wrong type, a field it does not list under
  `"additionalProperties": false`) answers 400 `invalid_request` naming the field before any step
  runs, and its `default`s fill what the request left out; it may `$ref` `schemas/<name>.json`
  and is the route's `requestBody` in `/openapi.json`. On a page app, an Inertia form it refuses goes
  back with the message under `errors.<field>`, like a failed run's. Blueprint resources write one
  for create and update, so `POST /projects` without `name` answers `body name: is required`
  instead of the database's `NOT NULL constraint failed: projects.name`.
- **`blokctl test --builtin [<id>...]`** runs the 65 cases the standard library nodes carry, with
  no project (BLOK-105).
- **Every node an `@blok/*` block ejects carries its `<name>.test.json`** (BLOK-104): a case for
  each declared error and for the rows it writes, one set for the project database and one for the
  `memory` adapter. A new app's `blokctl test` passes with no untested node.
- **`blokctl cloud domains`: your own domain on BLOK Cloud, like `vercel domains`.** `add <host>`
  prints the DNS records to create: a CNAME to the app (an A record to the environment's IP for an
  apex such as `example.com`) and a TXT `asuid.<host>`. The panel checks them every few minutes by
  itself, issues a free managed HTTPS certificate and binds it; `verify <host> --wait` checks now and
  follows the domain until it is live, `ls` shows each domain's status and records, `rm` removes one.
  Custom domains need the Always-on plan and a public service.
- **`"response": { "location": "https://.." }` leaves the site.** A payment page or an OAuth
  provider: an Inertia visit gets 409 with `X-Inertia-Location` (its XHR cannot follow a redirect
  to another origin), anything else 302, or 303 after PUT, PATCH or DELETE. `redirect` stays a
  path on this site.
- **blok.json `inertia.login`.** An `auth: required` page route sends a visitor who is not
  signed in there, instead of a raw JSON 401. Without it a refused page renders `errorPage`, or
  plain HTML, like a failed one.
- **`sharedProps` in the page object** (Inertia v3), listing the `inertia.share` props a page
  carries.

### Changed

- **`deploy init` installs JavaScript and Python packages before it copies the project.** The image
  copies `blok.json` and the package manifests (`package.json`, lockfiles, `.npmrc`, `requirements.txt`),
  installs the packages, then copies the project as the user `blok` (`COPY --chown`), so a build with a
  layer cache reinstalls them only when a manifest changes. A project whose install may need its other
  files keeps the old order: npm workspaces, an install script (`preinstall`, `install`, `postinstall`,
  `prepare`), a `file:`/`link:`/`workspace:` package, or a `requirements.txt` line that names another file
  or a local path.

### Fixed

- **Block nodes declare the `invalid_input` they throw.** `billing/record-invoice@1`,
  `storage/presign-upload@1`, `queue/enqueue-job@1`, `mail/send-template@1`,
  `webhooks/deliver@1` and `teams/create@1` refused a bad input with a 500 `unexpected` (an
  undeclared code); now it is a declared error their workflows answer with 400.
- **A step's `onError` waits for the durable run's last attempt.** A retryable error with attempts
  left (a worker lost when the host restarts, a declared retryable code) used to run `onError` first,
  so a handler that records the failure ("mark the deploy failed") ran before the retry that then
  succeeded. `onError` now runs only when the failure is final; a sub-workflow keeps its old behaviour.
- **`blokctl dev` reads the session cookie.** A page app signs in with the `blok_session` cookie;
  dev only read `Authorization: Bearer dev:<id>`, so no page app could log in under `dev`. It now
  takes `dev:<id>` from the cookie too and, with `BLOK_JWT_SECRET` set, the real tokens `serve`
  takes.
- **A form missing fields gets an error under each.** A request missing body fields a step needs
  went back with one `errors.invalid_input`; each missing field now gets `errors.<field>`.
- **A page app's `public/`.** It no longer answers an unknown path with the `index.html` its Vite
  build leaves (the client's dev entry, which renders a blank page): a browser gets a 404. No app
  serves hidden files (`.blok-ssr-url`, `.vite/`) from `public/` any more, `.well-known/` aside.
- **`${request.body.x} == null` no longer types the field as null**, which made `blokctl check`
  refuse a guard followed by a step that needs the field.
- **SSR pages hydrate.** `blokctl add spa` writes `createInertiaApp({})` with no `setup`, so
  Inertia hydrates a page the server rendered instead of rendering it again. Stopping `blokctl dev`
  also drops the SSR URL Vite wrote, so a later `serve` does not post pages to a Vite that is gone.
- **A run's input holds the caller's address only when its workflow reads `${request.ip}`.** Since
  beta.9 every http run carried `request.ip`, so the journal (`blok_runs.input_json`) kept the
  visitor's IP on routes that never asked for it, against an app's own rule of keeping none
  (Hybrid Pay's beacons). Now a route whose workflow names `request.ip` nowhere gets no `ip`.

### Upgrade

- **BLOK Cloud deploys only BLOK apps.** If `blokctl cloud verify` says `blok.json` does not name its
  BLOK 3 release, run `blokctl upgrade` (it writes `"blok"`). An own Dockerfile must build on
  `ARG BLOKCTL_IMAGE` / `FROM ${BLOKCTL_IMAGE}` and end with `ENTRYPOINT ["blokctl", "serve", ...]`,
  or be deleted so the build generates one.

- Host migration 8 creates `blok_locks`, `blok_limits`, `blok_once` and `blok_counters` at the
  next `serve`/`dev` boot; nothing to do. Before writing a node, look in the standard library
  list again (`blokctl doctor --reuse` points at it).

- `http/request@1` steps that call another host of your own network by address under `serve`
  name it as a service (`blok.json` `services`, `BLOK_SERVICE_<NAME>_URL`) or set
  `BLOK_HTTP_ALLOW_PRIVATE=1`. A local webhook receiver in dev needs the `webhooks` connection
  field `allowPrivate=true` (or `BLOK_HTTP_ALLOW_PRIVATE=1`).
- A Dockerfile written by an earlier `deploy init` keeps its order; `blokctl upgrade` renders the new one.
- A page app whose login page sets a session cookie can add `"inertia": { "login": "/login" }` to
  blok.json, and use `"response": { "location": .. }` for a redirect off the site.
- An app made with `blokctl add spa` and SSR (`client/src/ssr.tsx`) hydrates once
  `client/src/main.tsx` is `void createInertiaApp({});` (no `setup`).

- Run `blokctl upgrade` to take the guarded block routes (auth 2.4.0, billing 2.2.0,
  notifications 2.2.0, storage 1.1.0, mail 1.1.0, webhooks 2.2.0). A client that called
  `/mail/send`, `/notifications/send` or `/webhooks/deliver` without a token now gets 401: call
  the node from a workflow of your own (a queue job, a route with its own auth) instead, as
  Hybrid Pay does for mail.
- An app whose browser clients use `/__blok/realtime/*` without a token sets
  `BLOK_REALTIME_REQUIRE_AUTH=0`, or passes the session token (`?token=` or `Authorization`).
- A handler that read `BLOK_CONNECTIONS_JSON` or `BLOK_JWT_SECRET` from its environment declares
  the connection in its contract and reads `ctx.connections` instead.
- `blokctl upgrade` also brings each ejected block node its `<name>.test.json`; run
  `blokctl test` after it (queue 2.2.0, teams 2.2.0 and the versions above).

## [3.0.0-beta.9] — 2026-12-19

Node catalog release: BLOK 3 ships a standard library of 18 built-in nodes, a catalog of single
tested nodes (`blokctl node search/add/publish`), tests inside every node (`blokctl test`), node
isolation, the reuse lint, blueprints for whole systems, a workflow as a step, projects of services
with one trace across them, and `blokctl upgrade` to take a release. BLOK Cloud deploys like Vercel:
sign in once, deploy a folder, and every push to its GitHub repository deploys it again.
`blokctl serve` now closes `/metrics` and `/openapi.json` and sends security headers.

### Security

- **`blokctl serve` closes `/metrics` and `/openapi.json` to the internet.** Both map the whole
  app (every route, every counter). In production they now answer only a token with the scope
  `blok:studio`; `/metrics` also takes `Authorization: Bearer $BLOK_METRICS_TOKEN` for a
  Prometheus scraper. `BLOK_PUBLIC_OPENAPI=1` keeps `/openapi.json` public for an API whose docs
  are meant to be read. `blokctl dev` is unchanged.
- **`blokctl serve` adds security headers** to every response that sets none of its own:
  `X-Content-Type-Options: nosniff`, `X-Frame-Options: SAMEORIGIN`,
  `Referrer-Policy: strict-origin-when-cross-origin` and
  `Strict-Transport-Security: max-age=31536000; includeSubDomains`. A route's own header, or
  blok.json `defaults.response.headers`, wins.
- **`BLOK_ORIGIN_SECRET`: an app behind an edge answers only through it.** With the variable set,
  `blokctl serve` and `dev` answer 403 `forbidden_origin` to any request that does not carry the
  header `x-blok-origin` with that value (a Cloudflare Transform Rule adds it), except `/health`,
  `/ready`, `/metrics` (which guards itself) and requests from the same machine. The header is
  removed before a workflow sees it. An IP allowlist alone does not do this: every Cloudflare
  account leaves from the same addresses.

### Added

- **`blokctl upgrade`** (ADR 0033): one command moves a project to the newest release. It installs
  the newest `blokctl` (SHA-256 checked, `--to <version>` for another), then upgrades the project
  with it: the notes of every release since the one `blok.json` names (`"blok"`, now written by
  `init` and `upgrade`), the ejected `@blok/*` blocks and catalog connectors, `AGENTS.md`,
  `CLAUDE.md` and the `deploy init` files (3-way merged with your edits), the `@blokjs/*` packages,
  then `blokctl check`. `--check` shows it all and writes nothing; `--no-self` keeps this binary.
- **`blokctl doctor` says when a project is on another BLOK release than the binary.**
- **`blokctl doctor --reuse [--json]`, the reuse lint.** It reads every custom node (contract and
  handler) and says which ones a built-in node (`db/query@1`, `db/write@1`, `http/request@1`,
  `queue/enqueue@1`, `render/template@1`, `data/map@1`), an `@blok/*` block or a catalog connector
  already covers, which duplicate another node, and which pack several operations behind an `op`
  input; it prints how many workflow steps run ready-made nodes. A node answers in its contract,
  `"reuse": { "checked": [..], "why": ".." }`; the lint fails while a finding has no `why`.
  `blokctl new node` writes that key empty, so a new node fails until its author says why nothing
  that exists fits. The agent rules (AGENTS.md, CLAUDE.md, the `blok-builder` skill, the `blok-3`
  plugin and the files `blokctl init` writes) now ask "does this already exist?" before every node.
- **Node isolation: `uses` in the contract, checked by `blokctl check`.** A contract declares what
  its code reaches outside its folder, `"uses": { "modules": ["orders/lib@1"], "packages": { "zod": "^3" } }`,
  and code shared by several nodes becomes a module: a folder under `nodes/` or `lib/` with a
  `module.json` (`{ "id": "orders/lib@1" }`). `blokctl check` reads the handlers of every language
  and warns about each import that leaves the node folder undeclared (`../../lib`, a path alias,
  `sys.path`, an undeclared package); `blok.json` `"isolation": "strict"` makes them errors and
  `"off"` skips the scan. A node folder plus what it lists can be copied into another project
  ([node isolation](docs/architecture/node-isolation.md)).
- **Every node carries its own tests: `<name>.test.json` and `blokctl test`.** A node folder now holds
  its contract, its handler and a test file of cases (`input`, then `expect.output` matched as a
  subset, `expect.error` a declared code, or `expect.sql` rows read afterwards), with fake
  `connections` and SQL `setup`. `blokctl test [<node id or path>...] [--json]` runs each file on a
  fresh SQLite database with the app's migrations, calling the node directly in its own language's
  worker, so one runner covers all 13 languages; it never reads `.blok/connections.secret.json`,
  fails with `node_tests_failed` when a case fails, and lists the nodes without a test.
  `blokctl new node` and `blokctl init` write a starter test.
- **A catalog of single nodes.** `blokctl node search <words> [--json]` finds any node of the BLOK
  catalog, published alone or as one of a connector's; `blokctl node add <family>/<name>@<major>`
  ejects just that node into `nodes/v<major>/<family>/<name>/` (a connector's node brings its `lib/`
  helpers), tracked in `blocks/node-<family>-<name>.block.json` and pinned in `blok.lock` under the
  new `nodes` map; `node upgrade` merges a new version over the app's edits and `node remove` keeps
  what it changed. `blokctl node publish <id> --to <catalog checkout>` shares one of the app's nodes
  as a pack (`nodes/<family>/<name>/` with `node.json`, `README.md`, `CHANGELOG.md`), refusing with
  every reason a node that is not closed, declared, tested and self-contained, and rewrites the
  catalog's `index.json` and `NODES.md`, the page agents and the Brain read. `catalog search` lists
  published nodes too.
- **Blueprints: a whole system in one command** (ADR 0034). `blokctl new <app> --blueprint <name>`
  creates the app and adds every part a blueprint names: `@blok` blocks, catalog connectors and
  recipes, CRUD `resources` (a migration, named queries, a row schema and five routes per entity on
  the built-in `db/query@1` and `db/write@1`, each user seeing only their rows, ids from
  `id/uuid@1` version 7, lists paged 50 at a time by `data/cursor@1` and `data/page@1` as
  `{items, hasMore, nextCursor}`), files of its own, the
  page app, observability and deploy files; then it runs `blokctl check` and pins the blueprint in
  `blok.lock`. Four ship in the binary (`api`, `saas`, `internal-tool`, `event-pipeline`), a catalog
  adds its own with `--from`, and `blokctl blueprints list|show` tell them apart.
- **A project of services, traced end to end (ADR 0038).** A root `blok.json` lists its services
  (`"services": { "payments": { "path": "services/payments" } }`); `blokctl check` checks each one,
  `blokctl dev` runs them all, one port each, and `blokctl cloud deploy` publishes one app per service,
  with a public URL only for `"public": true` ones. `http/request@1` calls a service by name
  (`"service": "payments", "path": "/charges"`, from `BLOK_SERVICE_PAYMENTS_URL` or the service's
  `url`) and sends the run's `traceparent` on every request, so the service called lands in the
  caller's trace as a child of its run. Handlers read it as `ctx.traceparent`.
- **`BLOK_OBSERVABILITY=metrics,tracing`** turns observability modules on from the environment, and
  `OTEL_SERVICE_NAME` names the service in traces and logs: how BLOK Cloud traces every app it runs.
- **`${request.ip}`: the caller's address on an http route (CORE-37).** The address `rateLimit`
  picks (the peer, or behind a proxy on a private network the last `X-Forwarded-For` entry), as
  text, an IPv6 address whole rather than its /64. `blokctl check` refuses it on a cron, queue or
  MCP workflow and where a number or object is needed; `Request` in `.blok/workflow.d.ts` has `ip`.
- **A standard library of 18 built-in nodes**, so a project composes them instead of writing the same
  handler again (the ones Hybrid Pay and Blok Forge wrote by hand most): `id/uuid@1`,
  `crypto/hash@1`, `crypto/hmac@1`, `crypto/hmac-verify@1`, `crypto/random@1`, `password/hash@1`,
  `password/verify@1` (scrypt, the `@blok/auth` format), `time/now@1`, `time/add@1`,
  `time/diff@1`, `time/format@1`, `encode/base64@1`, `url/build@1`, `text/slug@1`,
  `validate/email@1`, `validate/br-document@1` (CPF and CNPJ, the alphanumeric CNPJ included),
  `data/cursor@1` and `data/page@1`. None has an effect; each ships its cases in
  `crates/blok-engine/src/nodes/tests/<domain>.<name>.test.json`, run by `cargo test`.
- **A workflow as a step of another workflow (ADR 0035).** A step whose `node` is a workflow id
  (`{ "name": "pay", "node": "workflows/billing/charge@1", "inputs": {..}, "output": {..} }`) runs
  that workflow inside the run: typed by its `output`, journaled and resumed with its parent, its
  `undo` steps compensated by the parent, and traced as a child of the calling step.
- **`BLOK_CLOUD_TOKEN` for CI, and `blokctl cloud run`.** With `BLOK_CLOUD_TOKEN=bkc_...` (the
  panel's Tokens page) and `BLOK_CLOUD_URL`, every `blokctl cloud` command signs in without a browser
  and writes nothing to `~/.blokcloud/`. `blokctl cloud run [name] -- blokctl migrate status` runs a
  one-off command in the published app (a Container Apps Job with its image and secrets).
- **`blokctl cloud login`, `logout` and `whoami`**: the CLI signs in through the BLOK Cloud panel
  (device code approved in the browser, RFC 8628; session in `~/.blokcloud/auth.json`, mode 0600).
  Signed in, `blokctl cloud deploy` uploads the folder (git-tracked files, never
  `.blok/*.secret.json` or `.env*`) and the panel builds, releases and lists it under your account,
  adopting an app an older `deploy` made with that name. `--direct` keeps the `az login` path.
- **`cloud deploy` links a GitHub checkout**: the folder's `origin` repository, its default branch
  and the folder inside it go to the panel, so every push there deploys again (Settings in the panel
  turns that off). A folder GitHub cannot serve stays a CLI project, and the CLI says why.
- **An app's connections and plain env reach BLOK Cloud**: `.blok/connections.cloud.secret.json`
  (or `--connections <file>`) is sealed to the panel (P-256 ECDH, HKDF-SHA256, AES-256-GCM) and read
  by `serve` as `BLOK_CONNECTIONS_JSON`; `--env NAME=VALUE` passes plain values. Names `blokctl` sets
  itself or that carry secrets are refused, and so is a connections file the image would copy.
- **Several SPAs share `public/`**: a browser navigation that matches no file gets the `index.html`
  of the deepest folder on its path (an app at `/`, its admin at `/admin/`), not always the root's.

### Changed

- **BLOK Cloud's control plane moved to its own private repository**, with ADR 0021 and its design
  docs. `blokctl cloud` reads the names of an install from its profile's `azure` object
  (`BLOK_CLOUD_PROFILE`, default `azure-centralus`) and falls back to the release `blokctl` image.
- **`deploy init`'s `.dockerignore` leaves out `.blok/*.secret.json`.**

### Fixed

- **A contract's `anyOf` no longer hides the keywords next to it, and `oneOf`/`allOf` are applied
  (CORE-47).** The validator stopped at an `anyOf` and skipped the `required`, `properties`,
  `additionalProperties` and bounds beside it, and it did not know `oneOf` or `allOf` at all, so input
  outside the contract reached the handler. Now, at every level, `allOf` wants each member, `anyOf`
  one, `oneOf` exactly one, and the keywords next to them are applied too (with the defaults of the
  members that matched). A property a matched member declares counts as declared for an
  `additionalProperties: false` beside it.
- **`${auth}` is null for an anonymous caller on an `auth: optional` route (CORE-41).** Reading
  `${auth.subject}` there failed the run with `workflow_ref`. Now `${auth}` is null and each of its
  fields reads as null, so `"if": "${auth.subject} == null"` picks the anonymous branch, and
  `blokctl check` accepts comparing any value with `null`.
- **An ended run no longer keeps its input's secrets at rest (CORE-39, ADR 0030 addendum).**
  `blok_runs.input_json` dropped credential headers and cookies but kept the body, so a login's
  `password` stayed for 30 days. Once a durable run has ended (completed, failed or compensated),
  its stored input now goes through the same redaction as logs and Studio (`password`, `token`,
  `cardNumber`, ..., plus blok.json `"redact"`). An open run (running, waiting, retrying) keeps the
  real values, since its resume or retry replays them. A failed run whose input lost secrets is
  refused by Studio replay / `resume_run` with `run_input_redacted` instead of running with
  `"[REDACTED]"` placeholders. A custom `RunJournal` gets a no-op `redact_finished_input` by default.
- **`rateLimit` finds the caller behind a proxy that writes its own `X-Forwarded-For` line or a
  port (CORE-38).** Only the first line of the header was read, and an entry such as
  `198.51.100.7:51234` or `[2001:db8::1]:443` did not parse, so every caller counted as the proxy.
  All lines are now read as one list and a port is dropped from the entry used; which entry is
  trusted (the last one, only when the peer is a private-network proxy) is unchanged. MCP tools
  count callers the same way.
- **A build context uploaded from macOS builds**: no AppleDouble `._*` files and no xattr headers
  (ACR failed with "failed to download context").

### Upgrade

- **A scraper of `/metrics` in production needs `BLOK_METRICS_TOKEN`:** set the same value on the
  app and as the scraper's bearer token, or it gets 401. Tools that read `/openapi.json` from a
  served app need a `blok:studio` token, or set `BLOK_PUBLIC_OPENAPI=1` on the app.
- **A page that must be framed by another site** sets its own `X-Frame-Options` (or a CSP
  `frame-ancestors`) in `"response": { "headers": .. }`: the default is now `SAMEORIGIN`.
- **Run `blokctl upgrade --from <your version>` once** (e.g. `--from 3.0.0-beta.4`): blok.json gets
  its `"blok"` version, so later upgrades show their notes without `--from`. `AGENTS.md`,
  `CLAUDE.md` and deploy files written before this release have no generated copy to merge from:
  where you edited them, the new version is left in `.blok/upgrade/` to merge by hand (or run
  `blokctl deploy init` again), and from then on they merge by themselves. Commit
  `.blok/managed-base/` and `.blok/deploy.json`.
- Input a contract with `anyOf`, `oneOf` or `allOf` used to let through (a missing `required` field
  next to an `anyOf`, an extra key under `additionalProperties: false`, a body matching two `oneOf`
  members) is now refused with `invalid_input` (`invalid_output` for a node's output). Run your
  tests; fix the contract or the caller that relied on it.
- Replaying a failed run from Studio no longer works when its input carried a redacted key
  (`password`, `token`, `cardNumber`, ...): it answers `run_input_redacted`; send the request again.
  A `RunJournal` you implemented yourself keeps the old behaviour until it overrides
  `redact_finished_input`.

## [3.0.0-beta.8] — 2026-12-18

Two fixes: a worker no longer cuts input that holds a Unicode line separator, and wasmtime is patched.

### Fixed

- **U+2028 and U+2029 reach a worker whole.** The host writes each request to a local worker as one
  JSON line, and JSON leaves these characters raw inside strings, but Node's `readline` also ends a
  line at them. Input holding one (a UTM value, a name, a product title) reached the Node.js or Bun
  worker cut in half and failed with a 500 (`SyntaxError: Unterminated string in JSON`). The host now
  sends them as `\u2028` and `\u2029`, the same JSON value, so every worker language decodes the same
  input as before (#1121).

### Security

- **wasmtime 48.0.12** (from 48.0.11) for RUSTSEC-2026-0691, RUSTSEC-2026-0692 and
  RUSTSEC-2026-0693 (#1122).

## [3.0.0-beta.7] — 2026-12-17

Generic system nodes, the connector catalog and Inertia pages: an app reads and writes its tables,
calls an outside API and renders its screens from workflows, without a handler for each.

### Added

- **Generic system nodes** (one file each in `crates/blok-engine/src/nodes/`, known to `blokctl
  check`, OpenAPI and the generated types): `db/query@1` and `db/write@1` run `queries/<name>.sql`
  with `:name` parameters (`check` refuses a missing query or a wrong parameter; a write takes
  `expect`, and `"expect": 1` on a query answers 404 instead of a 500 on an empty result),
  `http/request@1` (secrets only from its `auth` connection, a POST or PATCH sent once unless
  `idempotencyHeader` carries `ctx.stepKey`), `data/map@1` and `render/template@1`.
- **`db/query` and `db/write` on another Postgres database** (ADR 0032): a step binds `"connect":
  { "db": "<name>" }` to a `sql` connection holding `url`; one pool per URL, no BLOK migrations
  there, and a query runs in a read-only transaction.
- **The connector catalog:** `blokctl catalog search`, `blokctl add|upgrade|remove connector`
  (ejected into `nodes/`, pinned by SHA-256 in `blok.lock`, upgraded with a 3-way merge) and
  `blokctl add recipe`.
- **Inertia pages from workflows:** `"response": { "page": "Orders/Show" }` renders a component with
  the result as its props (deferred, optional, once, merge and scroll props, flash, form errors,
  shared props, error pages), `blokctl add spa` writes a React and Vite client, `.blok/pages.d.ts`
  types each page's props, and `serve` runs the client's SSR bundle (restarted after a crash, and
  refused when its port is taken).
- **blok.json `"defaults": { "response": { "headers": {..} } }`** goes into every http workflow's
  response headers (the workflow's own win), and an http trigger's `"query"` schema checks the
  query string before the run (400 `invalid_request`), fills its defaults and may `$ref` a project
  schema, as a step's `"output"` may.
- **Contracts and steps share schemas:** a contract `$ref`s `schemas/*.json`, a step declares an
  `"output"` narrower than its node's, and `blokctl check` writes `.blok/node.d.ts`
  (`Handler<"id@1">` types a TypeScript handler). A contract's `"retryable"` lists the declared
  errors that mean nothing was done.
- **`blokctl dev --workers`** runs queued jobs, crons and durable retries as `serve --workers` does.
- **`BLOK_DB_POOL_MAX`** caps each of `serve`'s two Postgres pools (default 10), and Postgres
  connections take TLS (managed Postgres such as Azure, Neon or RDS refuses them without).
- **`blokctl cloud deploy`** (BLOK Cloud v0): one command from a project to a live URL on Azure
  Container Apps.

### Fixed

- **A statement that breaks a constraint or gets a value it cannot take fails with a business
  error** (`sql_constraint_failed`, `sql_invalid_value`), never retried; it was a retryable store
  error, so a PUT without a required field answered 202 retrying.
- **`ctx.sql` on Postgres reads `timestamptz`, `date`, `jsonb`, arrays, `numeric` and `uuid`.**
- **A `public/` SPA page answers browser navigations only**; an API call to an unknown route gets a
  JSON 404, not `index.html` with 200.
- **Each stderr line is written whole**, so a container runtime logs it as one entry.

### Upgrade

- **`sql_constraint_failed` and `sql_invalid_value` are no longer retried.** A durable run that
  counted on a retry after such an error now fails with it: answer it as a business error.
- **An http trigger's `"query"` schema is enforced.** A query string it refuses gets 400
  `invalid_request` before the run, and values arrive typed (integer, number, boolean): check that
  the schema allows what clients send.

## [3.0.0-beta.6] — 2026-12-16

The five triggers fixes a payment gateway cannot ship without: Studio only for operators, an MCP tool
an agent can call again without paying twice, a queue route nobody outside can fill, crons that fire
after a restart, and a production image that runs its workers.

### Security

- **Studio under `serve --studio` takes only a token with the scope `blok:studio`.** Any valid JWT
  used to open it, so a merchant's customer could read every run, signal one and resume it. A token
  without the scope now gets 403 `forbidden`; an app's own roles (its `admin`) do not reach Studio.
  Mint operator tokens with `"scope": "blok:studio"` (or `"scopes": ["blok:studio"]`).
- **The `@blok/queue` route `POST /queues/:queue/jobs` takes an admin token and an
  `Idempotency-Key`.** It was open to anyone, and a retried POST queued the job twice. A block
  ejected before this release keeps its open route: add `"auth": { "mode": "required", "roles":
  ["admin"] }` and `"idempotency": { "required": true }` to its `workflows/v1/queue/enqueue/enqueue.json`
  trigger, or eject it again.

### Fixed

- **An MCP tool whose run waits or is retried later no longer answers as an error.** It answers
  `isError: false` with `{"status": "suspended" | "retrying" | "running", "runId"}`, as an http route
  answers 202. As an error, an agent would call again and start a second run.
- **A cron tick due while every replica was down fires once when one comes back.** Each cron keeps the
  last tick it handled in the project database (`blok_studio_metadata`, namespace `blok.cron`); after
  a deploy or a crash the latest missed tick fires once (not one per missed tick), a cron seen for the
  first time fires nothing past, and a database error leaves the tick for the next try (it used to be
  skipped for good). A tick's lease now lasts a day, and a cron run that fails is logged.
- **`blokctl deploy init`: the image runs `blokctl serve --workers`** (without it no cron fired, no
  queued job ran and no crashed durable run resumed; the Lambda image stays without, since Lambda
  freezes the process between requests). A project with a cron keeps one replica up on KEDA, Cloud
  Run and Fly; Cloud Run keeps CPU between requests for the workers; and the KEDA queue scaler counts
  `blok_dispatch` (it queried `blok_dispatch_queue`, which does not exist). Run `deploy init` again to
  regenerate the files.

### Upgrade

- **Mint Studio tokens with `"scope": "blok:studio"`**: `serve --studio` refuses any other token.
- **Fix or eject again `@blok/queue`'s enqueue route** (`workflows/v1/queue/enqueue/enqueue.json`):
  `"auth": { "mode": "required", "roles": ["admin"] }` and `"idempotency": { "required": true }`.
- **Run `blokctl deploy init` again**: the image runs `serve --workers`, crons keep a replica up.

### Added

- **`trigger.mcp.idempotent: true`** (ADR 0028): the same caller calling a tool with the same
  arguments (and `Idempotency-Key` header, when sent) gets the same run, and its answer once it ended.
  TypeScript `mcp({ idempotent: true })`, Rust `mcp(idempotent = true)`.
- **`serve` without `--workers` names the cron and queue workflows that will not run**, in its banner.

## [3.0.0-beta.5] — 2026-12-16

An MCP tool a merchant's agent keeps connected: it reads the request's headers (an app's own API key),
takes a `rateLimit`, and answers `ping`, notifications and batches as the MCP spec says.

### Added

- **An MCP tool reads the request's headers.** `POST /mcp` hands a tool's workflow the same `request`
  an http route gets (`method`, `body`, `headers`, `cookies`), so `${request.headers.authorization}`
  works in a tool and an app can resolve its own API key under `"auth": { "mode": "optional" }`. A
  durable run's journal blanks credential headers and cookies, as for http. `blokctl check` still
  refuses `${request.query.*}` and `${request.params.*}` in a tool.
- **`trigger.mcp.rateLimit`**, the http trigger's `{ "limit", "per", "by" }` (ADR 0028), counted per
  tool. A call over the allowance gets JSON-RPC error `-32029` with `data.retryAfter` in seconds, and
  no run starts. An invalid limit stops boot with the workflow's id.
- **TypeScript and Rust workflows (ADR 0023) declare an MCP tool, `idempotency` and `rateLimit`.**
  TypeScript: `trigger: mcp({ tool, description, auth, rateLimit })` and `http.post("/pay", { idempotency:
  { required: true }, rateLimit: { limit: 10, per: "1m" } })`; `.blok/workflow.d.ts` types them and
  `request.headers`. Rust: `#[workflow(mcp(tool = "..", auth = "optional", rate_limit(limit = 5, per =
  "1m")))]`, and `idempotency(required = true)` and `rate_limit(..)` beside `http = ".."`.
- **MCP batches.** `POST /mcp` takes a JSON-RPC array (MCP 2025-03-26) and answers each request in
  order, leaving out notifications; a batch of notifications only gets 202.

### Fixed

- **MCP `ping` and notifications follow the spec.** `ping` answers an empty result (was `-32601`), and
  a notification such as `notifications/initialized`, or a response, gets HTTP 202 with no body (was a
  JSON-RPC error with `id: null`).

### Changed

- **`blokctl obs add stack` runs Prometheus 3.17** (was 2.55.1). Prometheus 3 range windows leave out
  the sample on their left edge, so an alert now fires the way `promtool` 3 proves it. The generated
  config and the 15 alert rules pass `promtool check config` 3.17, and a live stack scrapes
  `/metrics`, evaluates every rule and answers Grafana 11.3. An existing project keeps 2.55.1 until its
  `observability/docker-compose.yml` is generated again (`blokctl obs add stack`) or edited.

## [3.0.0-beta.4] — 2026-12-14

beta.3 with its dependencies past 48 known vulnerabilities, the WASI sandbox escapes among them.

### Security

- **Dependencies with known vulnerabilities upgraded.** wasmtime and wasmtime-wasi 29 → 48 (the LTS
  line; 44 RustSec advisories, sandbox escapes through the WASI filesystem and Cranelift
  miscompilations among them), pyo3 0.23 → 0.30 (RUSTSEC-2025-0020, RUSTSEC-2026-0177) and sqlx
  0.8 → 0.9 with SQLite 3.54 (libsqlite3-sys 0.40, RUSTSEC-2026-0459). oxc goes 0.75 → 0.109, as
  0.75 pins an older bumpalo than wasmtime 48 accepts. Building BLOK now needs Rust 1.95 or later.

## [3.0.0-beta.3] — 2026-12-14

Ready for a payment gateway: nothing charged twice, nothing lost, every run visible.

### Added

- **`ctx.stepStarts`**: how many times a step has started in its run, this call included, in every
  language. A step first reached on a retried run sees 1; a start that may have reached the outside
  world (a crash or timeout after it began) makes every later one 2 or more. An effect whose receiver
  takes no idempotency key is sent only when it is 1. Read from the run's `started` events only once
  the run is past its first generation, so a first run pays no read for it.
- **A `transaction` block is a database transaction** ([ADR 0027](docs/architecture/adr-0027-transaction-block-is-a-database-transaction.md)):
  its `db` steps commit or roll back together. `ctx.sql` statements take `expect: { rows: n }`, which
  rolls the list back with `sql_expect_failed`. A durable `db` step outside a block commits its writes
  with its journal row, so a crash never repeats a debit (doubled charges in the crash test: 4 → 0).
- **`Idempotency-Key` and rate limits on http triggers** ([ADR 0028](docs/architecture/adr-0028-http-idempotency-and-rate-limits.md)):
  `"idempotency": { "required": true, "ttl": "24h" }` replays the stored answer (48 µs on SQLite,
  247 µs on Postgres) and answers 409 or 422 for a key in use or reused with another body;
  `"rateLimit": { "limit", "per", "by" }` answers 429 with `Retry-After`. A durable run still open
  answers `202 {"status": "retrying", "runId"}`.
- **App migrations and retention** ([ADR 0029](docs/architecture/adr-0029-app-migrations-and-retention.md)):
  `blokctl migrate new|up|status` and `migrations/NNNN_name.sql`, applied at boot under the schema lock,
  once across replicas; a changed applied file stops the boot. `serve --workers` deletes finished runs,
  traces, replaced plans and expired idempotency rows after 30 days (`"retention"` in blok.json,
  `BLOK_RETENTION_AGE`), in batches of 500 (1M rows in 14–18 s, no blocking locks).
- **Production JWT** ([ADR 0030](docs/architecture/adr-0030-jwt-for-a-payment-gateway.md)): tokens must
  carry `exp`; `iss`/`aud`/max-age checks; HS256 rotation by `kid` (`BLOK_JWT_PREVIOUS_SECRETS`);
  RS256/ES256 through `BLOK_JWT_JWKS_URL`. `@blok/auth` 2.3.0: 15-minute tokens, single-use refresh
  tokens, `POST /auth/refresh`.
- Secrets are hidden by key name (`password`, `token`, `cardNumber`, … plus blok.json `"redact"`) in
  logs, HTTP error lines and every Studio run route; the journal keeps them for replay (ADR 0030).
- **Observability off the request path** ([ADR 0031](docs/architecture/adr-0031-observability-off-the-request-path.md)):
  metrics per run, step, node, retry, durable run, journal lag, `ctx.sql` and pool; one OTLP trace per
  run that follows an incoming `traceparent`; `/ready`; payment alerts and a 16-panel dashboard from
  `blokctl obs add`. Metrics and logging cost nothing measurable; tracing costs about +2.4% CPU per request (+3.8% with everything on).
- `ctx.stepKey` (`<runId>:<step path>`, stable across retries and replays) and `ctx.attempt` in all 13
  languages, to pass a PSP an idempotency key per charge.

### Changed

- A worker that dies or hangs fails its requests with the retryable `worker_lost` (503 with
  `Retry-After: 1`) and is replaced at once; an idempotent node retries it in-process.
- `blokctl check` refuses, inside `transaction`, any effect but `db`/`db.read`, as the runtime does.
- A queue job's tries are its run's attempts; a job whose run another replica holds keeps its claim.
- A manual resume runs as the run's next attempt.
- A durable run is journaled whether or not a trace store is configured.

### Fixed

Found by the payment gateway's crash and property batteries; each has a test that failed before.

- CORE-21: under `serve --workers` each queue and each cron run in their own task, and a queue runs
  up to its trigger's `concurrency` jobs at once per replica (1 when unset). One slow job or cron no
  longer stalls every queue and cron of the replica.
- CORE-26: `ctx.sql` on Postgres no longer keeps a statement's parameter types from its first call
  on a connection. The same SQL run with 100 then 2.5 read a wrong number (2.5 after 100 came back as
  4.6e18), and null, a string or a bool after another type failed with a 0x00 error. A `null` into a
  non-text column now always needs a cast (`$1::bigint`), as ADR 0020 says; before it only failed on
  a fresh connection.
- CORE-29: a queue job, cron fire or Idempotency-Key run started again after a crash runs its steps
  with the run's next `ctx.attempt` instead of 1 again, so a call armed on attempt 1 is not sent twice.
- CORE-34: with the `metrics` module on, a durable `db` step's writes and a `transaction` block commit
  with their journal row again (ADR 0027 §4); the timing wrapper hid the journal's store from the
  engine, so a kill between the two left the effect applied but not journaled.

## [3.0.0-beta.2] — 2026-12-13

Durable runs v2, workflows written in TypeScript and Rust, workers that take many requests at once, and
`blokctl dev --vm`.

### Added

- **Durable runs v2** ([ADR 0022](docs/architecture/adr-0022-durable-runs-v2.md)):
  - A run finishes on the workflow version it started with, so an edit reaches new runs only.
  - Runs hold a lease. `serve --workers` claims due and orphaned runs, so a replica killed mid-run is
    finished by another without repeating an effect.
  - Every run write is fenced: the first write wins.
  - A retryable step error retries the run with backoff, up to the contract's `retries` + 1 attempts (else 5).
  - Run keys, signals, and `wait: {event, timeout?}`. A signal is sent by the `run/signal@1` node or by
    `POST /__blok/api/runs/:id/signals/:name`, and read as `${<waitName>.payload}`.
- **Workflows as code** ([ADR 0023](docs/architecture/adr-0023-workflows-as-code.md)): a `.rs` file under
  `workflows/` holding one `#[workflow] async fn`, or a `.ts` file holding `export default workflow(..)`, is
  loaded like a JSON workflow and compiles to the same graph.
- Conditions join comparisons with `&&`, `||` and `!`.
- **One worker, many requests** ([ADR 0025](docs/architecture/adr-0025-one-worker-many-requests.md)):
  Node.js, Bun and Rust workers take many requests at once while they wait on the host. Module-level
  state in those handlers must be safe to share.
- A Rust node reads and returns its own types ([ADR 0024](docs/architecture/adr-0024-one-tree-per-crossing.md)
  phase 2).
- **`blokctl dev --vm`** ([ADR 0026](docs/architecture/adr-0026-dev-workers-in-a-microvm.md)): the Node.js
  and Bun workers run in a libkrun microVM built from the production image's steps, with the project's
  packages installed for Linux. On first use, `blokctl` downloads libkrun and `blok-vm` from the
  `blok-vm-v1` release (macOS arm64, Linux x64 and arm64) and checks their SHA-256.
- `install.sh` installs `blokctl` from the GitHub releases after checking its SHA-256:
  `curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh`.
- Homebrew: `brew install well-prado/tap/blokctl`.
- Each release publishes the `ghcr.io/well-prado/blokctl:<version>` image (amd64 and arm64), built from
  the release's Linux binaries.

### Changed

- A run is durable (journaled, resumed after a crash) only when its workflow has a `wait`, an `undo`, or a
  step whose node declares effects other than `db.read`, or when its caller holds it by key or retries it.
  Other runs keep their trace but write no journal, so declare effects honestly.
- `effects: ["db.read"]` lends the node a read-only database connection.
- Each language's worker pool is eight per CPU (8 to 32; `BLOK_WORKER_POOL_SIZE` up to 64), and a request
  no longer queues behind a busy worker while a slot is free.
- `blokctl deploy init` builds on `ghcr.io/well-prado/blokctl:<its own version>` instead of
  `wellnz/blokctl:latest`, so a deployed app runs the `blokctl` that generated it. With 3.0.0-beta.1, pass
  `--base-image ghcr.io/well-prado/blokctl:3.0.0-beta.1` to get the same.
- The image `deploy init` writes installs the project's JS packages (`npm ci --omit=dev`, or
  `bun install --production`) and uses Node.js 26 LTS.
- The host schema is a list of versioned migrations in `blok_schema_migrations`. A database made by an older
  `blokctl` upgrades on connect.

### Performance

- On Laravel Rust's Chirper benchmark with one vCPU, a read-only feed serves twice the requests it did, and a
  route reading one record costs 0.336 ms of CPU per request against Laravel Rust's 0.324 ms.
- A step's output is held once, not copied.
- Traces are written a batch at a time, in a few statements.
- A pooled Postgres connection is pinged only after it sat idle a minute.
- A WASI component's SHA-256 is verified once, when it is compiled.

### Fixed

- A backlog of traces no longer runs Postgres out of locks.
- Several stores opening one new SQLite file at once no longer fail with `database is locked`.
- The PyO3 wheels take their version from the Cargo workspace (`3.0.0b1`). The first wheels attached to
  3.0.0-beta.1 said `3.0.0a0` and were replaced.

## [3.0.0-beta.1] — 2026-12-11

First public beta of BLOK 3, which rebuilds BLOK around a Rust core. A project is a `blok.json`, JSON
workflows and nodes with closed contracts, run by one native binary, `blokctl`. The contract and workflow
schemas may still change before 3.0.0.

### Added

- **`blokctl`**, one binary for the whole lifecycle: `init`, `new`, `check`, `doctor`, `run`, `dev`, `serve`,
  `build`, `deploy init`, `openapi`, `obs` and `monitor`, plus `install` and `publish` for packages and
  `blocks`, `add`, `upgrade` and `remove` for blocks.
- **`blokctl dev`** serves the HTTP workflows with their OpenAPI document, an MCP endpoint and the Studio at
  `/__blok`, keeps runs in `.blok/dev.sqlite`, and hot-reloads `nodes/` and `workflows/`.
- **`blokctl serve`** for production: Postgres with `--db`, HS256 JWT auth (`BLOK_JWT_SECRET`) and a graceful
  drain on `SIGTERM`.
- **Nodes in 13 languages** on persistent local workers, a small pool per runtime instead of a process per
  step: JavaScript and TypeScript (Node.js or Bun), Python, Ruby, PHP, Elixir, Go, Rust, Swift, Java, Kotlin,
  C# and Dart ([ADR 0019](docs/architecture/adr-0019-polyglot-local-workers.md)). `blokctl build` compiles
  the compiled languages into `.blok/build/`.
- **Closed contracts**: each node declares its input, output, error codes, effects and connections.
  `blokctl check` checks the workflows against them, and the server answers invalid input with a 400 before
  the node runs.
- **Durable runs**, journaled on SQLite or Postgres: a run that crashes resumes without repeating the steps
  that had effects, `wait` steps survive a restart, and `undo` steps compensate in reverse order.
- **`ctx.sql`** gives nodes in every language the project database, run by the host
  ([ADR 0020](docs/architecture/adr-0020-block-sql-on-host-database.md)).
- **MCP**: a workflow with an `mcp` trigger becomes a tool, with its input schema taken from the workflow and
  the contract.
- **Blocks**: `@blok/auth`, `@blok/billing`, `@blok/notifications`, `@blok/storage`, `@blok/queue`,
  `@blok/mail`, `@blok/webhooks` and `@blok/teams` as source ejected into the project, and sandboxed WASI 0.2
  packages such as `@blok/stripe`, pinned by SRI hash in `blok.lock`.
- **Deployment and observability**: `deploy init` writes a Dockerfile with the compiled workers prebuilt and
  scale-to-zero manifests for KEDA, Cloud Run, Fly and AWS Lambda. `obs add` adds metrics, logging, tracing,
  alerting or dashboards.
- **Release assets**: `blokctl` for macOS (arm64, x64), Linux (x64, arm64, glibc 2.35+) and Windows x64, each
  with a `.sha256`, plus experimental `blok-kernel` N-API addons and PyO3 wheels.

### Removed

- The TypeScript runtime and the `@blokjs/*` packages. They stay at the `v2.5.5` tag. There is no automatic
  migration from a 2.x project.

### Known limits

- Windows is built but not tested.
- There is no binary for musl Linux (Alpine).

[Unreleased]: https://github.com/well-prado/blok/compare/v3.0.0-beta.37...HEAD
[3.0.0-beta.37]: https://github.com/well-prado/blok/compare/v3.0.0-beta.36...v3.0.0-beta.37
[3.0.0-beta.36]: https://github.com/well-prado/blok/compare/v3.0.0-beta.35...v3.0.0-beta.36
[3.0.0-beta.35]: https://github.com/well-prado/blok/compare/v3.0.0-beta.34...v3.0.0-beta.35
[3.0.0-beta.34]: https://github.com/well-prado/blok/compare/v3.0.0-beta.33...v3.0.0-beta.34
[3.0.0-beta.33]: https://github.com/well-prado/blok/compare/v3.0.0-beta.32...v3.0.0-beta.33
[3.0.0-beta.32]: https://github.com/well-prado/blok/compare/v3.0.0-beta.31...v3.0.0-beta.32
[3.0.0-beta.31]: https://github.com/well-prado/blok/compare/v3.0.0-beta.30...v3.0.0-beta.31
[3.0.0-beta.30]: https://github.com/well-prado/blok/compare/v3.0.0-beta.28...v3.0.0-beta.30
[3.0.0-beta.29]: https://github.com/well-prado/blok/compare/v3.0.0-beta.28...29dbfe77a61d63aaac09a4b122b5da06b554a496
[3.0.0-beta.28]: https://github.com/well-prado/blok/compare/v3.0.0-beta.27...v3.0.0-beta.28
[3.0.0-beta.27]: https://github.com/well-prado/blok/compare/v3.0.0-beta.26...v3.0.0-beta.27
[3.0.0-beta.26]: https://github.com/well-prado/blok/compare/v3.0.0-beta.25...v3.0.0-beta.26
[3.0.0-beta.25]: https://github.com/well-prado/blok/compare/v3.0.0-beta.24...v3.0.0-beta.25
[3.0.0-beta.24]: https://github.com/well-prado/blok/compare/v3.0.0-beta.23...v3.0.0-beta.24
[3.0.0-beta.23]: https://github.com/well-prado/blok/compare/v3.0.0-beta.22...v3.0.0-beta.23
[3.0.0-beta.22]: https://github.com/well-prado/blok/compare/v3.0.0-beta.21...v3.0.0-beta.22
[3.0.0-beta.21]: https://github.com/well-prado/blok/compare/v3.0.0-beta.20...v3.0.0-beta.21
[3.0.0-beta.20]: https://github.com/well-prado/blok/compare/v3.0.0-beta.19...v3.0.0-beta.20
[3.0.0-beta.19]: https://github.com/well-prado/blok/compare/v3.0.0-beta.18...v3.0.0-beta.19
[3.0.0-beta.18]: https://github.com/well-prado/blok/compare/v3.0.0-beta.17...v3.0.0-beta.18
[3.0.0-beta.17]: https://github.com/well-prado/blok/compare/v3.0.0-beta.16...v3.0.0-beta.17
[3.0.0-beta.16]: https://github.com/well-prado/blok/compare/v3.0.0-beta.15...v3.0.0-beta.16
[3.0.0-beta.15]: https://github.com/well-prado/blok/compare/v3.0.0-beta.14...v3.0.0-beta.15
[3.0.0-beta.14]: https://github.com/well-prado/blok/compare/v3.0.0-beta.13...v3.0.0-beta.14
[3.0.0-beta.13]: https://github.com/well-prado/blok/compare/v3.0.0-beta.12...v3.0.0-beta.13
[3.0.0-beta.12]: https://github.com/well-prado/blok/compare/v3.0.0-beta.11...v3.0.0-beta.12
[3.0.0-beta.11]: https://github.com/well-prado/blok/compare/v3.0.0-beta.10...v3.0.0-beta.11
[3.0.0-beta.10]: https://github.com/well-prado/blok/compare/v3.0.0-beta.9...v3.0.0-beta.10
[3.0.0-beta.9]: https://github.com/well-prado/blok/compare/v3.0.0-beta.8...v3.0.0-beta.9
[3.0.0-beta.8]: https://github.com/well-prado/blok/compare/v3.0.0-beta.7...v3.0.0-beta.8
[3.0.0-beta.7]: https://github.com/well-prado/blok/compare/v3.0.0-beta.6...v3.0.0-beta.7
[3.0.0-beta.6]: https://github.com/well-prado/blok/compare/v3.0.0-beta.5...v3.0.0-beta.6
[3.0.0-beta.5]: https://github.com/well-prado/blok/compare/v3.0.0-beta.4...v3.0.0-beta.5
[3.0.0-beta.4]: https://github.com/well-prado/blok/compare/v3.0.0-beta.3...v3.0.0-beta.4
[3.0.0-beta.3]: https://github.com/well-prado/blok/compare/v3.0.0-beta.2...v3.0.0-beta.3
[3.0.0-beta.2]: https://github.com/well-prado/blok/compare/v3.0.0-beta.1...v3.0.0-beta.2
[3.0.0-beta.1]: https://github.com/well-prado/blok/releases/tag/v3.0.0-beta.1
