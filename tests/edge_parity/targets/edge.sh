#!/usr/bin/env bash
# Edge parity target adapter: BLOK's own edge (`blokctl edge --config <file>`).
# See ../README.md for the adapter contract. The edge's config format lives in ONE place:
# edge.json.tmpl next to this file (plus the two TLS fragments below). Adjust them when the
# `blokctl edge` config changes; run.sh and the benchmark only ever call `edge.sh start|stop`.
#   edge.sh start   render $WORK/edge.json and start `blokctl edge` in the background
#   edge.sh stop    stop it
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BLOKCTL="${BLOKCTL:-blokctl}"

case "${1:-}" in
  start)
    if ! "$BLOKCTL" edge --help >/dev/null 2>&1; then
      echo "edge.sh: '$BLOKCTL edge' is not available (set BLOKCTL to a blokctl that has the edge command)" >&2
      exit 3
    fi
    if [[ "$TLS_MODE" == "acme" ]]; then
      EDGE_TLS="{ \"acme\": { \"directory\": \"${ACME_DIRECTORY}\", \"caRoots\": [\"${ACME_CA_ROOT}\"], \"email\": \"${ACME_EMAIL}\", \"storage\": \"${WORK}/edge-certs\", \"renewCheckInterval\": \"${RENEW_CHECK_INTERVAL}\" } }"
    else
      EDGE_TLS="{ \"certs\": [ { \"hosts\": [\"${HOST_APP}\", \"${HOST_WS}\", \"${HOST_SSE}\", \"${HOST_STATIC}\"], \"cert\": \"${TLS_CERT}\", \"key\": \"${TLS_KEY}\" } ] }"
    fi
    export EDGE_TLS
    python3 -I "$HERE/../lib/render.py" "$HERE/edge.json.tmpl" "$WORK/edge.json"
    RUST_LOG="${RUST_LOG:-info}" nohup "$BLOKCTL" edge --config "$WORK/edge.json" >"$WORK/target.log" 2>&1 &
    echo $! >"$WORK/target.pid"
    ;;
  stop)
    if [[ -f "$WORK/target.pid" ]]; then
      kill "$(cat "$WORK/target.pid")" 2>/dev/null || true
      rm -f "$WORK/target.pid"
    fi
    ;;
  version)
    "$BLOKCTL" --version
    ;;
  *)
    echo "usage: edge.sh start|stop|version" >&2
    exit 2
    ;;
esac
