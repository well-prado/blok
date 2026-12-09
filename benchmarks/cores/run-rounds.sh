#!/usr/bin/env bash
# Measure the cores in 3 rounds, rotating their order each round, one core at a
# time, each after the machine is quiet (1-minute load < 3, waits up to 15 min).
#
#   benchmarks/cores/run-rounds.sh main   # blok-ts, blok-rs, newblok-go -> results/rounds/r1..r3
#   benchmarks/cores/run-rounds.sh min    # ts-min, go-min, blok-rs      -> results/rounds-min/r1..r3
#
# Then merge by median and compare:
#   node benchmarks/cores/merge-rounds.ts                                        # main -> results/
#   node benchmarks/cores/merge-rounds.ts results/rounds-min results/min         # min
#   node benchmarks/cores/compare.ts [results/min]
#
# Needs: Blok built (`bun run build`), BLOK_RS_DIR (default ~/Projects/blok-core-rs,
# release build), NEWBLOK_DIR for `main` (a new-blok checkout with
# benchmarks/cores/bin/newblok-cores built), go-min built (go-min/bin/go-min).
set -u
SET="${1:-main}"
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
RS="${BLOK_RS_DIR:-$HOME/Projects/blok-core-rs}"
NB="${NEWBLOK_DIR:-}"
MIN_SCEN="inproc,grpc-go,grpc-python3,grpc-rust"

case "$SET" in
  main) ROUNDS_DIR="$HERE/results/rounds"
        ORDERS=("blok-ts blok-rs newblok-go" "newblok-go blok-ts blok-rs" "blok-rs newblok-go blok-ts")
        [ -n "$NB" ] || { echo "set NEWBLOK_DIR to the new-blok checkout"; exit 2; } ;;
  min)  ROUNDS_DIR="$HERE/results/rounds-min"
        ORDERS=("ts-min go-min blok-rs" "go-min blok-rs ts-min" "blok-rs ts-min go-min") ;;
  *)    echo "usage: $0 main|min"; exit 2 ;;
esac

load1() { sysctl -n vm.loadavg 2>/dev/null | awk '{print $2}' || awk '{print $1}' /proc/loadavg; }
wait_quiet() {
  for _ in $(seq 1 90); do
    awk -v l="$(load1)" 'BEGIN{exit !(l < 3)}' && break
    sleep 10
  done
  echo "[$(date +%T)] load before $1 (round $2): $(load1)"
}
run_core() { # $1 core, $2 round dir
  case "$1" in
    blok-ts) ( cd "$REPO" && node benchmarks/cores/blok-ts/bench.mjs --out "$2/blok-ts.json" ) ;;
    ts-min) ( cd "$REPO" && node benchmarks/cores/ts-min/bench.ts --scenario all --out "$2/ts-min.json" ) ;;
    go-min) ( cd "$HERE/go-min" && ./bin/go-min bench --scenario all --out "$2/go-min.json" ) ;;
    blok-rs)
      scen=all; [ "$SET" = min ] && scen="$MIN_SCEN"
      ( cd "$RS" && ./target/release/blok-rs bench --scenario "$scen" --out "$2/blok-rs.json" ) ;;
    newblok-go) ( cd "$NB" && benchmarks/cores/bin/newblok-cores --out "$2/newblok-go.json" ) ;;
  esac || echo "$1 exited non-zero"
}

"$HERE/workers/start.sh" || { echo "workers failed to start"; exit 1; }
round=0
for order in "${ORDERS[@]}"; do
  round=$((round + 1))
  dir="$ROUNDS_DIR/r$round"
  mkdir -p "$dir"
  echo "=== round $round: $order"
  for core in $order; do
    wait_quiet "$core" "$round"
    run_core "$core" "$dir"
    echo "[$(date +%T)] $core done (round $round)"
  done
done
"$HERE/workers/stop.sh"
echo "[$(date +%T)] all rounds done"
