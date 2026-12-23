# ADR 0058: Apps that sleep on your own hosts

Status: accepted (2026-12-23). Issue: CLOUD-263. Builds on ADR 0057.

## Context

On a BLOK Cloud host (`blokctl agent`) an idle app keeps its memory. Stopping it frees the memory, but
the next request waits for a whole start. ADR 0057 lets a host save the app's memory and bring it back.
What is left is who decides, what holds the request meanwhile, and what does the freezing.

## Decision

**gVisor under Podman.** An instance whose config has `"sleep": {"afterSecs": N}` runs under `runsc`
(`/usr/local/lib/blok-gvisor`, installed by `crates/blok-cloud-core/install-gvisor.sh`). It stays the Quadlet unit it
was, with a small script of its own as Podman's OCI runtime. `runsc checkpoint` writes the sandbox to
`/var/lib/blok-agent/frozen/<instance>/image` and **ends the process**. The next start of the same unit
makes a new container, and the script restores the image into it.

**The edge holds the request.** The instance publishes no port. `blokctl edge` listens on its address
instead (`gates` in `edge.json`) and passes requests on while the gate is open. A request that finds it
shut waits up to 60 s, then gets `503` with `Retry-After: 5`. The agent asks the edge who waits
(`GET /gates/held`, a long poll), wakes the instance and opens the gate.

**Falling asleep**, in this order, so that nothing answered is lost:

1. the gate has been idle for `afterSecs`, and no work is due in the next 30 s;
2. the gate shuts, only if it is still idle; a request from here on waits;
3. `POST /__blok/freeze`: the app answers 200 only with nothing under way and every database
   connection closed. On 409 the gate opens again, and it is tried later;
4. `runsc checkpoint` ends the process.

**Waking.** A request, or one second before the app's next run, job (`nextAt`) or cron (`nextCronAt`).
A restored app must answer `/health` within 5 s. If it does not, or the restore fails, the unit starts
the app from nothing and the request still waits for it.

**An image is used once, in the boot it was made in.** It is renamed before the restore, so a second
start never brings back an older state. After a reboot the app starts cold.

**The database is never in the image.** It runs outside the sandbox. A proof on another platform
(CLOUD-262) froze Postgres together with its app, and rows confirmed after the snapshot were lost
in 5 of 5 rounds. Here nothing is confirmed after the snapshot: the gate is shut, the app has no
connection, and the process ends with the checkpoint.

## Limits

- Without gVisor, or with an edge that has no gates (Caddy, an older `blokctl edge`), the instance runs
  as any other and the agent's log says why. An instance already running changes at its next start.
- A sleeping instance still counts in the host's capacity: it must fit when it wakes.
- The image holds the app's memory, secrets included. Its folder is root's only (0700).
- WebSocket and SSE clients keep the instance awake while they are connected.
- Files in `/tmp` are in the image; a cold start loses them, as any restart does.

## Evidence

- `crates/blok-cli/tests/resilience_sleep.rs` (in CI): the real agent, edge, `serve` and Postgres, with
  a runtime that stops processes. Requests sent while the app falls asleep are all answered, and each
  order is charged once. An app lost while asleep starts cold. The edge and the agent can be restarted
  while it sleeps.
- `scripts/resilience/sleep-podman.sh` (in CI, on a virtual machine with systemd): the same with
  Quadlet, Podman, gVisor and Postgres outside. By hand on
  2026-12-23, in a container with 4 CPUs and the app at 0.5 CPU, starting the unit's own command without
  systemd: 30 of 30 wakes answered, p50 240 ms and p95 266 ms from the request to its answer; 30 orders
  sent around the freezes (24 found the app asleep), each charged once per step; a damaged image
  started cold in 934 ms.

## Alternatives

- **CRIU** (Podman's own `checkpoint`): not packaged on Ubuntu 24.04, and it restores into the host's
  kernel, so the image depends on it.
- **The cgroup freezer** (`podman pause`): wakes at once but frees no memory by itself.
- **zeropod**: does this for Kubernetes with CRIU; our hosts have no Kubernetes.
- **Caddy holding the request**: it retries a dead upstream, but nothing tells the agent that a request
  waits, or the edge that it may go.
