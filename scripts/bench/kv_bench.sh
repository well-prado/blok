#!/usr/bin/env bash
# ctx.kv against Redis on the same host (CLOUD-17, docs/benchmarks/kv.md).
#
#   scripts/bench/kv_bench.sh                      # SQLite file + Redis if redis-server is installed
#   BENCH_DSN=postgres://user@127.0.0.1:5432/db scripts/bench/kv_bench.sh
#
# Starts a throwaway Redis (no persistence, like a cache) on BENCH_REDIS_PORT (default 63799)
# when redis-server is on PATH, runs the kv_bench example (store and node measurements, the
# node's against Redis too) and redis-benchmark with one client, then stops that Redis.
set -euo pipefail
cd "$(dirname "$0")/../.."
OPS="${BENCH_OPS:-20000}"
PORT="${BENCH_REDIS_PORT:-63799}"
REDIS=""
if command -v redis-server >/dev/null; then
  redis-server --port "$PORT" --save "" --appendonly no --daemonize yes \
    --pidfile "/tmp/kv-bench-redis-$PORT.pid" --logfile "/tmp/kv-bench-redis-$PORT.log"
  trap 'kill "$(cat /tmp/kv-bench-redis-'"$PORT"'.pid)" 2>/dev/null || true' EXIT
  sleep 0.5
  REDIS="127.0.0.1:$PORT"
else
  echo "redis-server not found: Redis is not measured" >&2
fi
BENCH_OPS="$OPS" BENCH_REDIS="$REDIS" \
  cargo run --quiet --release -p blok-triggers --example kv_bench
if [ -n "$REDIS" ] && command -v redis-benchmark >/dev/null; then
  redis-benchmark -p "$PORT" -t get,set,incr -n "$OPS" -c 1 2>/dev/null | tr '\r' '\n' \
    | grep -E '^====|^ +avg|^ +[0-9.]+ +[0-9.]+ +[0-9.]+' || true
fi
