#!/usr/bin/env bash
# CLOUD-5: the `blokctl serve --workers` row of docs/benchmarks/queues.md. One run on a fresh
# Postgres database: an app with one dead-letter queue (`bench`, concurrency $BENCH_CONCURRENCY)
# whose workflow is one `data/map@1` step, served by `blokctl serve --workers` (woken by
# `NOTIFY blok_wake`), fed by `queue_bench` with BENCH_CONSUMERS=0. A 2,000-message warm-up at
# 1,000/s and an ANALYZE (what autovacuum does on a live queue) come before the measured run.
#
#   cargo build --release -p blok-cli --bin blokctl -p blok-store-sql --example queue_bench
#   BENCH_PG=postgres://user@127.0.0.1:5432 BENCH_RATE=1000 scripts/bench/serve_queue_bench.sh
#
# Knobs: BENCH_PG (server URL, no database; its user may create databases), BENCH_RATE (0),
# BENCH_MESSAGES (10000), BENCH_CONCURRENCY (8), BLOK_DB_POOL_MAX (serve's, default 10),
# BLOK_TARGET (target/release). Prints queue_bench's JSON line.
set -euo pipefail

pg=${BENCH_PG:?BENCH_PG names a Postgres server, e.g. postgres://user@127.0.0.1:5432}
target=${BLOK_TARGET:-target/release}
target=$(cd "$target" && pwd)
db="blok_qbench_$(date +%s%N)"
app=$(mktemp -d)
log=$(mktemp)
psql -q "$pg/postgres" -c "CREATE DATABASE $db"
dsn="$pg/$db"
pid=
cleanup() {
  [ -n "$pid" ] && kill -TERM "$pid" 2>/dev/null && wait "$pid" 2>/dev/null
  psql -q "$pg/postgres" -c "DROP DATABASE IF EXISTS $db" || true
  rm -rf "$app" "$log"
}
trap cleanup EXIT

mkdir -p "$app/workflows/v1/bench"
cat >"$app/blok.json" <<'JSON'
{ "name": "qbench", "version": "0.1.0", "blok": "3.0.0", "runtimes": { "enabled": { "runtime.wasi": {} } } }
JSON
cat >"$app/workflows/v1/bench/bench.json" <<JSON
{
  "name": "bench",
  "version": "1.0.0",
  "trigger": { "queue": { "name": "bench", "concurrency": ${BENCH_CONCURRENCY:-8}, "deadLetter": true } },
  "steps": [{ "name": "ack", "node": "data/map@1", "inputs": { "sent": "\${request.body.sentUs}" } }],
  "result": { "sent": "\${ack.sent}" }
}
JSON

port=$((20000 + RANDOM % 10000))
(cd "$app" && exec "$target/blokctl" serve --port "$port" --db "$dsn" --workers >"$log" 2>&1) &
pid=$!
until curl -sf "http://127.0.0.1:$port/ready" >/dev/null; do
  kill -0 "$pid" 2>/dev/null || { cat "$log"; exit 1; }
  sleep 0.2
done

bench() {
  BENCH_DSN="$dsn" BENCH_QUEUE=bench BENCH_CONSUMERS=0 BENCH_PRODUCERS=4 \
    BENCH_MESSAGES="$1" BENCH_RATE="$2" "$target/examples/queue_bench"
}
bench 2000 1000 >/dev/null
psql -q "$dsn" -c "ANALYZE"
bench "${BENCH_MESSAGES:-10000}" "${BENCH_RATE:-0}"
