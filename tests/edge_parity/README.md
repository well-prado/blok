# Edge parity suite (CLOUD-47)

One scenario, run against Caddy (the reference) and against BLOK's own edge (`blokctl edge`,
ADR 0021). A check that passes on Caddy and fails on the edge is a parity gap.

```sh
tests/edge_parity/fetch-tools.sh                     # caddy + oha, pinned digests, ~/.cache/blok-edge-tools/bin
tests/edge_parity/run.sh caddy                       # must be all PASS
BLOKCTL=target/release/blokctl tests/edge_parity/run.sh edge
```

It needs Docker (Pebble, `ghcr.io/letsencrypt/pebble`, runs with host networking), Go (the upstream
apps, standard library only), python3, curl and openssl. A run takes about 1 to 2 minutes, most of
it waiting for the certificate renewal. `PARITY_KEEP=1` keeps the work directory (rendered config,
target log); `PARITY_SKIP=a,b` skips checks by name (shown as SKIP). In the local CI it runs with
`BLOK_CI_EDGE_PARITY=1 ./scripts/ci-rust-local.sh` (`BLOK_CI_EDGE_PARITY_TARGETS`, default
`caddy edge`, with the `blokctl` the CI built).

## The scenario

| Host | Served by |
|---|---|
| `app.parity.test` | upstream `app`: JSON echo of host/path, `/big` 8 KiB text, `/hello`; gzip on |
| `ws.parity.test` | upstream `ws`: WebSocket echo |
| `sse.parity.test` | upstream `sse`: `/events`, 3 events 1.5 s apart |
| `static.parity.test` | static directory: `big.txt` with `.gz`/`.br` sidecars, `index.html` |

Certificates come from Pebble over ACME (HTTP-01 on the target's HTTP port, or TLS-ALPN-01 on its
HTTPS port), valid 90 s (`PARITY_CERT_VALIDITY`), so the target must renew during the run.

| Check | Passes when |
|---|---|
| `acme_issued` | each of the 4 hosts presents a certificate for its name chaining to Pebble's root |
| `routing_by_host` | each app host reaches its own upstream, with Host and path passed unchanged |
| `unknown_host` | an unknown host reaches no app (refused at TLS, or a non-app answer) |
| `http_to_https_redirect` | `http://` answers 301/302/307/308 to the same `https://` URL |
| `http2` / `http1_1` | ALPN `h2` works for proxied and static, and HTTP/1.1 still does |
| `gzip_proxied` | `Accept-Encoding: gzip` on a proxied 8 KiB body gets gzip that decodes to it |
| `gzip_static` / `brotli_static` | the static file comes back in that encoding and decodes to the file |
| `range_206` | `bytes=100-299` and `bytes=-50` get 206 + `Content-Range`; past the end gets 416 |
| `etag_304` | `If-None-Match` with the ETag gets an empty 304; another ETag gets 200 |
| `websocket_echo` | `wss://` upgrade (101 + right accept key), echo of text, UTF-8, binary, 70 KB frames, close |
| `sse_unbuffered` | the first event arrives within 1 s and at least 2 s before the stream ends, uncompressed |
| `acme_renewal` | the certificate's serial changes before 90 s + 60 s after issuance |

Caddy's standard build has no dynamic brotli encoder, so the scenario writes `.br` and `.gz`
sidecars next to `big.txt` (Caddy's `precompressed`). The `.br` file is made by
`lib/brotli_stored.py` (stored meta-blocks: valid brotli, no compression) because the standard
library has no brotli encoder. The edge may ignore the sidecars and compress on the fly: the check
only asks for `Content-Encoding: br` and a body that decodes to the file.

## Target adapters

`run.sh` and `scripts/bench/edge-vs-caddy.sh` never know a target's config format: they call
`targets/<target>.sh start` and `targets/<target>.sh stop` (and `version` for the report). `start`
renders the target's config into `$WORK`, starts the target in the background, writes its pid to
`$WORK/target.pid` and its output to `$WORK/target.log`, and returns; the caller waits for it.

The adapter reads the scenario from the environment:

| Variable | Meaning |
|---|---|
| `WORK` | the run's work directory (config, storage, log, pid) |
| `HTTP_PORT`, `HTTPS_PORT` | where to listen on 127.0.0.1 (ACME challenges come there too) |
| `HOST_APP`, `HOST_WS`, `HOST_SSE`, `HOST_STATIC` | the four host names |
| `UP_APP`, `UP_WS`, `UP_SSE` | `127.0.0.1:port` of each upstream |
| `STATIC_DIR` | the static root for `HOST_STATIC` |
| `TLS_MODE` | `acme` (parity suite) or `files` (benchmark) |
| `ACME_DIRECTORY`, `ACME_CA_ROOT`, `ACME_EMAIL` | with `acme`: Pebble's directory URL, the CA file that signs Pebble's own HTTPS, the account email |
| `RENEW_CHECK_INTERVAL` | with `acme`: how often to look for certificates due for renewal (`5s`) |
| `TLS_CERT`, `TLS_KEY` | with `files`: one chain (leaf + CA) and key covering the four hosts |

The edge's config is in one place: [`targets/edge.json.tmpl`](targets/edge.json.tmpl), rendered by
`lib/render.py` (`${VAR}` from the environment; an unset variable is an error), with its `tls`
value built in [`targets/edge.sh`](targets/edge.sh) for each `TLS_MODE`. The format there is a
guess written before `blokctl edge` existed:

```json
{
  "listen": { "http": "127.0.0.1:18080", "https": "127.0.0.1:18443" },
  "tls": { "acme": { "directory": "...", "caRoots": ["..."], "email": "...", "storage": "...", "renewCheckInterval": "5s" } },
  "sites": [
    { "host": "app.parity.test", "upstreams": ["127.0.0.1:19101"], "compress": ["br", "gzip"] },
    { "host": "static.parity.test", "static": { "root": "..." }, "compress": ["br", "gzip"] }
  ]
}
```

with `"tls": { "certs": [{ "hosts": [..], "cert": "chain.pem", "key": "key.pem" }] }` for files,
started as `$BLOKCTL edge --config $WORK/edge.json`. When the real format differs, change only
`edge.json.tmpl` and the two `EDGE_TLS` lines in `edge.sh`.

The renewal check expects what Caddy does by default: renew once about a third of the lifetime is
left (or as ACME Renewal Information says; Pebble serves it), checked every `RENEW_CHECK_INTERVAL`.
