#!/usr/bin/env bash
# The measurements behind docs/performance/hardening-2026-12.md. Real `blokctl serve` processes on
# the project in bench/hardening/project, driven by bench/hardening/load.mjs (closed-loop clients).
# Never part of CI: each scenario takes minutes and its numbers depend on the machine.
#
#   bench/hardening/run.sh smoke      # every route once (checks the project)
#   bench/hardening/run.sh sqlite     # BLOK-54: one serve on SQLite, 1..256 clients per route
#   bench/hardening/run.sh traces     # BLOK-55: create -> list mixed load (run once per build)
#   bench/hardening/run.sh pool       # BLOK-56: 4 replicas on Postgres, slow handlers, BLOK_DB_POOL_MAX 2/5/10
#   bench/hardening/run.sh big        # BLOK-53: each over 10,000 items, MB payloads, deep sub-workflows
#
# Needs: a release blokctl (BLOKCTL, default $CARGO_TARGET_DIR/release/blokctl, else target/release),
# bun and node on PATH, and for pool/big a Postgres URL in BLOK_BENCH_PG (an empty database the
# scenario may fill; each scenario drops BLOK's and the project's tables first).
# Knobs: BLOK_BENCH_SECONDS (per load, default 10), BLOK_BENCH_OUT (logs, default /tmp/blok-bench),
# DEPTH (of big's sub-workflows, default 15: BLOK refuses more than 16 calls, one in another).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
target="${CARGO_TARGET_DIR:-$here/../../target}"
blokctl="${BLOKCTL:-$target/release/blokctl}"
secs="${BLOK_BENCH_SECONDS:-10}"
out="${BLOK_BENCH_OUT:-/tmp/blok-bench}"
pg="${BLOK_BENCH_PG:-}"
mkdir -p "$out"
pids=()
trap 'for p in "${pids[@]:-}"; do [ -n "$p" ] && kill -9 "$p" 2>/dev/null; done' EXIT

# A fresh copy of the bench project (with a deep chain of `depth` sub-workflows).
project() {
  local dir="$out/project-$1"
  rm -rf "$dir"
  cp -r "$here/project" "$dir"
  cat > "$dir/blok.json" <<EOF
{ "name": "bench", "version": "1.0.0", "blok": "3.0.0", "runtimes": { "enabled": { "runtime.nodejs": {} } } }
EOF
  deep "$dir" "${2:-0}"
  "$blokctl" --cwd "$dir" check >/dev/null
  echo "$dir"
}

# workflows/v1/deep/d0..d<n>: d0 is POST /deep, each d<i> runs d<i+1> as a step, the last makes a blob.
deep() {
  local dir=$1 n=$2 i
  [ "$n" -gt 0 ] || return 0
  for ((i = 0; i <= n; i++)); do
    mkdir -p "$dir/workflows/v1/deep/d$i"
    local step trigger=""
    if [ "$i" -eq "$n" ]; then
      step='{ "name": "s", "node": "perf/blob@1", "inputs": { "kb": "${request.body.kb}" } }'
    else
      step="{ \"name\": \"s\", \"node\": \"workflows/deep/d$((i + 1))@1\", \"inputs\": { \"kb\": \"\${request.body.kb}\" } }"
    fi
    [ "$i" -eq 0 ] && trigger='"trigger": { "http": { "method": "POST", "path": "/deep" } },'
    local last='{ "name": "mark", "node": "db/write@1", "inputs": { "query": "note_add", "params": { "id": "${request.body.id}", "body": "deep", "at": 0 } } }'
    local steps="$step"
    [ "$i" -eq 0 ] && steps="$step, $last"
    cat > "$dir/workflows/v1/deep/d$i/d$i.json" <<EOF
{
  "\$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "d$i",
  "version": "1.0.0",
  $trigger
  "steps": [ $steps ],
  "result": { "bytes": "\${s.bytes}" }
}
EOF
  done
}

# serve <dir> <port> <db> [extra args...]: starts one replica and waits for /health.
serve() {
  local dir=$1 port=$2 db=$3
  shift 3
  BLOK_JWT_SECRET=bench-secret-0123456789abcdef0123 "$blokctl" --cwd "$dir" serve --host 127.0.0.1 \
    --port "$port" --db "$db" "$@" >"$out/serve-$port.log" 2>&1 &
  pids+=($!)
  for _ in $(seq 1 300); do
    curl -fs "http://127.0.0.1:$port/health" >/dev/null 2>&1 && return 0
    sleep 0.1
  done
  echo "serve on $port never became healthy:" >&2
  tail -20 "$out/serve-$port.log" >&2
  exit 1
}

stop_all() {
  for p in "${pids[@]:-}"; do [ -n "$p" ] && kill "$p" 2>/dev/null || true; done
  for p in "${pids[@]:-}"; do [ -n "$p" ] && wait "$p" 2>/dev/null || true; done
  pids=()
}

# Resident memory (KiB) of a process and every process under it.
rss_tree() {
  ps -A -o pid=,ppid=,rss= | awk -v root="$1" '
    { parent[$1] = $2; rss[$1] = $3 }
    END { for (p in rss) { q = p; while (q != "" && q != 0 && q != root) q = parent[q]; if (q == root) s += rss[p] } print s + 0 }'
}

load() { bun "$here/load.mjs" --seconds "$secs" "$@"; }

psql_pg() { psql "$pg" -XAtq -c "$1"; }

reset_pg() {
  psql_pg "DO \$\$ DECLARE t text; BEGIN FOR t IN SELECT tablename FROM pg_tables WHERE schemaname = 'public' LOOP EXECUTE 'DROP TABLE IF EXISTS ' || quote_ident(t) || ' CASCADE'; END LOOP; END \$\$;"
}

scenario_sqlite() {
  local dir
  dir=$(project sqlite)
  serve "$dir" 3301 "$dir/.blok/bench.sqlite"
  local base=http://127.0.0.1:3301
  for c in 1 8 32 128 256; do
    load --label "ping c=$c" --url "$base/ping" --concurrency "$c"
    load --label "list c=$c" --url "$base/notes" --concurrency "$c"
    load --label "create c=$c" --url "$base/notes" --method POST --concurrency "$c" \
      --body '{"id":"{{id}}","body":"hello","at":{{now}}}'
    load --label "hold50 c=$c" --url "$base/hold" --method POST --concurrency "$c" \
      --body '{"id":"{{id}}","ms":50}'
  done
  load --label "hold-tx50 c=32" --url "$base/hold-tx" --method POST --concurrency 32 \
    --body '{"id":"{{id}}","ms":50}'
  echo "{\"label\":\"sqlite file\",\"bytes\":$(stat -c %s "$dir/.blok/bench.sqlite")}"
  stop_all
}

# create -> list: half the clients write, half read the newest 20. Run once per build to compare.
scenario_traces() {
  local dir db=${1:-}
  dir=$(project traces)
  db=${db:-$dir/.blok/bench.sqlite}
  [ -n "$pg" ] && [ "${TRACES_ON_PG:-0}" = 1 ] && { reset_pg; db=$pg; }
  serve "$dir" 3302 "$db"
  local base=http://127.0.0.1:3302
  for c in 8 32; do
    load --label "mixed-create c=$c" --url "$base/notes" --method POST --concurrency "$c" \
      --body '{"id":"{{id}}","body":"hello","at":{{now}}}' &
    local writer=$!
    load --label "mixed-list c=$c" --url "$base/notes" --concurrency "$c"
    wait "$writer"
  done
  load --label "list-alone c=8" --url "$base/notes" --concurrency 8
  stop_all
}

# 4 replicas on one Postgres, each with BLOK_DB_POOL_MAX connections per pool.
scenario_pool() {
  [ -n "$pg" ] || { echo "pool needs BLOK_BENCH_PG" >&2; exit 2; }
  local dir
  dir=$(project pool)
  for max in ${POOL_SIZES:-2 5 10}; do
    reset_pg
    local urls=""
    for r in 0 1 2 3; do
      BLOK_DB_POOL_MAX=$max serve "$dir" $((3310 + r)) "$pg" --workers
      urls="$urls,http://127.0.0.1:$((3310 + r))"
    done
    urls=${urls#,}
    local hold="${urls//,/\/hold,}/hold" tx="${urls//,/\/hold-tx,}/hold-tx"
    for c in 16 64 256; do
      load --label "pool=$max hold200 c=$c" --urls "$hold" --method POST --concurrency "$c" \
        --body '{"id":"{{id}}","ms":200}' --timeout 120000
    done
    load --label "pool=$max hold-tx200 c=64" --urls "$tx" --method POST --concurrency 64 \
      --body '{"id":"{{id}}","ms":200}' --timeout 120000
    echo "{\"label\":\"pool=$max runs\",\"by_status\":\"$(psql_pg "SELECT string_agg(status || '=' || n, ' ') FROM (SELECT status, COUNT(*) n FROM blok_runs GROUP BY status) s")\",\"pg_connections\":$(psql_pg "SELECT COUNT(*) FROM pg_stat_activity WHERE datname = current_database()")}"
    stop_all
  done
}

# One request at a time: wall time, the replica's peak RSS and the journal it left.
big_one() {
  local label=$1 path=$2 body=$3 pid=$4 peak=0 code secs_taken
  # curl times it: the loop below only looks at the memory every 50 ms.
  curl -s -o "$out/big-answer.json" -w '%{http_code} %{time_total}' -X POST -H 'content-type: application/json' \
    --data "$body" "http://127.0.0.1:3320$path" >"$out/big-code" &
  local cpid=$!
  while kill -0 "$cpid" 2>/dev/null; do
    local now
    now=$(rss_tree "$pid")
    [ "$now" -gt "$peak" ] && peak=$now
    sleep 0.05
  done
  read -r code secs_taken <"$out/big-code" || true
  local journal
  journal=$(psql_pg "SELECT COUNT(*) || ' rows ' || COALESCE(SUM(LENGTH(s.output_json)), 0) || ' bytes' FROM blok_run_steps s JOIN blok_runs r USING (run_id) WHERE r.input_json LIKE '%$label%'")
  echo "{\"label\":\"$label\",\"status\":$code,\"ms\":$(awk -v s="$secs_taken" 'BEGIN { printf "%.1f", s * 1000 }'),\"peak_rss_kb\":$peak,\"journal\":\"$journal\",\"answer\":$(head -c 300 "$out/big-answer.json" | python3 -c 'import json,sys; print(json.dumps(sys.stdin.read()))')}"
}

scenario_big() {
  [ -n "$pg" ] || { echo "big needs BLOK_BENCH_PG" >&2; exit 2; }
  local dir
  dir=$(project big "${DEPTH:-15}")
  reset_pg
  serve "$dir" 3320 "$pg"
  local pid=${pids[-1]}
  echo "{\"label\":\"idle\",\"rss_kb\":$(rss_tree "$pid")}"
  for n in 1000 10000; do
    big_one "each-$n" /each "{\"id\":\"each-$n\",\"n\":$n}" "$pid"
  done
  for kb in 1024 5120; do
    big_one "blob-$kb" /blob "{\"id\":\"blob-$kb\",\"kb\":$kb}" "$pid"
  done
  big_one "deep-${DEPTH:-15}" /deep "{\"id\":\"deep-${DEPTH:-15}\",\"kb\":64}" "$pid"
  echo "{\"label\":\"after\",\"rss_kb\":$(rss_tree "$pid"),\"journal_mb\":$(psql_pg "SELECT pg_total_relation_size('blok_run_steps') / 1048576")}"
  stop_all
}

# Every route once, on SQLite: checks the project before a long run.
scenario_smoke() {
  local dir b=http://127.0.0.1:3300
  dir=$(project smoke 3)
  serve "$dir" 3300 "$dir/.blok/bench.sqlite"
  for route in "notes {\"id\":\"s1\",\"body\":\"x\",\"at\":1}" "hold {\"id\":\"s2\",\"ms\":5}" \
    "hold-tx {\"id\":\"s3\",\"ms\":5}" "each {\"id\":\"s4\",\"n\":100}" "blob {\"id\":\"s5\",\"kb\":4}" \
    "deep {\"id\":\"s6\",\"kb\":4}"; do
    echo "POST /${route%% *}: $(curl -s -X POST -H 'content-type: application/json' --data "${route#* }" "$b/${route%% *}" | head -c 200)"
  done
  echo "GET /notes: $(curl -s "$b/notes" | head -c 200)"
  echo "GET /ping: $(curl -s "$b/ping")"
  stop_all
}

case "${1:-}" in
  smoke) scenario_smoke ;;
  sqlite) scenario_sqlite ;;
  traces) scenario_traces "${2:-}" ;;
  pool) scenario_pool ;;
  big) scenario_big ;;
  *) sed -n '2,17p' "$0"; exit 2 ;;
esac
