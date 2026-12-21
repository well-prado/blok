# ADR 0042: Third-party packages in every handler language

- Status: Accepted (2026-12-21, Wellington; the open questions below keep the proposed answers until reviewed)
- Date: 2026-12-20
- Scope: `blok-domain` (`contract.rs` `NodeUses`), `blok-triggers` (`polyglot/build.rs`,
  `compiled.rs`, `jvm.rs`, `scripted.rs`, the worker shims), `blok-cli` (`commands/build.rs`,
  `deploy.rs`, `dev_reload.rs`, `dev_vm*.rs`, `isolation.rs`, a new `commands/deps.rs`)
- Plane: BLOK-90 (runtime analysis <https://claude.ai/artifact/RjEETjVCBg6c6Jq6Jpdc5b>)
- Builds on: ADR 0019 (polyglot local workers), ADR 0024 (typed Rust nodes), ADR 0026 (dev
  `--vm`), ADR 0039 (what is a BLOK app), the `uses` isolation check

## Context

ADR 0019 runs handlers in 13 languages on persistent workers and left one thing for "a later
slice": handlers in Go, Rust, Swift, Java, Kotlin, C#, Dart, Ruby, PHP and Elixir may use only
their standard library (plus `serde`/`serde_json` for Rust). Node.js, Bun and Python already
install packages from the project's `package.json` and `requirements.txt` in dev, in `blokctl
build` and in the `deploy init` Dockerfile.

So a real app cannot use the Stripe SDK in Go, a PDF library in Java or a JSON schema gem in Ruby.
Agents write those nodes in JavaScript instead, or re-implement a library by hand, which is the
opposite of the reuse ladder.

What we must keep:

1. **A node folder stays portable.** `"uses": { "modules", "packages" }` in a contract already says
   everything a node reaches outside its folder, and `blokctl check` flags any other import. A
   node copied to another project (or published with `blokctl node publish`) must carry its
   package list with it.
2. **Builds stay reproducible and offline at run time.** `serve` never resolves a package; the
   image a deploy runs is the image that was built and tested; the same lock gives the same bytes.
3. **One build per language, one fingerprint.** The generated worker tree under
   `.blok/build/<lang>/` is keyed by SHA-256; an unchanged project never rebuilds, also after this.
4. **The catalog stays JS/TS and Rust** (decided 2026-12-19). Packages in the other nine languages
   are for an app's own nodes.

## Options considered

**A. Native manifests at the project root** (`go.mod`, `Gemfile`, `composer.json`, `mix.exs`,
`pom.xml`, `*.csproj`, `pubspec.yaml`, `Package.swift`, `Cargo.toml`). Familiar to each
language's developers. But nine manifests at the root of one app, two of which (`mix.exs`,
`Cargo.toml`) make tools treat the folder as a project of that language; the generated worker
must rewrite each into its own build tree anyway; and a node folder no longer says what it needs,
so isolation and `node publish` break.

**B. The contract is the declaration, BLOK writes the native manifest, the native lock is
committed.** Each node lists its packages in `uses.packages` (already in the schema, today only
for npm, PyPI and RubyGems names). `blokctl` merges them per language into the manifest of the
generated worker and resolves with the language's own tool, which writes its own lock file; that
lock is copied back to a committed folder. Portable, one source of truth, native resolution.

**C. BLOK resolves every ecosystem itself** (one resolver in Rust for Maven, NuGet, Hex, pub...).
Full control and one lock format, but nine resolvers to write and keep correct. Rejected.

## Decision

Option B.

### 1. Declaring a package

A node declares what it imports in its contract, with the ecosystem's own name and a version:

```json
"uses": { "packages": {
  "github.com/stripe/stripe-go/v82": "82.1.0",
  "com.stripe:stripe-java": "28.2.0",
  "stripe": "~> 13.3"
} }
```

- The name format tells the ecosystem, checked against the node's language: Go module path
  (Go), crate name (Rust), `group:artifact` (Java, Kotlin), NuGet id (C#), pub name (Dart), gem
  (Ruby), `vendor/package` (PHP), Hex name (Elixir), and for Swift the package URL with the
  products it needs: `"https://github.com/apple/swift-collections": "1.1.4 Collections"`.
- The version is a range in the ecosystem's own syntax where it has ranges (Ruby, PHP, Elixir,
  Dart, Rust, C#), and an exact version where the tool resolves by minimum version or has no
  lock (Go, Java/Kotlin, Swift). `blokctl check` refuses a range where an exact version is
  required.
- `blokctl deps add <node id> <package>[@version]` writes the entry (newest version when none is
  given) and runs `deps lock`. Editing the contract by hand works the same way.
- The existing root `package.json` and `requirements.txt` keep working for Node.js, Bun and Python;
  for them `uses.packages` stays what `blokctl check` compares imports against, as today.

### 2. Resolving and locking

`blokctl deps lock [--lang <lang>]` merges the packages of every node of a language into the
generated manifest (`.blok/build/<lang>/`: `go.mod`, `Cargo.toml`, `Gemfile`, `composer.json`,
`mix.exs` via `Mix.install`, `pom.xml`, `Worker.csproj`, `pubspec.yaml`, `Package.swift`) and runs
the language's resolver once. Two nodes asking for ranges with no common version fail, naming
both nodes.

The resulting lock is committed under `locks/<lang>/` at the project root, in the tool's own
format: `go.sum` + the resolved `go.mod` requires, `Cargo.lock`, `Gemfile.lock`, `composer.lock`,
`mix.lock`, `packages.lock.json`, `pubspec.lock`, `Package.resolved`. Java and Kotlin have no
native lock: `locks/jvm/jars.lock` lists every resolved jar (transitives included) with its
SHA-256, written by `deps lock` after `mvn dependency:resolve` on the generated `pom.xml`.

Every later install uses the lock in its frozen mode (`go mod download` with `GOFLAGS=-mod=mod`
and the committed `go.sum`, `cargo build --locked`, `bundle install --deployment` /
`BUNDLE_FROZEN=1`, `composer install` from the lock, `mix deps.get` with the lockfile, `dotnet
restore --locked-mode`, `dart pub get --enforce-lockfile`, `swift package resolve` with
`Package.resolved`, jar SHA-256 checked). A contract whose packages no longer match the lock fails
`blokctl check` with "run `blokctl deps lock`"; `dev` locks by itself instead (it is the edit
loop).

### 3. Building

- **Fingerprint.** The lock files of a language enter the SHA-256 of its build. Downloaded
  packages live in a per-user cache outside the project (`~/.cache/blok/deps/<lang>/`, pointed
  to by `GOMODCACHE`, `CARGO_HOME`, `BUNDLE_PATH`, `COMPOSER_CACHE_DIR`, `MIX_INSTALL_DIR`,
  `NUGET_PACKAGES`, `PUB_CACHE`, the SwiftPM cache and `~/.m2`), so a rebuild with an unchanged
  lock is offline and a second project reuses the download.
- **Interpreted languages.** Ruby runs with `BUNDLE_GEMFILE` pointing at the generated Gemfile
  and requires `bundler/setup`; PHP's worker requires the generated `vendor/autoload.php`; Elixir
  calls `Mix.install(deps, lockfile: ...)` before loading handlers. A language with no packages
  declared runs exactly as today.
- **Hot reload.** A contract edit that changes `uses.packages` relocks and rebuilds that
  language only; the old pool keeps answering until the new one is ready (ADR 0019).
- **`blokctl build --out`** copies, with each worker, what it needs at run time: the static
  binary (Go, Rust, Dart, Swift), the jars (Java, Kotlin), the publish folder (C#), or the vendored
  gems, `vendor/` and Mix build (Ruby, PHP, Elixir).

### 4. The image

`deploy init` copies `locks/<lang>/` (and the contracts) before the project, and installs in each
language's build stage from the lock alone, so a change to the code reuses the package layer, as
`DEPS_MANIFESTS` already does for npm and pip. The packages are fetched with BuildKit cache
mounts. Ruby gems with native extensions compile in a `debian:trixie-slim` stage with
`ruby-dev`/`build-essential` (the same Ruby as the final image) and are copied over; PHP packages
that need an extension not in the image (`ext-*` in `composer.lock`) fail `blokctl check`,
naming the extension. The final image still holds no compiler and no package manager.

`dev --vm` (ADR 0026, BLOK-94) installs from the same locks with the same commands, through the
shared per-language install list.

### 5. Safety

- Nothing resolves at run time: `serve` refuses to start a language whose lock does not match its
  build fingerprint.
- Only the lock's bytes are installed (checksums in every native lock; SHA-256 per jar for Maven).
- `blokctl doctor` lists the packages per language and node, and `blokctl doctor --reuse` keeps
  counting a node as custom code whatever it imports.
- Install scripts run only in build stages, never in the final image. Private registries come
  from the build's own configuration (`.npmrc`-style files are never copied into the image).
- `blokctl cloud deploy` (ADR 0039) uploads `locks/`, which are git-tracked.

## Consequences

- An app's node in any of the 13 languages can use that language's ecosystem, and the node folder
  still says everything it needs.
- A new top-level folder, `locks/`, appears in apps that use packages, and a new command group,
  `blokctl deps (add|lock|ls)`.
- Every language gains a resolver step and a cache; the first build of a language with packages
  is slower (download), later builds are as fast as today.
- Java and Kotlin need Maven in their build stage and on a developer's machine to lock; this is the
  one language family where BLOK writes its own lock file.
- The CI job of BLOK-88 and the image test of BLOK-89 grow one node per language that imports a
  real package.

## Rollout

Each slice ships alone, with its tests, in this order (easiest native lock first):

1. **Go and Rust**: contract entry, `deps lock`, `locks/go`, `locks/rust`, fingerprint, image
   stage. Test packages: `github.com/google/uuid`, `uuid`.
2. **Ruby and PHP**: bundler and composer, vendored for the image. `rack`/`mustermann`,
   `nesbot/carbon`.
3. **C#, Dart and Swift**: `packages.lock.json`, `pubspec.lock`, `Package.resolved`.
   `Humanizer`, `collection`, `swift-collections`.
4. **Java and Kotlin**: generated `pom.xml`, `jars.lock`. `org.apache.commons:commons-lang3`.
5. **Elixir**: `Mix.install` with a lockfile. `jason`.

Done for each language when a handler imports an external package and runs in `blokctl dev`,
`blokctl build`, `blokctl test` and the `deploy init` image (the BLOK-89 test), and a contract edited
without relocking fails `blokctl check`.

## Open questions for a person

1. Is `locks/<lang>/` the right place, or should the locks live under `.blok/locks/` (committed,
   unlike the rest of `.blok/`)?
2. Should Java and Kotlin wait for a pure Gradle/Maven-free resolver, or is Maven in the build
   stage acceptable?
3. Should `blokctl check` refuse packages whose license is not on an allow-list (as `cargo-deny`
   does for BLOK itself), or only report them in `doctor`?

## Implementation notes: C#, Dart and Swift (BLOK-158)

- **C#.** `uses.packages` entries are `PackageReference` items of the generated
  `BlokWorker.csproj`, which sets `RestorePackagesWithLockFile`. The build runs `dotnet restore
  --locked-mode` (`NUGET_PACKAGES=~/.cache/blok/deps/csharp/packages`) and then `dotnet build
  --no-restore`. The worker targets the framework recorded in `packages.lock.json` (the SDK's own
  when there is no lock) and sets `RollForward=LatestMajor`, so a lock made with .NET 9 builds with
  the image's .NET 10 SDK and runs on its runtime; relock to move the framework.
- **Dart.** Without packages the worker keeps its written `package_config.json` and never runs
  `pub`. With packages, the build writes `pubspec.yaml` (the worker's `blok` package as a path
  dependency, then each package with its constraint) and runs `dart pub get --enforce-lockfile`
  (`PUB_CACHE=~/.cache/blok/deps/dart`) before `dart compile exe`.
- **Swift.** The contract value is `"<exact version> <product> [<product>...]"`. Each URL becomes
  `.package(url:exact:)`; each handler's target depends on the products its own node names (by the
  package identity, the URL's last segment without `.git`), so a handler cannot import a package
  its contract leaves out. The build runs `swift package resolve --force-resolved-versions`, then
  `swift build --force-resolved-versions` with `--cache-path ~/.cache/blok/deps/swift`. The
  executable links `libm` on Linux when packages are present (swift-collections calls `ceil`
  without linking it). SwiftPM links package products statically, so the image still copies only
  the binary and the Swift runtime libraries.
- **No lock yet.** The first build of a language whose nodes declare packages and that has no
  `locks/<lang>/` resolves once (as `blokctl deps lock`) and writes the lock there; commit it.
  A stale lock fails the frozen install with the native tool's message, after "run `blokctl deps
  lock --lang <lang>`". `blokctl build --out` copies `locks/<lang>/` with the worker, so an image
  stage that resolved still serves with the lock that fingerprints its build.
- **Tests.** `crates/blok-triggers/tests/polyglot_deps_{csharp,dart,swift}.rs` (with
  `BLOK_POLYGLOT_E2E=1`) build a handler that imports `Humanizer.Core`, `collection` and
  `swift-collections`, call it, check the second build is cached, and check a contract edited to
  another version fails until relocked. The deploy image test (`scripts/deploy-image-e2e`) gives
  the C#, Dart and Swift nodes those packages with committed locks (the C# one made with .NET 9).
