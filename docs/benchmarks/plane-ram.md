# Plane on BLOK against the official Plane: memory (BLOK-52)

The [port of Plane to BLOK 3](https://github.com/well-prado/blok-forge/tree/main/plane) serves
Plane's own web app from one process. This measures what each needs in memory to do the work below.

## Results, 2026-12-21

One machine with 4 vCPUs and 16 GB, one system up at a time. MiB as `docker stats` reports them.

| | Official Plane | Port on BLOK 3 | Difference |
|---|---|---|---|
| Containers | 12 | 2 | |
| At rest, 500 issues | **1278** | **184** | 6.9 times less |
| Peak under load | **1357** | **336** | 4.0 times less |
| At rest, without the database | 1208 | 77 | 16 times less |
| Requests per second | 11 | 124 | |
| p50 / p95 / p99 (ms) | 1454 / 1934 / 2049 | 100 / 271 / 326 | |

No request failed on either side.

Where the memory goes at rest:

| Official Plane | MiB | Port on BLOK 3 | MiB |
|---|---|---|---|
| Celery worker | 401 | BLOK (API, web app, jobs) | 77 |
| API (Django, 1 gunicorn worker) | 160 | Postgres | 108 |
| Live (collaborative editing) | 155 | | |
| Celery beat | 147 | | |
| RabbitMQ | 130 | | |
| Space (public pages) | 107 | | |
| Postgres | 70 | | |
| Object storage | 63 | | |
| Proxy, web, admin, Redis | 45 | | |

## What this does not say

- **The two do not have the same features.** On 2026-12-22, 79 of the 331 calls the web app makes to
  the official Community API had no route in the port (among them actions on comments, cycles, views,
  pages and members), it did not send webhooks or notifications, and it had no real-time
  collaborative editor (the official `live` service). The numbers hold for the calls measured, no
  more; the [port's README](https://github.com/well-prado/plane-on-blok#what-is-missing) keeps the
  list. Only the services the port needs run beside it. Leaving `live`, `space` and object
  storage out of the official total still leaves 953 MiB at rest.
- **The speed line is not a race between frameworks.** The official API runs as its self-hosting
  file ships it, with one gunicorn worker; more workers answer more requests and take more memory
  (about 160 MiB is what the one takes, master process included). The load is there so that memory
  is measured while both work.
- The port kept its peak for more than ten times the requests in the same minute, so its Postgres
  cached more. At an equal request rate its peak would be lower.

## How it runs

```sh
PLANE_APP=<blok-forge>/plane TOOLS=<folder with blokctl and bun> bench/plane-ram/run.sh
```

`official.yml` runs the images Plane publishes, with the defaults of its self-hosting file, and
`port.yml` runs the port with the same Postgres 15.7. For each system, `load.ts` signs up, creates a workspace,
a project and 500 issues, waits a minute and reads the memory. Then 16 signed-in clients work for a
minute (40 % list 100 issues, 40 % open one, 10 % edit one, 10 % create one) while the memory is
read in a loop; the peak is the highest total. The run takes about 12 minutes, most of it the
official migrations.
