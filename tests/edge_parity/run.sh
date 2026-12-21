#!/usr/bin/env bash
# Edge parity suite (CLOUD-47, plan P1-8): one scenario, run against Caddy or BLOK's own edge.
#
#   tests/edge_parity/run.sh caddy     # the reference (needs `caddy` on PATH or CADDY=/path/to/caddy)
#   tests/edge_parity/run.sh edge      # BLOK's edge (needs BLOKCTL=/path/to/blokctl with `edge`)
#
# Needs Docker (Pebble, the ACME test CA, from ghcr.io), Go (the upstream apps), python3, curl
# and openssl. Prints a pass/fail table and exits non-zero if any check failed.
# PARITY_KEEP=1 keeps the work directory (configs, logs) for a look after the run;
# PARITY_SKIP=acme_renewal,... skips checks by name (reported as SKIP, never as a pass).
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TARGET="${1:-}"
if [[ "$TARGET" != "caddy" && "$TARGET" != "edge" ]]; then
  echo "usage: $0 <caddy|edge>" >&2
  exit 2
fi

# Everything below talks to 127.0.0.1 only: keep any configured outbound proxy out of it.
export NO_PROXY='*' no_proxy='*'

export HTTP_PORT="${PARITY_HTTP_PORT:-18080}"
export HTTPS_PORT="${PARITY_HTTPS_PORT:-18443}"
export PEBBLE_PORT="${PARITY_PEBBLE_PORT:-14000}"
export PEBBLE_MGMT_PORT="${PARITY_PEBBLE_MGMT_PORT:-15000}"
UP_BASE="${PARITY_UPSTREAM_PORT:-19101}"
export UP_APP="127.0.0.1:$UP_BASE" UP_WS="127.0.0.1:$((UP_BASE + 1))" UP_SSE="127.0.0.1:$((UP_BASE + 2))"
export HOST_APP="app.parity.test" HOST_WS="ws.parity.test" HOST_SSE="sse.parity.test" HOST_STATIC="static.parity.test"
# Short-lived certificates make a real renewal happen during the run: a target renews once a third
# of the lifetime is left (Caddy's default), and checks for due renewals every RENEW_CHECK_INTERVAL.
export CERT_VALIDITY="${PARITY_CERT_VALIDITY:-90}"
export RENEW_CHECK_INTERVAL="${PARITY_RENEW_CHECK_INTERVAL:-5s}"
export TLS_MODE=acme
export ACME_DIRECTORY="https://localhost:$PEBBLE_PORT/dir"
export ACME_EMAIL="parity@example.com"
PEBBLE_IMAGE="${PEBBLE_IMAGE:-ghcr.io/letsencrypt/pebble:latest}"
PEBBLE_NAME="blok-edge-parity-pebble-$$"

for tool in docker go python3 curl openssl; do
  command -v "$tool" >/dev/null 2>&1 || { echo "missing required tool: $tool" >&2; exit 2; }
done

WORK="$(mktemp -d /tmp/blok-edge-parity.XXXXXX)"
export WORK
export STATIC_DIR="$WORK/static"
UPSTREAM_PIDS=()

cleanup() {
  "$HERE/targets/$TARGET.sh" stop >/dev/null 2>&1 || true
  for pid in "${UPSTREAM_PIDS[@]}"; do kill "$pid" 2>/dev/null || true; done
  docker rm -f "$PEBBLE_NAME" >/dev/null 2>&1 || true
  if [[ "${PARITY_KEEP:-0}" == "1" ]]; then
    echo "work directory kept: $WORK"
  else
    rm -rf "$WORK"
  fi
}
trap cleanup EXIT

log() { printf '==> %s\n' "$*"; }
die() {
  printf 'FATAL: %s\n' "$*" >&2
  [[ -f "$WORK/target.log" ]] && { echo "--- last lines of the $TARGET log:"; tail -n 30 "$WORK/target.log"; } >&2
  exit 1
}

# ---- setup -------------------------------------------------------------------------------------

log "building the upstream apps"
(cd "$HERE/lib" && GO111MODULE=off GOFLAGS= go build -o "$WORK/upstream" upstream.go) || die "go build failed"
"$WORK/upstream" -mode app -addr "$UP_APP" >"$WORK/up-app.log" 2>&1 & UPSTREAM_PIDS+=($!)
"$WORK/upstream" -mode ws -addr "$UP_WS" >"$WORK/up-ws.log" 2>&1 & UPSTREAM_PIDS+=($!)
"$WORK/upstream" -mode sse -addr "$UP_SSE" >"$WORK/up-sse.log" 2>&1 & UPSTREAM_PIDS+=($!)

log "writing static files (with .br and .gz sidecars)"
mkdir -p "$STATIC_DIR"
python3 -I -c '
import sys
with open(sys.argv[1], "w") as f:
    for i in range(1600):
        f.write(f"static line {i:05d}: pack my box with five dozen liquor jugs\n")
' "$STATIC_DIR/big.txt"
printf '<!doctype html><title>parity</title><p>static index</p>\n' >"$STATIC_DIR/index.html"
gzip -k -9 "$STATIC_DIR/big.txt"
python3 -I "$HERE/lib/brotli_stored.py" "$STATIC_DIR/big.txt" "$STATIC_DIR/big.txt.br"

log "starting Pebble ($PEBBLE_IMAGE), certificates valid ${CERT_VALIDITY}s"
python3 -I "$HERE/lib/render.py" "$HERE/pebble/pebble-config.json.tmpl" "$WORK/pebble-config.json" || die "pebble config"
docker run -d --name "$PEBBLE_NAME" --network host \
  --add-host "$HOST_APP:127.0.0.1" --add-host "$HOST_WS:127.0.0.1" \
  --add-host "$HOST_SSE:127.0.0.1" --add-host "$HOST_STATIC:127.0.0.1" \
  -e PEBBLE_VA_NOSLEEP=1 -e PEBBLE_WFE_NONCEREJECT=0 \
  -v "$WORK/pebble-config.json:/cfg/pebble.json:ro" \
  "$PEBBLE_IMAGE" -config /cfg/pebble.json >/dev/null || die "docker run pebble"
docker cp "$PEBBLE_NAME:/test/certs/pebble.minica.pem" "$WORK/pebble-api-ca.pem" >/dev/null || die "pebble API CA"
export ACME_CA_ROOT="$WORK/pebble-api-ca.pem"
for _ in $(seq 1 50); do
  curl -fsS --cacert "$ACME_CA_ROOT" "$ACME_DIRECTORY" >/dev/null 2>&1 && break
  sleep 0.2
done
curl -fsS --cacert "$ACME_CA_ROOT" "https://localhost:$PEBBLE_MGMT_PORT/roots/0" -o "$WORK/issuer-root.pem" \
  || die "Pebble did not come up"
CA="$WORK/issuer-root.pem"

log "starting target: $TARGET"
"$HERE/targets/$TARGET.sh" start || die "the $TARGET adapter could not start it"

# ---- checks ------------------------------------------------------------------------------------

RESULTS=()
FAILED=0
record() { # name status detail
  RESULTS+=("$1|$2|$3")
  [[ "$2" == "FAIL" ]] && FAILED=$((FAILED + 1))
  printf '    %-24s %s  %s\n' "$1" "$2" "$3"
}
check() { # name function...
  local name="$1"; shift
  local out
  if [[ ",${PARITY_SKIP:-}," == *",$name,"* ]]; then record "$name" SKIP "PARITY_SKIP"; return; fi
  if out="$("$@" 2>&1)"; then record "$name" PASS "$(tail -n1 <<<"$out")"
  else record "$name" FAIL "$(tail -n1 <<<"$out" | tr '|' '/')"; fi
}
c() { # host, then curl args
  local host="$1"; shift
  curl -sS --cacert "$CA" --resolve "$host:$HTTPS_PORT:127.0.0.1" --resolve "$host:$HTTP_PORT:127.0.0.1" \
    --max-time 20 "$@"
}
url() { echo "https://$1:$HTTPS_PORT$2"; }
header() { tr -d '\r' <"$1" | awk -v h="$(tr 'A-Z' 'a-z' <<<"$2")" -F': ' 'tolower($1)==h {print $2}' | tail -n1; }
cert_serial() { python3 -I "$HERE/lib/client.py" cert "$1" "$HTTPS_PORT" "$CA" 2>/dev/null | sed -n 's/^serial=\([^ ]*\).*/\1/p'; }

log "waiting for certificates from Pebble on every host"
deadline=$((SECONDS + 120))
while :; do
  ready=1
  for h in "$HOST_APP" "$HOST_WS" "$HOST_SSE" "$HOST_STATIC"; do
    [[ -n "$(cert_serial "$h")" ]] || { ready=0; break; }
  done
  [[ $ready == 1 ]] && break
  kill -0 "$(cat "$WORK/target.pid" 2>/dev/null || echo 0)" 2>/dev/null || die "$TARGET exited"
  ((SECONDS < deadline)) || die "no valid certificate on every host after 120s"
  sleep 1
done
FIRST_SERIAL="$(cert_serial "$HOST_APP")"
ISSUED_AT=$SECONDS

t_acme_issued() {
  for h in "$HOST_APP" "$HOST_WS" "$HOST_SSE" "$HOST_STATIC"; do
    python3 -I "$HERE/lib/client.py" cert "$h" "$HTTPS_PORT" "$CA" >/dev/null || { echo "$h: no valid cert"; return 1; }
  done
  echo "4 hosts serve a Pebble-issued certificate for their own name"
}

t_routing_by_host() {
  local h want body
  for pair in "$HOST_APP:app" "$HOST_WS:ws" "$HOST_SSE:sse"; do
    h="${pair%%:*}"; want="${pair##*:}"
    body="$(c "$h" "$(url "$h" /route/check)")" || { echo "$h: request failed"; return 1; }
    grep -q "\"app\":\"$want\"" <<<"$body" || { echo "$h reached the wrong app: $body"; return 1; }
    grep -q "\"host\":\"$h" <<<"$body" || { echo "$h: Host not passed upstream: $body"; return 1; }
    grep -q '"path":"/route/check"' <<<"$body" || { echo "$h: path changed: $body"; return 1; }
  done
  echo "app, ws and sse hosts reach their own upstream with Host and path intact"
}

t_unknown_host() {
  local body
  body="$(c unknown.parity.test "$(url unknown.parity.test /)" 2>/dev/null)" || { echo "refused (TLS or connection)"; return 0; }
  if grep -q '"app":' <<<"$body"; then echo "an unknown host reached an app: $body"; return 1; fi
  echo "not routed to any app"
}

t_http_redirect() {
  local out
  out="$(c "$HOST_APP" -o /dev/null -w '%{http_code} %{redirect_url}' "http://$HOST_APP:$HTTP_PORT/some/path?q=1")" || return 1
  [[ "$out" =~ ^30[1278]\ https://$HOST_APP(:$HTTPS_PORT)?/some/path\?q=1$ ]] || { echo "got: $out"; return 1; }
  echo "$out"
}

t_http2() {
  local v1 v2
  v1="$(c "$HOST_APP" --http2 -o /dev/null -w '%{http_version}' "$(url "$HOST_APP" /hello)")" || return 1
  v2="$(c "$HOST_STATIC" --http2 -o /dev/null -w '%{http_version}' "$(url "$HOST_STATIC" /big.txt)")" || return 1
  [[ "$v1" == 2 && "$v2" == 2 ]] || { echo "proxied=$v1 static=$v2"; return 1; }
  echo "ALPN h2 on proxied and static"
}

t_http11() {
  local v
  v="$(c "$HOST_APP" --http1.1 -o /dev/null -w '%{http_version}' "$(url "$HOST_APP" /hello)")" || return 1
  [[ "$v" == 1.1 ]] || { echo "got HTTP/$v"; return 1; }
  echo "HTTP/1.1 still served"
}

t_gzip_proxied() {
  curl -sS --noproxy '*' "http://$UP_APP/big" -o "$WORK/big.expected" || return 1
  c "$HOST_APP" -H 'Accept-Encoding: gzip' -D "$WORK/h.gz" -o "$WORK/big.gz" "$(url "$HOST_APP" /big)" || return 1
  [[ "$(header "$WORK/h.gz" content-encoding)" == gzip ]] || { echo "Content-Encoding: $(header "$WORK/h.gz" content-encoding)"; return 1; }
  gzip -dc "$WORK/big.gz" | cmp -s - "$WORK/big.expected" || { echo "decoded body differs"; return 1; }
  echo "$(stat -c %s "$WORK/big.gz") bytes gzip for $(stat -c %s "$WORK/big.expected")"
}

t_static_encoding() { # encoding
  local enc="$1"
  c "$HOST_STATIC" --compressed -H "Accept-Encoding: $enc" -D "$WORK/h.$enc" -o "$WORK/static.$enc" \
    "$(url "$HOST_STATIC" /big.txt)" || return 1
  [[ "$(header "$WORK/h.$enc" content-encoding)" == "$enc" ]] || { echo "Content-Encoding: '$(header "$WORK/h.$enc" content-encoding)'"; return 1; }
  cmp -s "$WORK/static.$enc" "$STATIC_DIR/big.txt" || { echo "decoded body differs"; return 1; }
  echo "Content-Encoding: $enc, decodes to the file"
}

t_range() {
  local size code
  size="$(stat -c %s "$STATIC_DIR/big.txt")"
  code="$(c "$HOST_STATIC" -H 'Accept-Encoding: identity' -H 'Range: bytes=100-299' -D "$WORK/h.range" \
    -o "$WORK/range.out" -w '%{http_code}' "$(url "$HOST_STATIC" /big.txt)")" || return 1
  [[ "$code" == 206 ]] || { echo "status $code"; return 1; }
  [[ "$(header "$WORK/h.range" content-range)" == "bytes 100-299/$size" ]] || { echo "Content-Range: $(header "$WORK/h.range" content-range)"; return 1; }
  cmp -s "$WORK/range.out" <(tail -c +101 "$STATIC_DIR/big.txt" | head -c 200) || { echo "range body differs"; return 1; }
  code="$(c "$HOST_STATIC" -H 'Accept-Encoding: identity' -H 'Range: bytes=-50' -o "$WORK/range2.out" \
    -w '%{http_code}' "$(url "$HOST_STATIC" /big.txt)")" || return 1
  [[ "$code" == 206 ]] && cmp -s "$WORK/range2.out" <(tail -c 50 "$STATIC_DIR/big.txt") || { echo "suffix range: status $code or body differs"; return 1; }
  code="$(c "$HOST_STATIC" -H 'Accept-Encoding: identity' -H "Range: bytes=$((size + 10))-" -o /dev/null \
    -w '%{http_code}' "$(url "$HOST_STATIC" /big.txt)")" || return 1
  [[ "$code" == 416 ]] || { echo "unsatisfiable range: status $code"; return 1; }
  echo "206 with Content-Range for bytes=100-299 and bytes=-50, 416 past the end"
}

t_etag_304() {
  local etag code
  c "$HOST_STATIC" -H 'Accept-Encoding: identity' -D "$WORK/h.etag" -o /dev/null "$(url "$HOST_STATIC" /big.txt)" || return 1
  etag="$(header "$WORK/h.etag" etag)"
  [[ -n "$etag" ]] || { echo "no ETag"; return 1; }
  code="$(c "$HOST_STATIC" -H 'Accept-Encoding: identity' -H "If-None-Match: $etag" -o "$WORK/304.out" \
    -w '%{http_code}' "$(url "$HOST_STATIC" /big.txt)")" || return 1
  [[ "$code" == 304 && ! -s "$WORK/304.out" ]] || { echo "status $code, body $(stat -c %s "$WORK/304.out") bytes"; return 1; }
  code="$(c "$HOST_STATIC" -H 'Accept-Encoding: identity' -H 'If-None-Match: "not-the-etag"' -o /dev/null \
    -w '%{http_code}' "$(url "$HOST_STATIC" /big.txt)")" || return 1
  [[ "$code" == 200 ]] || { echo "a stale ETag got $code"; return 1; }
  echo "304 on If-None-Match $etag, 200 on another"
}

t_websocket() { python3 -I "$HERE/lib/client.py" websocket "$HOST_WS" "$HTTPS_PORT" "$CA"; }
t_sse() { python3 -I "$HERE/lib/client.py" sse "$HOST_SSE" "$HTTPS_PORT" "$CA" /events; }

t_renewal() {
  local limit=$((ISSUED_AT + CERT_VALIDITY + 60)) serial
  while ((SECONDS < limit)); do
    serial="$(cert_serial "$HOST_APP")"
    if [[ -n "$serial" && "$serial" != "$FIRST_SERIAL" ]]; then
      c "$HOST_APP" -fo /dev/null "$(url "$HOST_APP" /hello)" || { echo "renewed, but a request failed"; return 1; }
      echo "renewed $((SECONDS - ISSUED_AT))s after issuance (serial $FIRST_SERIAL -> $serial)"
      return 0
    fi
    sleep 2
  done
  echo "still serial $FIRST_SERIAL ${CERT_VALIDITY}s+60s after issuance"
  return 1
}

log "running checks against $TARGET"
check acme_issued t_acme_issued
check routing_by_host t_routing_by_host
check unknown_host t_unknown_host
check http_to_https_redirect t_http_redirect
check http2 t_http2
check http1_1 t_http11
check gzip_proxied t_gzip_proxied
check gzip_static t_static_encoding gzip
check brotli_static t_static_encoding br
check range_206 t_range
check etag_304 t_etag_304
check websocket_echo t_websocket
check sse_unbuffered t_sse
check acme_renewal t_renewal
if [[ "$TARGET" == edge ]]; then
  # shellcheck source=lib/ops.sh
  source "$HERE/lib/ops.sh"
  check upgrade_no_downtime t_upgrade_no_downtime
  check kill9_keeps_certs t_kill9_keeps_certificates
  check backup_restore t_backup_restore
fi

echo
echo "Edge parity: $TARGET ($("$HERE/targets/$TARGET.sh" version 2>/dev/null | head -n1))"
echo
echo "| Check | Result | Detail |"
echo "|---|---|---|"
for row in "${RESULTS[@]}"; do
  IFS='|' read -r name status detail <<<"$row"
  echo "| $name | $status | $detail |"
done
echo
if ((FAILED > 0)); then
  echo "$FAILED check(s) FAILED against $TARGET (log: $WORK/target.log; PARITY_KEEP=1 keeps it)"
  exit 1
fi
echo "All ${#RESULTS[@]} checks passed against $TARGET."
