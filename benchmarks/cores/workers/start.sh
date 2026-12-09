#!/usr/bin/env bash
# Build (if needed) and start the three shared echo workers in the background,
# then wait until each answers the gRPC Health RPC.
#
#   go       127.0.0.1:50101   sdks/go      (plain `go build`)
#   python3  127.0.0.1:50102   sdks/python3 (venv in workers/python3/python3_runtime)
#   rust     127.0.0.1:50103   sdks/rust    (`cargo build --release`)
#
# PIDs and logs go to workers/.run/. Stop with workers/stop.sh.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
RUN="$HERE/.run"
mkdir -p "$RUN"

GO_PORT=50101
PY_PORT=50102
RS_PORT=50103

PY_VENV="$HERE/python3/python3_runtime"
PY_BIN="$PY_VENV/bin/python"
GO_BIN="$HERE/go/dist/echo-worker"
RS_BIN="$HERE/rust/dist/release/echo-worker"

port_busy() { lsof -nP -iTCP:"$1" -sTCP:LISTEN >/dev/null 2>&1; }

for p in $GO_PORT $PY_PORT $RS_PORT; do
	if port_busy "$p"; then
		echo "port $p is already in use (workers already running? run $HERE/stop.sh first)" >&2
		exit 1
	fi
done

# --- build (each builder is incremental: a no-op when nothing changed) -------
echo "[build] go worker"
(cd "$HERE/go" && go build -o "$GO_BIN" .)

echo "[build] rust worker (release)"
(cd "$HERE/rust" && cargo build --release --quiet)

if [ ! -x "$PY_BIN" ]; then
	echo "[build] python3 venv"
	uv venv --quiet --python "${BLOK_BENCH_PYTHON:-python3}" "$PY_VENV"
fi
echo "[build] python3 requirements (sdks/python3/requirements.txt)"
uv pip install --quiet --python "$PY_BIN" -r "$REPO/sdks/python3/requirements.txt"

# --- start --------------------------------------------------------------------
start() {
	local name="$1"
	shift
	nohup "$@" >"$RUN/$name.log" 2>&1 &
	echo $! >"$RUN/$name.pid"
	echo "[start] $name pid $(cat "$RUN/$name.pid") (log $RUN/$name.log)"
}

start go env BLOK_TRANSPORT=grpc HOST=127.0.0.1 GRPC_PORT=$GO_PORT LOG_LEVEL=WARN "$GO_BIN"

# The SDK's own entry point (`bin/serve.py`), exactly as `blokctl dev` runs it:
# user nodes are discovered from BLOK_NODES_DIR. Bytecode caches go under .run/
# so nothing is written inside sdks/.
start python3 env BLOK_TRANSPORT=grpc HOST=127.0.0.1 GRPC_PORT=$PY_PORT LOG_LEVEL=WARN \
	BLOK_NODES_DIR="$HERE/python3/nodes" PYTHONPYCACHEPREFIX="$RUN/pycache" \
	"$PY_BIN" "$REPO/sdks/python3/bin/serve.py"

start rust env BLOK_TRANSPORT=grpc GRPC_HOST=127.0.0.1 GRPC_PORT=$RS_PORT RUST_LOG=warn "$RS_BIN"

# --- wait for Health ------------------------------------------------------------
if ! node "$HERE/health.mjs" --timeout 60 \
	go=127.0.0.1:$GO_PORT python3=127.0.0.1:$PY_PORT rust=127.0.0.1:$RS_PORT; then
	echo "a worker did not become healthy; logs in $RUN/" >&2
	"$HERE/stop.sh" || true
	exit 1
fi
echo "[ready] all workers answer Health"
