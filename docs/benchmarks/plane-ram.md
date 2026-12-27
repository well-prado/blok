# Plane on BLOK against the official Plane (BLOK-52, FORGE-56)

[Plane on BLOK 3](https://github.com/well-prado/plane-on-blok) serves Plane's own web app with its
backend rewritten as BLOK workflows. This page compares the two as
[every example is compared](../guides/modular-projects.md#comparing-a-port-with-its-original).

## What is compared

| | |
|---|---|
| Original | Plane Community, the `stable` images of 2026-12-21, installed as its self-hosting file does |
| Port | FORGE-56 (blok-forge pull request 82), BLOK 3.0.0-beta.21 |
| Date and machine | 2026-12-23, 4 vCPUs and 16 GB, one system up at a time, clients on the same machine |
| Data | 500 work items in one project, made through each API; Postgres 15.7 on both sides |

## Same work

Every request Plane's web, admin and public-page apps make, and that Plane's API answers, has a
workflow in the port, and the answers were compared call by call. The port sends no email, has no
sign-in through Google, GitHub, GitLab or Gitea, and has none of what Plane sells in its paid plans.
Pages are edited together on both sides; the port does it without a separate service.

## Architecture

| | Official Plane | Port on BLOK 3 |
|---|---|---|
| Containers | 12 | 2 (the app and Postgres) |
| Backend | Django, Celery and a Node.js service | BLOK workflows, SQL, 11 nodes in TypeScript |
| Also runs | RabbitMQ, Redis, object storage, a proxy | Nothing |
| A request | Proxy, gunicorn, Django view and serializers, Postgres | BLOK, a workflow of a few steps, Postgres |

## Code

Lines that are not blank, without tests and the web app.

| Official Plane | Lines | Port on BLOK 3 | Lines |
|---|---|---|---|
| Python of `apps/api` | 65,645 | TypeScript of the nodes | 510 |
| Python migrations | 22,751 | SQL, queries | 2,176 |
| TypeScript of `apps/live` | 4,033 | SQL, migrations | 2,220 |
| | | Workflows and schemas (JSON) | about 20,000 |

Django writes most of its migrations by itself. The original also does more: email, sign-in through
other services, background exports. The port's JSON is data, one file per behaviour, which
`blokctl check` verifies. Of its 1,129 steps, 65 % run nodes that come with BLOK.

## Memory and speed

16 signed-in clients for a minute: 40 % list 100 work items, 40 % open one, 10 % edit one, 10 % create
one. The official API ran three times: with its default of one gunicorn worker, with one per CPU, and
with the 2 × CPU + 1 that gunicorn's documentation suggests. Memory is what `docker stats` reports, in MiB.

| | Official, 1 worker | Official, 4 workers | Official, 9 workers | Port on BLOK 3 |
|---|---|---|---|---|
| Memory at rest | 1453 | 1406 | 1719 | **291** |
| Requests per second | 14 | 24 | 27 | **128** |
| p50 (ms) | 1160 | 700 | 581 | **108** |
| p95 (ms) | 1537 | 1304 | 970 | **276** |
| p99 (ms) | 1704 | 1779 | 1325 | **364** |
| Failed requests | 0 | 0 | 0 | 0 |

Under load, the peak was 1642 with 4 workers, 2030 with 9, and 477 for the port. Against its best run,
the port answers 4.7 times the requests with less than a quarter of the memory.

At rest, by container:

| Official Plane, 4 workers | MiB | Port on BLOK 3 | MiB |
|---|---|---|---|
| Celery worker | 379 | BLOK (API, web app, live editing, jobs) | 109 |
| API | 276 | Postgres | 182 |
| Live (editing together) | 155 | | |
| RabbitMQ | 151 | | |
| Celery beat | 149 | | |
| Space (public pages) | 106 | | |
| Object storage | 79 | | |
| Postgres | 54 | | |
| Proxy, web, admin, Redis | 58 | | |

## On 3.0.0-beta.43, 2026-12-27

The port as of 2026-12-27 (plane-on-blok `260200f`), the same official images, load and method, on another cloud container with 4 vCPUs
(Xeon 2.30 GHz) and 15 GB. One run of each:

| | Official, 1 worker | Official, 4 workers | Official, 9 workers | Port, beta.42 | Port, beta.43 |
|---|---|---|---|---|---|
| Memory at rest (MiB) | 1413 | 1393 | 1704 | 351 | **374** |
| Peak under load (MiB) | 1484 | 1762 | 2020 | 606 | 614 |
| Requests per second | 19 | 33 | 32 | 138 | **161** |
| p50 (ms) | 851 | 238 | 485 | 86 | **75** |
| p99 (ms) | 2986 | 1401 | 1012 | 346 | **280** |
| Failed requests | 3 of 1,111 | 0 | 0 | 0 | 0 |

Against the official API's best run, the port answers 4.9 times the requests with about a third of the memory at the peak. **The port now takes more memory
than on 2026-12-23** (374 against 291 at rest): the app is 178 MiB of it, it was 109. It gained routes since, and BLOK itself grew.
With one run each, the difference between beta.42 and beta.43 in speed is within what a run varies.

## Repeat it

```sh
git clone https://github.com/well-prado/blok && blok/bench/plane-ram/run.sh
```

It needs Docker with Compose and git, and takes about 15 minutes, most of it the official
migrations. It clones the public port; `PLANE_APP=<folder>` measures another copy, `WORKERS="1 4"`
picks the official runs, and `SECONDS_OF_LOAD` and `CLIENTS` set the load.

## What this does not say

- **It compares two systems, not Python with Rust or Django with BLOK.** Much of the difference is in
  how each builds an answer: the port asks Postgres for the finished JSON.
- One run of each, on one machine that also ran the clients. Expect other numbers on yours, and
  compare the proportions.
- The load is four calls out of hundreds. Others were compared for what they answer, not timed.
- The port's Postgres is measured at rest after its load of 500 work items, and holds more memory
  than the original's, which was restarted between runs.
- "Plane" is a name of Plane Software, Inc., which did not take part in this.

The numbers published on 2026-12-21 (1278 against 184 MiB, 11 against 124 requests per second) were of
an earlier port, without a quarter of the calls, and of the official API with one worker only.
