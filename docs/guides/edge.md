# BLOK's edge: HTTPS in front of your apps

BLOK ships its own edge (plan P1-7): TLS termination with a certificate per hostname (SNI), a
reverse proxy by host with WebSocket and streamed (SSE) bodies, `:80` redirected to `https`, and
upgrades without dropping a request. It comes in two forms:

- **In front of one app:** an `"edge"` section in the app's `blok.json` makes `blokctl serve`
  listen on `:443` and `:80` and proxy to its own listener on loopback.
- **In front of several apps:** `blokctl edge --config edge.json` is one process serving many
  apps by hostname, configured by a file it watches.

Both are built on the `blok-router` crate; nothing of it enters the engine. Operating it (upgrade, crash,
backup and restore, a renewal that fails) is in the [runbook](../runbooks/edge.md).

## One app: `blok.json` `"edge"`

```json
{
  "name": "shop",
  "version": "0.1.0",
  "edge": {
    "domains": ["shop.example.com", "www.shop.example.com"],
    "certs": [{ "cert": "certs/fullchain.pem", "key": "certs/privkey.pem" }],
    "static": { "dir": "public" },
    "maxRequestBody": 10485760,
    "drainTimeout": "30s"
  }
}
```

| Key | Meaning |
| --- | --- |
| `domains` | The hostnames the app answers (exact names). Required, except [behind a proxy](#behind-a-proxy-that-terminates-tls). |
| `certs` | Certificates from files, paths relative to `blok.json`. Each is served for its own DNS names (subjectAltName) unless it lists `hosts`. |
| `acme` | `{ "email", "directory"?, "storage"?, "caRoots"? }`: certificates from an ACME CA (see [ACME](#acme)). |
| `static` | `{ "dir" }`: files a `GET`/`HEAD` gets from the edge before the app is asked. |
| `listen`, `httpsPort`, `httpPort` | Where the edge listens: `0.0.0.0`, `443` and `80` by default. Use high ports to try it without root. |
| `maxRequestBody` | Largest request body in bytes (413 past it). |
| `compress` | `false` turns off gzip and brotli (see [Compression and files](#compression-and-files)). |
| `drainTimeout` | How long a stopping edge lets requests in flight finish (`30s`). |

`blokctl serve --port 8080` then listens on `:8080` for the app itself (bind it to `127.0.0.1`
with `--host 127.0.0.1` to keep it off the network), on `:443` for HTTPS and on `:80`, which
answers `308` to the same URL over `https` except `/.well-known/acme-challenge/`. Requests reach
the app with `X-Forwarded-Proto: https` and `X-Forwarded-For` set to the caller, so `rateLimit`
and `${request.ip}` see the real client.

Every certificate is checked before it is served: its key matches the leaf, its names cover the
hosts it is given for, it is valid now, it allows server authentication and its chain reaches its
issuer (upload `fullchain.pem`). A key file must be readable by its owner only (`chmod 600`).

`blokctl check` validates the section: each domain is a hostname, the ACME email is an address,
each certificate file exists, parses and passes the checks above. A domain no certificate covers
is a note: its TLS handshakes would fail.

Studio has an **Edge** page (`/__blok/api/edge`): the routes, whether each upstream answers now
(and whether the proxy is resting it after a refused connection), each certificate's hosts and
expiry (flagged under 21 days), ACME, and the last configuration it refused. Without an `edge`
section the page says the edge is off.

### Behind a proxy that terminates TLS

On BLOK Cloud, or behind any load balancer that has the certificates, the edge needs no domains:

```json
{ "edge": { "behindProxy": true, "drainTimeout": "20s" } }
```

It listens on `serve`'s own `--host` and `--port` over plain HTTP, answers every host (a platform's
health checks use the container's address), and the app moves to a free port on loopback. The
`X-Forwarded-*` headers the proxy sent reach the app as they came, so make sure only that proxy can
reach the port: `BLOK_ORIGIN_SECRET` still refuses a request without the secret, and logs its method,
path (never the query), user agent and address, up to 10 lines a minute. When something in between turns an
encoded slash into a plain one (`/files/a%2Fb`, as Azure Container Apps does), the proxy that holds the secret can send
the path as it came in `x-blok-path`: the app routes by it when the two differ in nothing but those slashes. `static`,
`maxRequestBody`, `compress` and `drainTimeout` work as above; `domains`, `certs`, `acme` and the ports
belong to the proxy in front, and `blokctl check` refuses them here.

On SIGTERM the edge drains first and the app keeps answering it until then, in both forms.

## Several apps: `blokctl edge`

```json
{
  "$schema": "https://raw.githubusercontent.com/well-prado/blok/main/schemas/v1/edge.schema.json",
  "listen": { "https": "0.0.0.0:443", "http": "0.0.0.0:80", "admin": "127.0.0.1:9180" },
  "routes": [
    { "hosts": ["shop.example.com"], "upstreams": ["127.0.0.1:8081", "127.0.0.1:8082"] },
    { "hosts": ["api.example.com"], "upstreams": ["10.0.0.7:8080"], "maxRequestBody": 1048576 },
    { "hosts": ["docs.example.com"], "static": { "dir": "sites/docs" } }
  ],
  "certs": [
    { "cert": "certs/shop.pem", "key": "certs/shop.key" },
    { "cert": "certs/wildcard.pem", "key": "certs/wildcard.key", "hosts": ["*.example.com"] }
  ],
  "drainTimeout": "30s",
  "trustedProxies": []
}
```

```bash
blokctl edge --config edge.json --check   # read and check the file, print what it serves
blokctl edge --config edge.json           # serve until SIGTERM or Ctrl-C, then drain
```

- `listen`: `https` (TLS), `http` (redirects to `https` when there is an `https` listener,
  otherwise proxies) and `admin`. Absent, `https` is `0.0.0.0:443` and `http` `0.0.0.0:80`.
- `routes`: each with `hosts` and `upstreams` (`host:port`, round robin; one that refuses a
  connection is skipped for a few seconds and the request goes to the next), an optional `static` folder, `maxRequestBody` and
  `compress`. A route with only a `static` folder answers 404 for a path that names no file.
  `"redirectHttp": false` proxies the route on the `http` listener instead of redirecting it, for a
  host that has no certificate yet. `"retryFor": "5s"` keeps a request trying for that long when every
  upstream refuses it, as while an app starts again (without it, 502 after one round). A route with
  `"upstreams": []` is an app with nothing running: 503. An empty `routes` is valid: every host gets 421.
- `certs`, `acme`, `drainTimeout`: as in `blok.json`, paths relative to the file.
- `skipBadCerts`: with `true`, a certificate that fails its checks is left out and the others are
  served, instead of the whole file being refused; its host is served on the `http` listener.
  `/status` lists it in `skippedCertificates`. For a machine whose certificates have several owners.
- `responseTimeout`: longest wait for an app to start its answer (`1m`), then 504.
- `challenges`: `[{ "token", "keyAuthorization" }]`, HTTP-01 answers for certificates something else
  is issuing (BLOK Cloud's control plane does it for its hosts). Not together with `acme`.
- `trustedProxies`: load balancers in front of the edge whose `X-Forwarded-For` chain is kept.

The file is the schema [`schemas/v1/edge.schema.json`](../../schemas/v1/edge.schema.json)
([reference](../reference/edge.md)).

### Try it on this machine

High ports need no root, and a certificate you sign yourself is enough for `curl`:

```bash guide-test
mkdir -p certs site && echo '<h1>docs</h1>' > site/index.html
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 30 \
  -subj "/CN=docs.example.com" -addext "subjectAltName=DNS:docs.example.com" \
  -addext "basicConstraints=critical,CA:FALSE" \
  -keyout certs/docs.key -out certs/docs.pem
chmod 600 certs/docs.key
```

```json file=edge.json
{
  "listen": { "https": "127.0.0.1:18443", "http": "127.0.0.1:18080", "admin": "127.0.0.1:19180" },
  "routes": [{ "hosts": ["docs.example.com"], "static": { "dir": "site" } }],
  "certs": [{ "cert": "certs/docs.pem", "key": "certs/docs.key" }]
}
```

```bash guide-test
blokctl edge --config edge.json --check
blokctl edge --config edge.json & EDGE=$!
curl -s --retry 30 --retry-all-errors --retry-delay 1 http://127.0.0.1:19180/health
curl -fsS --noproxy "*" --cacert certs/docs.pem --resolve docs.example.com:18443:127.0.0.1 \
  https://docs.example.com:18443/index.html | grep '<h1>docs</h1>'
test "$(curl -s -o /dev/null -w '%{http_code}' -H 'Host: docs.example.com' http://127.0.0.1:18080/)" = 308
curl -fsS http://127.0.0.1:19180/status | jq -e '.routes | length == 1'
kill -TERM "$EDGE" && wait "$EDGE"            # drains, then exits
```

### Compression and files

Text-like responses of 512 bytes or more (HTML, CSS, JavaScript, JSON, XML, SVG, WebAssembly) are
sent as brotli or gzip, by the client's `Accept-Encoding`, whether they come from the folder or from
an upstream. A streamed response stays streamed. Left as they are: a response its upstream already
encoded (`blokctl serve` compresses its own), `text/event-stream`, a `206`, and one marked
`Cache-Control: no-transform`. `"compress": false` on a route turns it off, for example for pages
that echo user input next to a secret (the BREACH attack).

A file from a `static` folder carries an `ETag` and `Last-Modified`, so a client that has it gets
`304`, and answers one `Range` per request with `206` (`416` past the end), which video players and
resumed downloads need.

### Changing the configuration

The edge checks the file, and the certificate files it names, every second. A changed file is
read and checked whole; when it is valid, the routes and the certificates are swapped at once
(requests in flight finish on the route they started with, open TLS connections keep their
certificate). An invalid file is refused: the reason is logged, shown as `lastError` in the
status, and the configuration in use keeps serving. Changes to `listen` and `trustedProxies`
apply on the next start.

### Status

`listen.admin` serves `GET /status` (also `/__blok/api/edge`, the document Studio shows),
`GET /load`, `POST /reload` and `GET /health`. It must listen on loopback, unless `BLOK_EDGE_ADMIN_TOKEN` is set:
then every request needs `Authorization: Bearer <token>` and the endpoint may listen elsewhere.
Where other users or apps of the machine can dial loopback, use a socket only the edge's own user
opens: `"admin": "unix:/run/blok-edge/admin.sock"`
(`curl --unix-socket /run/blok-edge/admin.sock http://localhost/status`).

```bash
curl -s http://127.0.0.1:9180/status | jq '.routes[].upstreams'
```

`POST /reload` reads the file now instead of within a second: 200 once it is served, 422 with the
reason when it is refused and the configuration in use stays.

`GET /load` counts each upstream's requests: `requests` since the edge started and `inflight` now (a
stream until it ends, a WebSocket until it closes). An upstream is listed after its first request.
Two readings give the requests per second:

```json
{ "upstreams": [{ "address": "127.0.0.1:8081", "requests": 41230, "inflight": 3 }],
  "hosts": [{ "host": "shop.example.com", "requests": 41230, "errors": 12, "timeMs": 1855350 }] }
```

`hosts` counts what each host was answered: `errors` are the 5xx answers, those of the edge itself included
(no instance runs, or none took the connection), and `timeMs` adds up the time until each answer began.

On a BLOK Cloud host, `blokctl agent run --edge file` writes this edge's `edge.json`, waits until the
edge serves it (`POST /reload`) before it stops an old instance, and sends each instance's `rps` and
`inflight` from `/load` to the control plane, with each app's requests, errors and time per minute, which its
alerts read. `--edge-user blok-edge` gives the file and the
certificates to the user the edge runs as, `--edge-file` and `--edge-socket` say where they are; the
bootstrap of a host sets all of them. With `--edge caddy`, the default for a host installed before,
`rps` is 0 and there are no counts per minute: Caddy keeps neither.

### Gates: holding requests for an app that sleeps

A gate is an address the edge listens on for one instance. While it is shut, requests wait instead of
failing. `blokctl agent` writes them for the instances that may sleep
([ADR 0058](../architecture/adr-0058-apps-that-sleep-on-hosts.md)):

```json
{ "gates": [{ "listen": "127.0.0.1:3190", "instance": "10.91.49.218:3190" }] }
```

`listen` is what the routes name as the upstream: keep it on loopback or a private network. A gate starts shut.
It opens when it is told to, or by itself when the instance answers `GET /health`. A request waits up to 60 s,
then gets `503` with `Retry-After: 5`. On the admin endpoint:

| Request | Answer |
| --- | --- |
| `GET /gates` | Each gate: `listen`, `open`, `held`, `inflight`, `idleMs` |
| `GET /gates/held?waitMs=25000` | The gates with a request waiting, as soon as there is one |
| `POST /gates/open` `{"listen"}` | 200 once requests pass |
| `POST /gates/shut` `{"listen", "idleMs"}` | 200 when shut; 409 when a request is under way or came within `idleMs` |

## Upgrading without downtime

Every edge listener binds with `SO_REUSEPORT`, so a new `blokctl edge` (a new version, or a new
`listen`) starts on the same ports while the old one still serves; the kernel spreads new
connections between them. Then send the old one SIGTERM:

1. it stops accepting, takes the connections already queued for it, and closes its listeners, so
   every new connection goes to the new edge;
2. every request in flight finishes (HTTP/1.1 answers it with `Connection: close`, HTTP/2 sends
   `GOAWAY`); a connection with nothing in flight gets half a second for a request already on its
   way, then closes;
3. a request held at a [gate](#gates-holding-requests-for-an-app-that-sleeps) asks for its app through the new
   edge, and passes once that one's gate opens;
4. after `drainTimeout` whatever is still open is cut, and the process exits.

```bash
blokctl edge --config edge.json & NEW=$!     # the new version, same ports
sleep 1 && kill -TERM "$OLD"                  # the old one drains and exits
```

A client sees no failed request across the switch (the `blok-router` test keeps 16 clients
sending through the edge while a second one starts and the first drains, and counts zero
failures). On Linux, `sysctl net.ipv4.tcp_migrate_req=1` also hands connections still in their
handshake on the closing listener to the new one, closing the last microsecond-wide window in
which the kernel would reset them.

`blokctl serve` with an `edge` section drains the same way on SIGTERM, together with the app.

## ACME

The `acme` section (`{ "email": "ops@example.com", "directory": "https://..." }`, Let's
Encrypt's production directory when absent) issues one certificate per routed host that no `certs`
file covers, through `blok-router`'s ACME manager: HTTP-01 answered on the plain listener (which
passes `/.well-known/acme-challenge/` through instead of redirecting it), renewal at two thirds of
the lifetime with backoff on errors, and the new certificate swapped into the SNI table without a
restart. The account key and certificates are written to `storage` (`.blok/edge/acme` by default,
keys `0600`) and fsynced before they are used, so a restart (even after `kill -9`) serves from disk.
`caRoots` names a PEM file of extra roots for the CA's own HTTPS, for a test CA such as Pebble.
The status lists each ACME certificate with its expiry, next renewal and last error.
