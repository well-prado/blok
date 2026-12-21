#!/usr/bin/env bash
# Bounded checks of blok-domain's pure functions (BLOK-101): the exhaustive cron tests, then the
# Kani proofs of property arithmetic. Needs `cargo install --locked kani-verifier && cargo kani
# setup` for the second part (about 30 s); without Kani it runs the first and says so.
set -euo pipefail
cd "$(dirname "$0")/.."

cargo test -q -p blok-domain --lib cron::exhaustive

if ! command -v cargo-kani >/dev/null 2>&1; then
  echo "skip  Kani is not installed (cargo install --locked kani-verifier && cargo kani setup)"
  exit 0
fi
cd crates/blok-domain
status=0
for harness in integer_arithmetic_is_exact_or_refused division_never_panics; do
  if out="$(cargo kani --harness "$harness" 2>&1)" && grep -q "VERIFICATION:- SUCCESSFUL" <<<"$out"; then
    echo "ok    kani $harness"
  else
    echo "FAIL  kani $harness"
    grep -E "Failed Checks|VERIFICATION" <<<"$out" || tail -20 <<<"$out"
    status=1
  fi
done
exit $status
