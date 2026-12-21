# ADR 0026: `blokctl dev --vm` runs workers in a microVM built like the production image

- Status: Accepted (opt-in with `--vm`)
- Date: 2026-12-13
- Scope: `blokctl dev`, the new `blok-vm` helper, the image steps of `blokctl deploy init`; `serve` unchanged

## Context

`blokctl dev` runs handlers with the developer's own Node.js or Python, on the developer's OS. Production
runs them in the Linux image `blokctl deploy init` writes. The two differ where it hurts:

- A package with a native addon installed on a Mac carries a macOS binary. The same `node_modules`
  fails on Linux ("Cannot find native binding"), and the Linux one fails on the Mac.
- The runtime's version, glibc, OpenSSL and V8 are whatever the developer installed.
- A cloned project needs its runtimes installed before it runs.

A prototype ran the Node.js worker unchanged inside a libkrun microVM, on a Linux root filesystem made
from the production image's steps. On an Apple Silicon Mac every version the worker reports (Linux
arm64, Node.js, glibc, OpenSSL, V8, libuv) matched the production container's, and a handler hashing
with `@node-rs/argon2` (a native addon) returned the same bytes in both. With one VM per worker, 64
requests at once served 8,200 req/s against 14,700 natively.

## Decision

`blokctl dev --vm` runs the Node.js and Bun workers of a project inside a libkrun microVM
(Hypervisor.framework on macOS, KVM on Linux) whose root filesystem is built from the same steps as the
production image. `blokctl serve` and every production target stay plain processes. `--vm` stays opt-in
for now (see "Default").

**The VM.** `blok-vm`, a small helper, loads libkrun at run time and becomes the VM. The project folder
is shared at the same path (virtiofs), so handler paths need no mapping; the worker's stdin and stdout
are the VM's console; outbound TCP goes through the host's sockets (TSI).

- libkrun passes the guest's command line through the kernel's, which is size-capped and breaks on
  quotes. The helper writes the guest's start-up (mounts, `cd`, the command) to a script in the root
  filesystem, kept per start-up, and runs it.
- The environment goes in a file of its own, mode 0600, one per start, that the guest reads and deletes
  first: it may hold secrets, which must not stay on disk.
- The guest asks the host's own nameservers, over TCP (`options use-vc`): TSI carries TCP only.
- libkrun opens libkrunfw by its bare name, which the loader does not look for beside libkrun. The
  helper re-runs itself with libkrun's folder on the loader's path: set by `blokctl`, that variable
  would not survive a system program in between (macOS drops `DYLD_*` there).

**libkrun and the helper.** BLOK publishes them, so a machine needs nothing but `blokctl`. A release of
their own (tag `blok-vm-v<N>`, built by `.github/workflows/blok-vm-release.yml`) holds, per target, a
`blok-vm-<target>.tar.gz` with libkrun built without its GPU support (so it needs only
Hypervisor.framework or KVM, none of Homebrew's GPU libraries), libkrunfw and `blok-vm`, and its
SHA-256. libkrunfw carries a Linux kernel (GPL-2.0): its source and the kernel's are attached to the same
release.

- `blokctl` keeps each bundle's SHA-256 in its source (`dev_vm_bundle.rs`). A hash exists only once the
  bundle is built, so a bundle release comes first and the `blokctl` release that lists its hashes after.
  A new bundle is a new tag and a new folder, so two `blokctl` versions never share one. Until the
  first bundle release that list is empty, and `blokctl` says how to install libkrun by hand.
- `blokctl` looks for `blok-vm` at `BLOK_VM_HELPER`, beside itself (a source build), then in
  `~/.blok/vm/blok-vm-v<N>/`; for libkrun at `BLOK_VM_LIBKRUN`, in that folder, then where Homebrew and
  Linux distributions install it.
- Missing either, it downloads its target's bundle into that folder. It prints the size first, checks the
  SHA-256, and unpacks beside the folder before renaming it in, so a download cut short never looks
  installed. Without a bundle for its target it says how to install libkrun by hand.
- libkrun runs on Apple Silicon Macs and on Linux: the bundles are `aarch64-apple-darwin`,
  `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`. They pin libkrun 1.19.8 and libkrunfw
  5.6.4, the versions measured below, and are built for macOS 14 or later.
- libkrun and libkrunfw sit in the same folder, as the helper's re-run needs. On macOS `blokctl` copies
  the helper to `~/.blok/vm/bin` and signs the copy ad hoc with the hypervisor entitlement, again
  whenever the helper changes: no Apple account signs anything.

**The image.** `blokctl` pulls the production base image (`debian:trixie-slim`) for the host's
architecture from Docker Hub, checks each layer against its digest and unpacks it. It then runs, inside
the VM, the run-time steps `deploy init` writes for the project's runtimes. One function returns those
steps for both; the generated Dockerfiles are byte for byte what they were. Before those steps the VM
gets what a container gets for free:

- The host unpacked the files as its own user; they go back to root. libkrun's virtiofs keeps the
  guest's owner and mode in extended attributes, so `dpkg` works as root.
- `/tmp` and `/var/tmp` get mode 1777: apt verifies signatures as its own user there.

The image is kept per base, architecture and script in `~/.blok/vm/images/`. On macOS that folder is a
case-sensitive APFS volume of its own (a sparse image), since a Linux tree has names that differ only
in case.

**Packages.** The project's package files are copied to `.blok/vm/packages/`. The VM runs the production
image's package step there (`npm ci --omit=dev`, or `bun install --production`), so a devDependency a
handler imports fails in dev as it would deployed. That `node_modules` is mounted over the project's
inside the guest, and installed again when a package file or the image changes. The project's own
`node_modules` stays the developer's, for their editor and tests. New projects ignore `.blok/vm/` in
`.gitignore` and `.dockerignore`.

**Workers.** One VM per language. A Node.js or Bun worker takes many requests at once (ADR 0025), so a
VM launch caps its pool at one process (`WorkerLaunch::max_processes`). Hot reload boots a new VM and
swaps it in like any worker. Python, Ruby, PHP, Elixir and the compiled languages run in the VM too
(addenda below).

**Default.** `--vm` stays opt-in until the first bundle release is out, its hashes are in `blokctl`, and
a clean Apple Silicon Mac and a Linux host with KVM run `dev --vm` from it with nothing else installed.
Then `blokctl dev` runs the Node.js and Bun workers in the VM when the machine has a hypervisor
(`kern.hv_support` on macOS, a writable `/dev/kvm` on Linux), and natively otherwise (Windows, Intel
Macs, Linux without KVM, most CI, or no network for the first download), saying why in one line;
`--no-vm` keeps them native. The VM is what lets a cloned project run without Node.js installed, with the
production image's packages; it costs a 70 s first start per machine and set of runtimes, and 4–8% of
throughput.

## Consequences

Measured on an Apple Silicon Mac with release builds, each request an echo handler, `ab`, 3 rounds. The
VM ran Node.js 26, the native worker the host's Node.js 24.

- The first `dev --vm` of a fresh clone with a native addon took 70 s: 6 s to create the volume, pull
  and unpack the base; 60 s for apt and Node.js inside the VM; 3 s for `npm ci`. The handler then
  returned the same argon2 digest as the production container.
- With the image built, `dev --vm` listened in 0.04 s and answered its first request in 0.30–0.49 s,
  against 0.10–0.11 s natively: the VM boots when the first request needs it.
- One request at a time took 0.225–0.262 ms against 0.156–0.163 ms natively.
- 64 at once served 19,010–19,590 req/s, against 20,120–20,830: one VM holding one worker loses 4–8%,
  where the prototype's one VM per worker lost 44%.
- The VM, after that load and an argon2 request, had a 283 MB footprint.
- A hot reload of the Node.js handlers booted and swapped in a new VM in 316 ms.
- A Node.js upgrade, a new apt package or a new runtime in `blok.json` is a new image, built once.
- Built as the workflow builds it, the Apple Silicon bundle is 15.3 MB. libkrun without its GPU support
  is 4.1 MB and links only Hypervisor.framework, libiconv and libSystem. libkrunfw was Homebrew's 5.6.4:
  its kernel build was left to the workflow.
- With that bundle on a local server, the first `dev --vm` of a project without packages, in an empty
  `~/.blok/vm`, printed the size, downloaded and checked the bundle, built the image and listened in
  38 s. Its handler answered from Linux arm64 in 0.20 s. The next start downloaded nothing.

## Not decided here

- A bundle for musl Linux (Alpine): `blokctl` has no musl build either.
- Refreshing an image when the base tag moves: today it is rebuilt only when its steps change.
- Running the worker as the production image's `blok` user rather than root.
- Several workers in one VM (each language has its own).
- Windows.
- An x86-64 production image built on an Apple Silicon Mac: the VM runs Linux arm64. The image runs
  `npm ci` itself, so its native addons are right, but dev and production are not the same machine.

## Addendum (2026-12-20, BLOK-94): Python in the VM

- The Python worker runs in the VM like Node.js and Bun: one VM, one process (a Python worker takes
  one request at a time, but each process would be a whole VM). `dev --vm` no longer needs Python
  on the host, only in `blok.json`.
- The VM's image already came from `runtime_steps`, the steps the Dockerfile runs, so it has the
  image's `python3` and `python3-pip`. `requirements.txt` installs with the image's own command
  (`PIP_INSTALL` in `deploy.rs`, shared by both) plus `--target .blok/vm/python/site-packages`,
  run from the project folder so a relative path in it resolves, again only when the file or the
  image changes; the guest runs `python3` with that folder on `PYTHONPATH`.
- Not yet in the VM: Ruby, PHP and Elixir (their interpreters are in the VM's image already, from
  the same package list, but their workers are launched by the polyglot code, which `--vm` does not
  wrap yet), and the compiled languages, whose toolchains the production image keeps in build
  stages of their own images (`golang`, `rust`, `swift`, `eclipse-temurin`, `dotnet/sdk`, `dart`),
  not in the base the VM boots.

## Addendum (2026-12-21, BLOK-154): every language in the VM

`dev --vm` now runs the worker of every language `blok.json` runs locally (a language reached over
gRPC is left to its sidecar), and the host needs none of their runtimes or compilers.

- **Ruby, PHP and Elixir.** The polyglot workers take a host (`PolyglotHost` in `blok-triggers`):
  where a language builds and how its launch starts. `DevVm` is that host. It runs each launch in
  a VM on the production base, the interpreter named by its file name, so a `BLOK_RUBY_BIN` that
  points into the host never reaches the guest. Their interpreters were already in that image
  (`apt_packages`).
- **The compiled languages are built where production builds them.** `deploy.rs` keeps one table
  of build images (`toolchain`: the `ARG` defaults, the `FROM` image and the setup, such as
  Kotlin's `kotlinc`); `build_image` reads the same table for `dev --vm`, and a test checks each
  against the Dockerfile's `FROM` with its `ARG`s substituted. `dev --vm` pulls that image (Docker
  Hub or `mcr.microsoft.com`, signing in as the registry's `WWW-Authenticate` asks, whiteouts
  applied layer by layer), keeps its `ENV` in `/.blok-image.env` (unpacked layers lose it), and runs
  the setup in the VM, once per image.
- **Only the compiler runs in the VM, not `blokctl`.** The host writes the worker's sources and
  checks its fingerprint as it does natively; each compiler call goes to a VM of its build image.
  `blok_triggers::route_tools` points `tool_binary` at `.blok/vm/bin/`, where `dev --vm` writes one
  script per compiler (`go`, `cargo`, `swift`, `javac`, `kotlinc`, `dotnet`, `dart`) that runs it
  in that VM, in the same folder, with the image's `ENV` first. Kotlin's image has `javac` too and
  serves Java's. Packages (ADR 0042) install there with the build's own commands from the same
  `locks/<lang>/`; their cache is `.blok/vm/deps/<lang>`, since the VM sees only the project. A
  relock (`deps lock` under `dev`) runs its resolver there too.
- **The Linux build stays apart.** The workers build in `.blok/vm/build/<lang>/`; `.blok/build/`
  stays the host's native build, so `dev` without `--vm` never runs a Linux binary.
- **Where a worker runs.** Go, Rust and Dart binaries, and Java and Kotlin on the image's
  `openjdk-21-jre-headless`, run on the production base, as deployed. The C# and Swift workers run
  on their build image: the final image copies the .NET runtime and Swift's libraries from those
  images, which the base the VM boots does not have.
- **Hot reload** rebuilds a language as before; its compiler calls go to the VM, and the new worker
  starts in a new VM.
- The toolchains' own caches (Go's build cache, NuGet, the pub cache) live in the build image's
  folder in `~/.blok/vm/images/`, shared by every project on the machine: dev only.

Verified without a VM (the machine that wrote this has no KVM): unit tests cover the launches, the
compiler scripts, each build image against its Dockerfile stage, registry references and
challenges, the image `ENV` file and whiteouts. Under Docker, with a clean environment as the guest
has: Kotlin's setup on `eclipse-temurin:21-jdk`, then `kotlinc` and `javac` found through
`/.blok-image.env`; the production base's packages for Ruby, PHP, Elixir and the JRE on
`debian:trixie-slim`, which parse the three worker shims and run the Kotlin-built jar. Not yet run:
a real `dev --vm` with these languages, the pull from `mcr.microsoft.com`, and the Go, Rust,
Swift, C# and Dart build images.
