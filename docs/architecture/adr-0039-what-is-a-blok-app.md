# ADR 0039: What a BLOK app is, and BLOK Cloud deploys nothing else

- Status: Accepted
- Date: 2026-12-20
- Scope: `blok-cli` (`commands/cloud_verify.rs`, `commands/cloud.rs`, `lib.rs`); BLOK Cloud
  (well-prado/blok-cloud: `control-plane/lib/blokapp.ts`, the New project screen, project
  creation, Connect Git, the image build)

## Context

BLOK Cloud imports repositories from GitHub, like Vercel: connect GitHub, see the repositories,
import one. It is built for BLOK 3 apps only, and it must not deploy anything else. Until now the
only check was "the folder has a `blok.json`", which any file of that name passes, and an app's
own Dockerfile could start any program. `blokctl check` is no proof either: it passes on an empty
folder.

## Decision

A folder is a **BLOK app** when all of these hold (spec 1):

1. `blok.json` at its root is a JSON object that says which BLOK 3 release the app is on,
   `"blok": "3.x.y"` (or `3.x.y-pre`). `blokctl init`, `blokctl new` and `blokctl upgrade` write it
   (ADR 0033); it is the file that says, without doubt, "this is a BLOK app".
2. `blok.json` has a `"name"` and enables at least one runtime, each `runtime.<name>`.
3. The app serves at least one workflow: a JSON file under `workflows/` with a `steps` array (and
   a `trigger` object, if any; a workflow without one runs as a step, ADR 0035), or a code workflow
   (ADR 0023). Every JSON file under `workflows/` must be one.
4. Its own `Dockerfile`, if it has one, builds a BLOK image: it takes the base image as
   `ARG BLOKCTL_IMAGE`, builds a stage `FROM ${BLOKCTL_IMAGE}`, and its last `ENTRYPOINT` is
   `["blokctl", "serve", ...]`, as `blokctl deploy init` writes it. Without one, the build
   generates that Dockerfile.
5. A project of services (ADR 0038) is a BLOK app when every service is one.

`blokctl cloud verify [--json]` prints the verdict and fails with every rule the folder breaks.
`blokctl cloud deploy` (through the panel and `--direct`) runs it before building or uploading.

BLOK Cloud reads the same rules (`lib/blokapp.ts`, same wording) and refuses with
`not_a_blok_project` (422) everywhere a deploy can start: the repository list marks each repository
"BLOK app" or "Not a BLOK app" and imports only the first; project creation and Connect Git check
the folder on the branch; the build checks the downloaded commit and runs `blokctl check`; and,
once its base image has this command, every full build runs `blokctl cloud verify` on the context
in ACR before `docker build`, so an upload from the CLI is checked where the panel never sees it.

## Consequences

- An app made before `"blok"` existed (Hybrid Pay's gateway, the BLOK Cloud panel) needs the
  field once: `blokctl upgrade` writes it.
- The rules live twice (Rust here, TypeScript in the panel); a rule added to one bumps
  `BLOK_APP_SPEC` in both.
- A Dockerfile can still run arbitrary build steps before `blokctl serve`: these rules say what
  kind of app it is, not that it is safe. Isolation stays the platform's job.
