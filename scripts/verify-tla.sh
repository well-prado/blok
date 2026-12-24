#!/usr/bin/env bash
# Model-checks verify/tla/DurableRuns.tla (BLOK-101): durable runs, leases, `started` events,
# ctx.stepStarts and first-write-wins steps. Needs Java 11+; downloads tla2tools.jar once.
#   scripts/verify-tla.sh            every config, each against what it must do
#   scripts/verify-tla.sh postgres   one config, full TLC output (read a counterexample here)
set -euo pipefail
cd "$(dirname "$0")/../verify/tla"

TLA_VERSION="${TLA_VERSION:-1.8.0}"
JAR="${TLA2TOOLS_JAR:-${XDG_CACHE_HOME:-$HOME/.cache}/blok/tla2tools-$TLA_VERSION.jar}"
if [ ! -f "$JAR" ]; then
  mkdir -p "$(dirname "$JAR")"
  curl -fsSL -o "$JAR.part" \
    "https://github.com/tlaplus/tlaplus/releases/download/v$TLA_VERSION/tla2tools.jar"
  mv "$JAR.part" "$JAR"
fi

tlc() {
  java -XX:+UseParallelGC -cp "$JAR" tlc2.TLC -workers auto -deadlock -noGenerateSpecTE \
    -metadir "${TMPDIR:-/tmp}/blok-tlc-$1-$$" -config "$1.cfg" DurableRuns.tla
}

if [ $# -gt 0 ]; then
  tlc "$1"
  exit $?
fi

# config:expected. "pass" must hold; "fail" is a mutation (or an open finding) that must break a
# property: a check never seen failing proves nothing.
CONFIGS=(
  "durable-runs:pass"
  "mutation-postgres-no-lock:fail"
  "mutation-unfenced-start:fail"
  "mutation-unfenced-save:fail"
  "mutation-unread-replay:fail"
  "mutation-settle-any:fail"
)
status=0
for entry in "${CONFIGS[@]}"; do
  config="${entry%%:*}"
  want="${entry##*:}"
  out="$(tlc "$config" 2>&1 || true)"
  if grep -q "No error has been found" <<<"$out"; then got=pass; else got=fail; fi
  broken="$(grep -oE '(Invariant|Action property|Temporal properties) [A-Za-z]* ?(is|were) violated' <<<"$out" | head -1 || true)"
  if [ "$got" = "$want" ]; then
    echo "ok    $config ($want${broken:+: $broken})"
  else
    echo "FAIL  $config: expected $want, got $got${broken:+ ($broken)}"
    status=1
  fi
done
exit $status
