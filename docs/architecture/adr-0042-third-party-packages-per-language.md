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

## Implementation notes: shared core (BLOK-156)

- `crates/blok-triggers/src/polyglot/deps/mod.rs` holds the `DepsBackend` trait each language
  implements and `backend(lang)`, its registry. `uses_of` reads `uses.packages` from the contract
  beside each handler (so a build sees a contract edit), `wanted` merges them per language and
  refuses one package at two versions, naming both nodes.
- `locks/<slug>/` holds the tool's own lock files plus `packages.json`, the packages that lock was
  resolved for. A lock is fresh when `packages.json` equals the contracts' packages and every lock
  file is there (Java and Kotlin share `locks/jvm/`, so for them a superset is fresh).
  `blokctl check` reports any other state, and a leftover `locks/<slug>/` with no packages.
- `blokctl deps lock` resolves in `.blok/deps/<slug>/`, never in the build directory a running
  worker uses. `Job::ensure` (compiled languages) asks `deps::Plan::for_build` first: no packages,
  no change; otherwise the stale-lock check (relock under `blokctl dev`, `deps_not_locked`
  elsewhere), the lock digest mixed into the build fingerprint, then after writing the tree:
  `write_manifest`, the lock files copied over it (the lock wins), `install_frozen`, and every
  build step run with the backend's `cache_env`. A language with no build step calls
  `Plan::for_build`/`apply` itself.
- Dev hot reload: a language's generation also keeps the contracts' `uses.packages`, so a contract
  edit that changes them rebuilds (and relocks) that language only.
- `deploy init`: each compiled language's build stage runs `ENV BLOK_DEPS_CACHE=/root/.cache/blok/deps`,
  `COPY blok.json locks* /app/locks/` (always valid; `blok.json` is removed again) and, when
  `locks/<slug>/` exists, the backend's `docker_install`, all before `COPY . .`.
- `blokctl deps add` without a version asks the backend's `latest` (a default trait method that
  answers "give the version" until a language implements it).
- `scripts/deploy-image-e2e`: `handlers/<lang>.packages.json` goes into that node's
  `uses.packages`, the script runs `blokctl deps lock`, and `handlers/<lang>.expect` is the
  `package` value the route must answer.

## Implementation notes: Go

- Names are module paths (a dot in the first element), versions exact (`1.6.0` or `v1.6.0`).
- The generated `go.mod` requires each module at its version; `deps lock` writes the whole Go
  worker tree, runs `go mod tidy` and refuses a module the handlers import that no contract
  declares. The lock is the tidied `go.mod` and `go.sum`; builds run `go mod download` and then
  `go build` (read-only module mode), with `GOMODCACHE=~/.cache/blok/deps/go`.

## Implementation notes: Rust

- Names are crate names; the version is a Cargo requirement, optionally followed by
  `features=a,b`. `serde` and `serde_json` are always there for the shim; declaring them adds
  features or changes the requirement.
- The lock is the generated `Cargo.toml` and `Cargo.lock` (`cargo generate-lockfile`); builds run
  `cargo fetch --locked`, with `CARGO_HOME=~/.cache/blok/deps/rust` (a registry configured in
  `~/.cargo/config.toml` is not read there; set it in the cache's own `config.toml`).

## Implementation notes: Ruby and PHP (BLOK-157)

- Ruby names are gem names, versions RubyGems requirements (`"~> 3.0"`, `">= 1.2, < 2"`, each
  comma part its own `gem` argument). PHP names are `vendor/package`, versions any Composer
  constraint.
- Lock: `bundle lock` on the generated `Gemfile`; `composer update --no-install --no-scripts
  --no-plugins` on the generated `composer.json`.
- Install (`Plan::apply`, run only when the lock digest differs from `.blok-hash` in the build
  dir, so `serve` in an image installs nothing): Ruby writes `.bundle/config` (`BUNDLE_PATH:
  vendor/bundle`, `BUNDLE_FROZEN`) and runs `bundle install --standalone`; PHP checks every `ext-*`
  the lock requires against `php -m` (naming the package that needs it), then `composer install
  --no-dev --no-scripts --no-plugins --optimize-autoloader`.
- Load: the Ruby worker requires the standalone `vendor/bundle/bundler/setup.rb` instead of
  `bundler/setup` (exactly the locked gems on the load path, no Bundler at run time); the PHP
  worker requires `vendor/autoload.php`. Each gets the path as its first argument, and runs as
  before when its nodes declare no packages.
- Cache: `BUNDLE_USER_CACHE` with the global gem cache, `COMPOSER_CACHE_DIR`, both under
  `cache_root`.
- Image: `build-ruby` / `build-php` stages from `debian:trixie-slim` (the final image's own Ruby
  and PHP) with `ruby ruby-dev ruby-bundler build-essential`, or `php-cli unzip git` and Composer
  copied from `composer:2`. `docker_install` downloads the locked packages from `locks/<lang>/`
  alone (a manifest made from `packages.json`); `blokctl build --out` then installs offline and
  the final stage copies only `.blok/build/<lang>/` (`.blok-hash`, manifest, lock, `vendor`). With
  no packages the stage copies nothing.
## Implementation notes: Java and Kotlin (BLOK-159)

- One backend (`polyglot/deps/jvm.rs`) serves both languages and one lock, `locks/jvm/`.
  `deps::wanted` checks versions per lock folder, so a Java and a Kotlin node asking for different
  versions of one artifact fail; `blokctl deps lock` resolves both languages' packages together.
  A relock from one language's build under `blokctl dev` keeps the other language's locked packages
  (it cannot see that language's contracts); `blokctl deps lock` drops the ones no contract declares.
- Locking runs `maven-dependency-plugin:3.8.1:list` (pinned) on the generated `pom.xml` with
  `MAVEN_OPTS=-Dmaven.repo.local=~/.cache/blok/deps/jvm`, keeps the compile and runtime jars, and
  writes `jars.lock`, one `group:artifact:version[:classifier] <sha256>` line per jar, beside the
  core's `packages.json`. With `BLOK_MAVEN_REPOSITORY` set, the `pom.xml` names it as `central` for
  packages and plugins, so locking asks Maven Central nothing (credentials: the `central` server of
  `~/.m2/settings.xml`). A repository that answers 429 is retried for 50 s per file.
- Installing reads only the lock: each jar comes from the cache (Maven layout) or from
  `<BLOK_MAVEN_REPOSITORY or https://repo.maven.apache.org/maven2>/<group path>/<artifact>/<version>/`
  with `curl`, is checked against its SHA-256 (a mismatch fails the build),
  and is copied into the build generation's `deps/` as `<group>_<artifact>-<version>.jar`
  (`install_frozen`, run by `Job::ensure`). `generation_dir` does not see the lock digest, so the
  JVM build puts `jars.lock` in its tree: a relock gives a new generation and an unchanged one is
  offline.
- `javac` and `kotlinc` get `-cp deps/...`; the worker's classpath is its classes (and the Kotlin
  `handlers.jar`) then the jars. `deps/` is one of the run-time files, so `blokctl build --out` and
  the image copy it.
- `docker_install()` is empty and `deploy init` then writes no packages layer: the build stage's
  `blokctl build` fetches the locked jars itself.
- `latest` reads `<release>` from the artifact's `maven-metadata.xml` in the same repository.
## Implementation notes: Elixir (BLOK-160)

- Names are Hex names (`jason`, `phoenix_html`), versions Mix requirements (`~> 1.4`, `1.4.5`,
  `>= 1.0.0 and < 2.0.0`, `or`). The lock is `mix.lock`.
- `deps lock` writes `deps.json` (the merged packages, sorted) in `.blok/deps/elixir/` and runs the
  worker shim with `--blok-resolve`, which calls `Mix.install` there and copies the `mix.lock` it
  wrote. `MIX_HOME` and `HEX_HOME` point at `~/.cache/blok/deps/elixir/{mix,hex}`.
- Elixir has no build step, so the worker launch calls `Plan::for_build`/`apply` itself:
  `.blok/build/elixir/` gets `deps.json`, the locked `mix.lock`, `archives/` (`MIX_ARCHIVES`: Hex
  itself, which `Mix.install` needs to load a locked Hex dependency even offline) and `mix/`
  (`MIX_INSTALL_DIR`), installed by the shim's `--blok-install`. The fingerprint covers the lock
  digest and the shim; handler edits never reinstall. `Mix.install` keys an install by the package
  list, not the lock, so a new lock wipes `mix/` first.
- One shim does every Mix step, so the build and the worker (`--blok-deps <dir>` before the
  handler paths) compute the same `Mix.install` id and the worker finds the build's install.
- `Mix.install` also keys an install by Elixir and ERTS version, so the image's `build-elixir`
  stage runs on the final image's own base (`debian:trixie-slim` + Debian's `elixir`); its
  `docker_install` is empty (`true`) and the stage's `blokctl build` installs. Packages with C
  NIFs would also need `build-essential` in that stage; not added yet.
- With no package declared nothing is written under `.blok/build/elixir/` and the worker's
  command line is unchanged; `blokctl build --out` exports Elixir only when it has a build
  (`PolyLang::builds_without_packages`).
## Implementation notes: C#, Dart and Swift (BLOK-158)

- **C#.** Names are `NuGet` ids, versions a `NuGet` version or range. The generated
  `BlokWorker.csproj` lists them as `PackageReference`s with `RestorePackagesWithLockFile`; the
  lock is `packages.lock.json` (`dotnet restore --force-evaluate`). Builds run `dotnet restore
  --locked-mode` and `dotnet build --no-restore` with `NUGET_PACKAGES=~/.cache/blok/deps/csharp/packages`.
  The worker targets the framework recorded in the lock (the SDK's own when it has none) and sets
  `RollForward=LatestMajor`, so a lock made with .NET 9 builds with the image's .NET 10 SDK and runs
  on its runtime; relock to move the framework.
- **Dart.** Names are pub names, versions pub constraints. Without packages the worker keeps its
  written `package_config.json` and never runs `pub`. With packages, `pubspec.yaml` has the worker's
  `blok` package as a path dependency plus each package; the lock is `pubspec.lock` (`dart pub
  get`), and builds run `dart pub get --enforce-lockfile` (`PUB_CACHE=~/.cache/blok/deps/dart`)
  before `dart compile exe`.
- **Swift.** The name is the package URL; the value is `"<exact version> <product> [<product>...]"`.
  Each URL becomes `.package(url:exact:)`, and each handler's target depends on the products its
  own node names (by the package identity, the URL's last segment without `.git`), so a handler
  cannot import a package its contract leaves out. Two nodes that share a package give the same
  value (one version per app). The lock is `Package.resolved` (`swift package resolve`); builds run
  `swift package resolve` and `swift build` with `--force-resolved-versions` and `--cache-path
  ~/.cache/blok/deps/swift`. The executable links `libm` on Linux when packages are present
  (swift-collections calls `ceil` without linking it).
- C# and Swift write the whole project in the worker tree (`write_manifest` writes one only in
  `deps lock`'s folder, where none exists), since its targets and framework come from the build.
  None of the three can install from the lock alone, so their `docker_install` is `true` and the
  stage's `blokctl build` downloads into the same cache.
