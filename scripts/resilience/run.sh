#!/usr/bin/env bash
# Runs the resilience scenarios (crates/blok-cli/tests/resilience_*.rs) against real processes:
# a private Postgres each test makes with initdb on port 25470 (BLOK_RESILIENCE_PG_PORT) and
# blokctl serve replicas on ports 3170-3186. Needs initdb/pg_ctl and bun on PATH.
#
#   scripts/resilience/run.sh postgres   # 1. Postgres restarted under load (~6 min)
#   scripts/resilience/run.sh queue      # 2. @blok/queue with a replica killed -9 mid-job (~4 min)
#   scripts/resilience/run.sh signals    # 3. waits and signals contested by 3 replicas (~2 min)
#   scripts/resilience/run.sh replica    # 5. a replica killed -9 mid-run, taken over by the other (~1 min)
#   scripts/resilience/run.sh chaos      # 6. three replicas killed -9 in turn under timers, signals and child runs (~2 min)
#   scripts/resilience/run.sh freeze     # 7. serve frozen (SIGSTOP) and restored, its connections gone silent (~3 min)
#   scripts/resilience/run.sh sleep      # 8. apps that sleep on a host: the agent, `blokctl edge` and serve (~3 min)
#   scripts/resilience/run.sh rest       # 9. an idle app lets its database sleep (~7 min)
#   scripts/resilience/run.sh soak       # 4. 2 h soak, 2 replicas, mixed load (BLOK_SOAK_MINUTES=120)
#   scripts/resilience/run.sh all        # 1-3 and 5
#   scripts/resilience/run.sh queue claim_runs_out   # only the tests whose name has this
#
# CI (.github/workflows/rust-core.yml) runs 1, 2, 3 and 5 with smaller loads
# (BLOK_RES_JOBS=80 BLOK_RES_KILLS=2 BLOK_RES_RUNS=40 BLOK_RES_LONG_OUTAGE_S=35) after the workspace tests.
#
# Knobs: BLOK_RES_OUTAGE_S, BLOK_RES_LONG_OUTAGE_S, BLOK_RES_JOBS, BLOK_RES_KILLS, BLOK_RES_RUNS, BLOK_SOAK_MINUTES,
# BLOK_RESILIENCE_KEEP=1 keeps the Postgres data dir. Logs and samples go to $BLOK_RESILIENCE_OUT
# (default $CARGO_TARGET_DIR/resilience, else target/resilience).
set -euo pipefail
cd "$(dirname "$0")/../.."

case "${1:-}" in
  postgres) tests=(resilience_postgres_restart) ;;
  queue) tests=(resilience_queue_kill) ;;
  signals) tests=(resilience_wait_signals) ;;
  soak) tests=(resilience_soak) ;;
  replica) tests=(resilience_replica_kill) ;;
  freeze) tests=(resilience_freeze) ;;
  sleep) tests=(resilience_sleep) ;;
  rest) tests=(resilience_db_rest) ;;
  chaos) tests=(chaos_durable) ;;
  all) tests=(resilience_postgres_restart resilience_queue_kill resilience_wait_signals resilience_replica_kill) ;;
  *) sed -n "2,22p" "$0"; exit 2 ;;
esac

free_gb=$(df -Pk / | awk 'NR==2 {print int($4 / 1048576)}')
if [ "$free_gb" -lt "${BLOK_RESILIENCE_MIN_FREE_GB:-8}" ]; then
  echo "Only ${free_gb} GB free on /: not starting a build." >&2
  exit 1
fi

target="${CARGO_TARGET_DIR:-target}"
out="${BLOK_RESILIENCE_OUT:-$target/resilience}"
mkdir -p "$out"
out=$(cd "$out" && pwd)
cargo build --offline -p blok-cli --bin blokctl
# A private copy: the target dir may be rebuilt by another checkout while replicas restart.
cp "$target/debug/blokctl" "$out/blokctl"
export BLOK_RESILIENCE_BIN="$out/blokctl"
export BLOK_RESILIENCE_OUT="$out"

status=0
for test in "${tests[@]}"; do
  # Build, copy and run the test binary itself: `cargo test` would hold the shared target/ lock
  # for the whole run (two hours for the soak).
  bin=$(cargo test --offline -p blok-cli --test "$test" --no-run --message-format=json \
    | python3 -c 'import sys, json
for line in sys.stdin:
    m = json.loads(line)
    if m.get("reason") == "compiler-artifact" and m.get("executable") and "test" in m["target"]["kind"]:
        print(m["executable"])')
  cp "$bin" "$out/$test"
  log="$out/$test-$(date +%Y%m%d-%H%M%S).log"
  echo "== $test (log: $log)"
  "$out/$test" "${@:2}" --ignored --nocapture --test-threads=1 2>&1 | tee "$log" || status=1
  grep '^RESULT' "$log" || true
done
exit "$status"
