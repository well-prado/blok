#!/usr/bin/env bash
# BLOK-39: `blokctl dev` on a big project. Generates N nodes + N workflows, then measures
#   boot (until /ready answers), idle CPU of the blokctl process, and the reload after one
#   workflow edit, a second edit of that workflow and one handler edit (wall time until the
#   route serves the change).
# Usage: scripts/dev-reload-bench/bench.sh <path to blokctl> [N] [port]
set -euo pipefail
BLOKCTL=$(realpath "$1"); N=${2:-300}; PORT=${3:-3917}
HERE=$(cd "$(dirname "$0")" && pwd)
DIR=$(mktemp -d /tmp/blok-dev-bench.XXXXXX)
python3 "$HERE/gen_project.py" "$DIR" "$N"
cd "$DIR"
now() { date +%s%N; }
ms() { echo $(( ($2 - $1) / 1000000 )); }
post() { curl -s -X POST -H 'content-type: application/json' -d '{"name":"x"}' "http://127.0.0.1:$PORT$1"; }

t0=$(now)
"$BLOKCTL" dev --port "$PORT" >"$DIR/dev.log" 2>&1 &
PID=$!
trap 'kill $PID 2>/dev/null; wait $PID 2>/dev/null; rm -rf "$DIR"' EXIT
until curl -sf "http://127.0.0.1:$PORT/ready" >/dev/null; do
  kill -0 $PID 2>/dev/null || { cat "$DIR/dev.log"; exit 1; }
  sleep 0.05
done
t1=$(now)
first=$(post /g0/w0)
t2=$(now)
echo "nodes=$N workflows=$N"
echo "boot_ms=$(ms $t0 $t1) first_request_ms=$(ms $t1 $t2) ($first)"

ticks() { awk '{print $14 + $15}' "/proc/$PID/stat"; }
HZ=$(getconf CLK_TCK)
sleep 2
c0=$(ticks); sleep 10; c1=$(ticks)
echo "idle_cpu_percent=$(awk -v d=$((c1 - c0)) -v hz="$HZ" 'BEGIN { printf "%.1f", d * 100 / hz / 10 }')"

wf=workflows/v1/g1/w1/w1.json
t3=$(now)
sed -i 's#"path": "/g1/w1"#"path": "/g1/w1-edited"#' "$wf"
until [ "$(curl -s -o /dev/null -w '%{http_code}' -X POST -H 'content-type: application/json' -d '{"name":"x"}' "http://127.0.0.1:$PORT/g1/w1-edited")" = 200 ]; do sleep 0.02; done
t4=$(now)
echo "workflow_edit_to_served_ms=$(ms $t3 $t4)"
sleep 3
t3=$(now)
sed -i 's#"path": "/g1/w1-edited"#"path": "/g1/w1-again"#' "$wf"
until [ "$(curl -s -o /dev/null -w '%{http_code}' -X POST -H 'content-type: application/json' -d '{"name":"x"}' "http://127.0.0.1:$PORT/g1/w1-again")" = 200 ]; do sleep 0.02; done
t4=$(now)
echo "same_workflow_again_ms=$(ms $t3 $t4)"

h=nodes/v1/g2/n2/n2.mjs
t5=$(now)
sed -i 's#n2: #n2 edited: #' "$h"
until post /g2/w2 | grep -q 'n2 edited'; do sleep 0.02; done
t6=$(now)
echo "handler_edit_to_served_ms=$(ms $t5 $t6)"
echo "--- dev log (reload lines)"
grep -E 'reloaded|reload' "$DIR/dev.log" | tail -n 5 || true
