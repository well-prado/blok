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
production image. `blokctl serve` and every production target stay plain processes. `--vm` is opt-in
until BLOK publishes libkrun with its releases (see "Not decided here").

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

**libkrun and the helper.** `blokctl` looks for libkrun at `BLOK_VM_LIBKRUN`, `~/.blok/vm/lib`, then
where Homebrew and Linux distributions install it, and fails with how to install it. `blok-vm` sits
beside `blokctl` (or at `BLOK_VM_HELPER`). On macOS `blokctl` copies it to `~/.blok/vm/bin` and signs the
copy ad hoc with the hypervisor entitlement, again whenever the helper changes.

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
swaps it in like any worker. Python and the compiled languages run natively.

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

## Not decided here

- Publishing libkrun: a bundle per OS and architecture (libkrun built without its GPU support, libkrunfw,
  `blok-vm`) in BLOK's releases, downloaded on first use and checked against a SHA-256 in `blokctl`.
  libkrunfw contains a Linux kernel (GPL-2.0), so the release links its source. With it, `--vm` can
  become the default, falling back to native workers without a hypervisor (Windows, Linux without
  `/dev/kvm`, most CI).
- Refreshing an image when the base tag moves: today it is rebuilt only when its steps change.
- Running the worker as the production image's `blok` user rather than root.
- Python and the other languages in the VM (several workers in one VM).
- Windows.
- An x86-64 production image built on an Apple Silicon Mac: the VM runs Linux arm64. The image runs
  `npm ci` itself, so its native addons are right, but dev and production are not the same machine.
