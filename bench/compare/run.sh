#!/usr/bin/env bash
# Measures one contender on a clean database: ./run.sh <blok|nest|laravel|temporal|inngest>
# Needs Docker with compose, Node.js 24, jq, wrk and four CPUs. DURATION (default 15) is each wrk run in seconds.
set -euo pipefail
cd "$(dirname "$0")"
who=$1 base=http://127.0.0.1:8080 seconds=${DURATION:-15}
dc() { docker compose --profile "$who" "$@"; }
memory() { # MiB of the contender's containers, without the database and the payment provider
  echo "== $who memory, $1"
  docker stats --no-stream --format '{{.Name}} {{.MemUsage}}' $(dc ps -q) | grep -Ev 'compare-(db|psp)-' |
    awk '{ v = $2; u = v; gsub(/[0-9.]/, "", u); sub(/[A-Za-z]+$/, "", v); if (u == "GiB") v *= 1024; if (u == "KiB") v /= 1024
           printf "  %s %.0f MiB\n", $1, v; sum += v } END { printf "  total %.0f MiB\n", sum }'
}
trap 'dc logs --tail 40 > "$who.log" 2>&1 || true; dc down -v >/dev/null 2>&1' EXIT
dc down -v >/dev/null 2>&1 || true
dc up -d --build --quiet-pull >"$who.build.log" 2>&1 || { tail -40 "$who.build.log"; exit 1; }

api() {
  for _ in $(seq 120); do curl -fsS "$base/orders/1" >/dev/null 2>&1 && break; sleep 1; done
  # The same answers from everyone, before any number counts.
  [ "$(curl -s "$base/orders/1" | jq -Sc .)" = '{"amount":1,"customer":"customer-1","id":"1","status":"new"}' ]
  [ "$(curl -s -o /dev/null -w '%{http_code}' "$base/orders/none")" = 404 ]
  [ "$(curl -s -H 'content-type: application/json' -d '{"customer":"a","amount":0}' -o /dev/null -w '%{http_code}' "$base/orders")" = 422 ]
  [ "$(curl -s -H 'content-type: application/json' -d '{"customer":"a","amount":5}' -o /dev/null -w '%{http_code}' "$base/orders")" = 201 ]
  sleep 5; memory "at rest"
  wrk -t1 -c50 -d5s "$base/orders/1" >/dev/null
  for c in 1 50; do echo "== $who GET, $c connections"; taskset -c 3 wrk -t1 -c$c -d"${seconds}s" --latency "$base/orders/77"; done
  for c in 1 50; do echo "== $who POST, $c connections"; taskset -c 3 wrk -t1 -c$c -d"${seconds}s" --latency -s post.lua "$base/orders"; done
  memory "after the load"
}
durable() {
  local order='{"id":"probe-ID","customer":"probe","amount":AMOUNT,"requestedAt":1}' state
  for _ in $(seq 180); do # Inngest finds the app by polling, so the first event waits for that
    curl -fsS "$base/checkout" -H 'content-type: application/json' -d "$(sed "s/ID/$RANDOM$RANDOM/;s/AMOUNT/5/" <<<"$order")" >/dev/null 2>&1 || true
    sleep 1
    state=$(dc exec -T db psql -U app -Atc "SELECT count(*) FROM orders WHERE id LIKE 'probe-%' AND status = 'paid'")
    [ "$state" -gt 0 ] && break
  done
  curl -s "$base/checkout" -H 'content-type: application/json' -d "$(sed 's/ID/declined/;s/AMOUNT/13/' <<<"$order")" >/dev/null
  for _ in $(seq 30); do
    state=$(dc exec -T db psql -U app -Atc "SELECT status FROM orders WHERE id = 'probe-declined'"); [ "$state" = released ] && break; sleep 1
  done
  [ "$state" = released ] || { echo "a declined card ended as '$state'"; exit 1; }
  sleep 5; memory "at rest (durable)"
  taskset -c 3 node durable.mjs burst 200 >/dev/null
  echo "== $who burst"; taskset -c 3 node durable.mjs burst 2000
  echo "== $who steady, 20 a second"; taskset -c 3 node durable.mjs steady 400 20
  memory "after the durable load"
}
case $who in
  blok) api; durable ;;
  nest | laravel) api ;;
  temporal | inngest) durable ;;
esac
