#!/usr/bin/env bash
# BLOK edge against Caddy (CLOUD-48, plan P1-9): same machine, same TLS certificate, same upstream,
# same load. Measures four cases with oha: a static file and a proxied response, each over HTTP/1.1
# and HTTP/2 (both TLS 1.3 by negotiation), then checks the bar:
#   edge rps >= 70% of Caddy's, and edge p99 <= 1.5x Caddy's, in every case.
#
#   scripts/bench/edge-vs-caddy.sh caddy   # measure Caddy only (results kept in $BENCH_OUT)
#   scripts/bench/edge-vs-caddy.sh edge    # measure the edge only (BLOKCTL=/path/to/blokctl)
#   scripts/bench/edge-vs-caddy.sh both    # default: both, then the table and the bar
#
# Each run writes $BENCH_OUT/<target>.tsv; the table compares whatever is there, so Caddy can be
# measured once and the edge later. The script exits 1 when the edge was measured and misses the bar.
#
# Knobs: BENCH_DURATION (10s), BENCH_WARMUP (3s), BENCH_CONNECTIONS (50), BENCH_H2_PARALLEL (4,
# requests in flight per HTTP/2 connection), BENCH_OUT (/tmp/blok-edge-bench),
# BENCH_TARGET_CPUS (0,1) and BENCH_CLIENT_CPUS (2,3) for taskset (set both empty to not pin).
# Tools: oha and caddy on PATH or from tests/edge_parity/fetch-tools.sh; go, openssl, python3, curl.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SUITE="$ROOT/tests/edge_parity"
WHICH="${1:-both}"
case "$WHICH" in caddy) TARGETS=(caddy) ;; edge) TARGETS=(edge) ;; both) TARGETS=(caddy edge) ;;
  *) echo "usage: $0 [caddy|edge|both]" >&2; exit 2 ;; esac

export NO_PROXY='*' no_proxy='*'
TOOLS="${BLOK_EDGE_TOOLS:-$HOME/.cache/blok-edge-tools}/bin"
OHA="${OHA:-$(command -v oha || echo "$TOOLS/oha")}"
[[ -x "$OHA" ]] || { echo "oha not found: run tests/edge_parity/fetch-tools.sh or set OHA" >&2; exit 2; }

DURATION="${BENCH_DURATION:-10s}"
WARMUP="${BENCH_WARMUP:-3s}"
CONNS="${BENCH_CONNECTIONS:-50}"
H2_PAR="${BENCH_H2_PARALLEL:-4}"
OUT="${BENCH_OUT:-/tmp/blok-edge-bench}"
TARGET_CPUS="${BENCH_TARGET_CPUS-0,1}"
CLIENT_CPUS="${BENCH_CLIENT_CPUS-2,3}"
mkdir -p "$OUT"

export HTTP_PORT="${BENCH_HTTP_PORT:-18180}" HTTPS_PORT="${BENCH_HTTPS_PORT:-18543}"
export UP_APP="127.0.0.1:19201" UP_WS="127.0.0.1:19202" UP_SSE="127.0.0.1:19203"
export HOST_APP="app.parity.test" HOST_WS="ws.parity.test" HOST_SSE="sse.parity.test" HOST_STATIC="static.parity.test"
export TLS_MODE=files RENEW_CHECK_INTERVAL=1h ACME_DIRECTORY= ACME_CA_ROOT= ACME_EMAIL=
WORK="$(mktemp -d /tmp/blok-edge-bench-work.XXXXXX)"
export WORK STATIC_DIR="$WORK/static"
PIDS=()
CURRENT=""
cleanup() {
  [[ -n "$CURRENT" ]] && "$SUITE/targets/$CURRENT.sh" stop >/dev/null 2>&1 || true
  for pid in "${PIDS[@]}"; do kill "$pid" 2>/dev/null || true; done
  rm -rf "$WORK"
}
trap cleanup EXIT

pin() { # cpus, command...
  local cpus="$1"; shift
  if [[ -n "$cpus" ]] && command -v taskset >/dev/null 2>&1; then taskset -c "$cpus" "$@"; else "$@"; fi
}

# One CA and one ECDSA P-256 leaf for every host: both targets serve the same certificate.
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj "/CN=bench CA" \
  -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign \
  -keyout "$WORK/ca.key" -out "$WORK/ca.pem" 2>/dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=$HOST_APP" \
  -keyout "$WORK/leaf.key" -out "$WORK/leaf.csr" 2>/dev/null
printf 'subjectAltName=DNS:%s,DNS:%s,DNS:%s,DNS:%s\nextendedKeyUsage=serverAuth\nbasicConstraints=CA:FALSE\n' \
  "$HOST_APP" "$HOST_WS" "$HOST_SSE" "$HOST_STATIC" >"$WORK/leaf.ext"
openssl x509 -req -in "$WORK/leaf.csr" -CA "$WORK/ca.pem" -CAkey "$WORK/ca.key" -CAcreateserial \
  -days 2 -extfile "$WORK/leaf.ext" -out "$WORK/leaf.pem" 2>/dev/null
cat "$WORK/leaf.pem" "$WORK/ca.pem" >"$WORK/chain.pem"
export TLS_CERT="$WORK/chain.pem" TLS_KEY="$WORK/leaf.key"

# The upstream (shared by both targets, pinned with the client so the targets' cores are theirs).
(cd "$SUITE/lib" && GO111MODULE=off GOFLAGS= go build -o "$WORK/upstream" upstream.go)
for mode in app ws sse; do
  case $mode in app) addr=$UP_APP ;; ws) addr=$UP_WS ;; sse) addr=$UP_SSE ;; esac
  pin "$CLIENT_CPUS" "$WORK/upstream" -mode "$mode" -addr "$addr" >/dev/null 2>&1 &
  PIDS+=($!)
done
mkdir -p "$STATIC_DIR"
head -c 4096 /dev/zero | tr '\0' 'b' >"$STATIC_DIR/4k.txt" # a 4 KiB static file, sent uncompressed

CASES=( # name host path oha-flags
  "static h1|$HOST_STATIC|/4k.txt|--http-version 1.1"
  "static h2|$HOST_STATIC|/4k.txt|--http2 -p $H2_PAR"
  "proxied h1|$HOST_APP|/hello|--http-version 1.1"
  "proxied h2|$HOST_APP|/hello|--http2 -p $H2_PAR"
)

load() { # duration host path flags... -> oha JSON on stdout
  local dur="$1" host="$2" path="$3"; shift 3
  # shellcheck disable=SC2068
  pin "$CLIENT_CPUS" "$OHA" --no-tui --output-format json -z "$dur" -c "$CONNS" --disable-compression \
    --cacert "$WORK/ca.pem" --connect-to "$host:$HTTPS_PORT:127.0.0.1:$HTTPS_PORT" $@ \
    "https://$host:$HTTPS_PORT$path"
}

measure() { # target
  local target="$1" tsv="$OUT/$1.tsv" name host path flags json
  CURRENT="$target"
  pin "$TARGET_CPUS" "$SUITE/targets/$target.sh" start
  for _ in $(seq 1 100); do
    curl -fsS --cacert "$WORK/ca.pem" --resolve "$HOST_STATIC:$HTTPS_PORT:127.0.0.1" -o /dev/null \
      "https://$HOST_STATIC:$HTTPS_PORT/4k.txt" 2>/dev/null && break
    sleep 0.2
  done
  curl -fsS --cacert "$WORK/ca.pem" --resolve "$HOST_APP:$HTTPS_PORT:127.0.0.1" "https://$HOST_APP:$HTTPS_PORT/hello" \
    | grep 'Hello, edge' >/dev/null || { echo "$target did not come up (log below)" >&2; tail -n 30 "$WORK/target.log" >&2; exit 1; }
  printf 'case\trps\tp50_ms\tp99_ms\tsuccess\n' >"$tsv"
  for c in "${CASES[@]}"; do
    IFS='|' read -r name host path flags <<<"$c"
    load "$WARMUP" "$host" "$path" $flags >/dev/null
    json="$(load "$DURATION" "$host" "$path" $flags)"
    python3 -I -c '
import json, sys
d = json.loads(sys.argv[2]); s = d["summary"]; p = d["latencyPercentiles"]
codes = d.get("statusCodeDistribution", {})
ok = s["successRate"] == 1 and set(codes) == {"200"}
rps, p50, p99 = s["requestsPerSec"], p["p50"] * 1000, p["p99"] * 1000
print("%s\t%.0f\t%.3f\t%.3f\t%s" % (sys.argv[1], rps, p50, p99, "ok" if ok else codes))
' "$name" "$json" >>"$tsv"
    tail -n1 "$tsv" | sed "s/^/    $target  /"
  done
  "$SUITE/targets/$target.sh" stop
  CURRENT=""
  sleep 1
}

for t in "${TARGETS[@]}"; do
  echo "==> $t ($("$SUITE/targets/$t.sh" version 2>/dev/null | head -n1))"
  measure "$t"
done

python3 -I - "$OUT" "$DURATION" "$CONNS" "$H2_PAR" <<'PY'
import os, sys
out, duration, conns, h2par = sys.argv[1:]
def read(t):
    path = os.path.join(out, f"{t}.tsv")
    if not os.path.exists(path):
        return {}
    rows = [l.rstrip("\n").split("\t") for l in open(path)][1:]
    return {r[0]: r for r in rows}
caddy, edge = read("caddy"), read("edge")
print(f"\nLoad: oha, {conns} connections ({h2par} streams each on HTTP/2), {duration} per case, TLS 1.3.\n")
print("| Case | Caddy rps | Caddy p50 (ms) | Caddy p99 (ms) | Edge rps | Edge p50 (ms) | Edge p99 (ms) | rps edge/caddy | p99 edge/caddy | Bar |")
print("|---|---|---|---|---|---|---|---|---|---|")
failed = 0
for case in sorted(set(caddy) | set(edge), key=lambda c: (c.split()[0] != "static", c)):
    c, e = caddy.get(case), edge.get(case)
    cells = [case]
    cells += [c[1], c[2], c[3]] if c else ["-"] * 3
    cells += [e[1], e[2], e[3]] if e else ["-"] * 3
    if c and e:
        rps = float(e[1]) / float(c[1]); p99 = float(e[3]) / float(c[3])
        ok = rps >= 0.70 and p99 <= 1.5 and e[4] == "ok" and c[4] == "ok"
        failed += not ok
        cells += [f"{rps:.2f}", f"{p99:.2f}", "pass" if ok else "FAIL"]
    else:
        cells += ["-", "-", "not measured"]
    print("| " + " | ".join(cells) + " |")
for name, rows in (("caddy", caddy), ("edge", edge)):
    for r in rows.values():
        if r[4] != "ok":
            print(f"\nWARNING: {name} {r[0]} had failed requests: {r[4]}")
print("\nBar: edge rps >= 0.70 x Caddy and edge p99 <= 1.5 x Caddy in every case.")
if edge and caddy:
    print("Result:", "PASS" if not failed else f"FAIL ({failed} case(s) miss the bar)")
sys.exit(1 if failed else 0)
PY
