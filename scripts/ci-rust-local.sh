#!/usr/bin/env bash
# Local full CI runner for the Blok 3 Rust core (mirrors .github/workflows/rust-core.yml).
# Runs fmt, strict clippy, Clean Architecture ring purity, cargo-deny, workspace tests, live TCP gRPC,
# live HTTP Registry, polyglot worker builds (every installed toolchain), ephemeral PostgreSQL
# (if initdb/pg_ctl installed), and 312-case conformance across Node.js, Bun, and Python 3.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OFFLINE_FLAG=""
if [[ "${BLOK_CI_OFFLINE:-1}" == "1" ]]; then
  OFFLINE_FLAG="--offline"
fi

echo "==> [1/8] Checking formatting (rustfmt)"
cargo fmt --all --check
# System nodes are declared by blok-engine's build.rs, which `cargo fmt` does not follow.
rustfmt --edition 2024 --check crates/blok-engine/src/nodes/*.rs

echo "==> [2/8] Running strict Clippy (-D warnings)"
cargo clippy $OFFLINE_FLAG --workspace --all-targets -- -D warnings

echo "==> [3/8] Verifying Clean Architecture Ring 1 & Ring 2 purity and cargo-deny"
# Read whole first: `cargo tree | grep -q` fails with pipefail when grep finds one and leaves early.
for pkg in blok-domain blok-engine; do
  tree=$(cargo tree $OFFLINE_FLAG -p "$pkg" -e normal)
  if grep -Eiq "reqwest|axum|sqlx|wasmtime|tonic" <<<"$tree"; then
    echo "ERROR: Infrastructure dependency leaked into $pkg!" >&2
    exit 1
  fi
done
tree=$(cargo tree $OFFLINE_FLAG -p blok-domain -e normal)
if grep -q "tokio" <<<"$tree"; then
  echo "ERROR: an async runtime leaked into blok-domain!" >&2
  exit 1
fi
echo "    blok-domain & blok-engine: 0 infrastructure dependencies."
# The GitHub cargo-deny job: licenses, ring bans and RustSec advisories (fetches the advisory DB).
if ! command -v cargo-deny >/dev/null 2>&1; then
  echo "ERROR: cargo-deny is not installed: cargo install cargo-deny --locked" >&2
  exit 1
fi
cargo deny --log-level warn --all-features check bans licenses advisories
echo "    cargo-deny: bans, licenses and advisories ok."

echo "==> [4/8] Running full workspace test suite"
cargo test $OFFLINE_FLAG --workspace

echo "==> [5/8] Running live TCP gRPC sidecar & live HTTP Registry tests"
BLOK_TEST_TCP_GRPC=1 cargo test $OFFLINE_FLAG -p blok-runtime-grpc --test cross_runtime_e2e
BLOK_TEST_HTTP_REGISTRY=1 cargo test $OFFLINE_FLAG -p blok-registry --test http_registry_e2e

echo "==> [6/8] Building and running persistent polyglot workers (Ruby, PHP, Elixir, Go, Rust, Swift, Java, Kotlin, C#, Dart)"
# Each language whose toolchain is installed builds its worker and proves output, ctx, declared
# errors and worker reuse; missing toolchains are reported as skipped (set
# BLOK_POLYGLOT_REQUIRE=all, or e.g. go,java, to make them fail instead).
# pipefail keeps a failing test fatal while the filter only trims handler debug output.
# The Rust worker build is itself a cargo build: keep it offline when this run is offline.
CARGO_NET_OFFLINE="$([[ -n "$OFFLINE_FLAG" ]] && echo true || echo false)" \
BLOK_POLYGLOT_E2E=1 cargo test $OFFLINE_FLAG -p blok-triggers --test polyglot_e2e -- --nocapture --test-threads=2 2>&1 \
  | { grep -E "^(test |skip |test result|thread .* panicked)" || true; }
# ctx.log and ctx.metrics in each language (ADR 0072).
BLOK_POLYGLOT_E2E=1 cargo test $OFFLINE_FLAG -p blok-triggers --test polyglot_says -- --nocapture --test-threads=2 2>&1 \
  | { grep -E "^(test |skip |test result|thread .* panicked)" || true; }
# A stopped run's step hears of it in each language (BLOK-463).
BLOK_POLYGLOT_E2E=1 cargo test $OFFLINE_FLAG -p blok-triggers --test polyglot_stop -- --nocapture --test-threads=2 2>&1 \
  | { grep -E "^(test |skip |test result|thread .* panicked)" || true; }
# Types from the contract (BLOK-91): typed handlers build and run, a wrong field fails the build.
BLOK_POLYGLOT_E2E=1 cargo test $OFFLINE_FLAG -p blok-triggers --test polyglot_files --test polyglot_types --test polyglot_kv -- --nocapture --test-threads=2 2>&1 \
  | { grep -E "^(test |skip |test result|thread .* panicked)" || true; }

# Third-party packages (ADR 0042): each language's polyglot_deps_<lang> test.
CARGO_NET_OFFLINE="$([[ -n "$OFFLINE_FLAG" ]] && echo true || echo false)" \
BLOK_POLYGLOT_E2E=1 cargo test $OFFLINE_FLAG -p blok-triggers --test 'polyglot_deps_*' -- --nocapture --test-threads=2 2>&1 \
  | { grep -E "^(test |skip |test result|thread .* panicked)" || true; }

echo "==> [7/8] Running live PostgreSQL conformance, crash-replay & serve replicas (if Postgres installed)"
if command -v initdb >/dev/null 2>&1 && command -v pg_ctl >/dev/null 2>&1; then
  PGDATA="$(mktemp -d /tmp/blok-ci-pg.XXXXXX)"
  PGPORT=55439
  cleanup_pg() {
    pg_ctl -D "$PGDATA" -m immediate stop >/dev/null 2>&1 || true
    rm -rf "$PGDATA"
  }
  trap cleanup_pg EXIT
  initdb -D "$PGDATA" -U blok --auth=trust --no-sync >/dev/null 2>&1
  pg_ctl -D "$PGDATA" -o "-p $PGPORT -k $PGDATA -h 127.0.0.1" -l "$PGDATA/pg.log" start >/dev/null
  createdb -h 127.0.0.1 -p "$PGPORT" -U blok blok_test
  BLOK_TEST_POSTGRES_URL="postgres://blok@127.0.0.1:$PGPORT/blok_test" \
    cargo test $OFFLINE_FLAG -p blok-store-sql --test sql_conformance --test migrations
  # Two `blokctl serve` replicas share block rows through this Postgres (ADR 0020).
  BLOK_TEST_POSTGRES_URL="postgres://blok@127.0.0.1:$PGPORT/blok_test" \
    cargo test $OFFLINE_FLAG -p blok-cli --test cli_e2e -- serve_replicas
  cleanup_pg
  trap - EXIT
else
  echo "    Skipped (initdb/pg_ctl not found on PATH)."
fi

echo "==> [8/8] Running 312-case conformance suite on Node.js, Bun, and Python 3"
# Copy the bindings this run built, wherever cargo puts them (a per-session CARGO_TARGET_DIR).
RELEASE_DIR="${CARGO_TARGET_DIR:-target}/release"
cargo build $OFFLINE_FLAG --release -p blok-napi -p blok-pyo3 -p blok-cli
TMPBIND="$(mktemp -d /tmp/blok-ci-bind.XXXXXX)"
trap 'rm -rf "$TMPBIND"' EXIT

case "$(uname -s)" in
  Darwin)
    cp "$RELEASE_DIR"/libblok_napi.dylib "$TMPBIND/blok_napi.node"
    cp "$RELEASE_DIR"/libblok_pyo3.dylib "$TMPBIND/blok_pyo3.so"
    ;;
  Linux)
    cp "$RELEASE_DIR"/libblok_napi.so "$TMPBIND/blok_napi.node"
    cp "$RELEASE_DIR"/libblok_pyo3.so "$TMPBIND/blok_pyo3.so"
    ;;
  *)
    echo "Unsupported OS for local binding copy: $(uname -s)" >&2
    exit 1
    ;;
esac

if command -v node >/dev/null 2>&1; then
  BLOK_NAPI_ADDON="$TMPBIND/blok_napi.node" node crates/blok-napi/js/test-conformance.mjs
fi
if command -v bun >/dev/null 2>&1; then
  BLOK_NAPI_ADDON="$TMPBIND/blok_napi.node" bun crates/blok-napi/js/test-conformance.mjs
fi
if command -v python3 >/dev/null 2>&1; then
  PYTHONPATH="$TMPBIND:$ROOT/crates/blok-pyo3/python" python3 -W ignore crates/blok-pyo3/python/test_conformance.py
  PYTHONPATH="$TMPBIND:$ROOT/crates/blok-pyo3/python" python3 -W ignore -c \
    "import blok_kernel as b; assert 'BlokKernelBuilder' in b.__all__ and 'fastapi_adapter' in b.__all__; print('blok_kernel package OK')"
fi

# Formal checks of the core (BLOK-101): the TLA+ model of durable runs when Java is here, then the
# exhaustive cron checks and, when Kani is installed, its proofs.
if command -v java >/dev/null 2>&1; then
  scripts/verify-tla.sh
fi
scripts/verify-kani.sh

# ACME against Pebble (CLOUD-43): opt in with BLOK_CI_PEBBLE=1 (needs Docker or Go, and the
# ports 5001, 5002, 14000 and 15000 free).
if [[ "${BLOK_CI_PEBBLE:-0}" == "1" ]]; then
  BLOK_CI_OFFLINE_FLAG="$OFFLINE_FLAG" scripts/edge-pebble-test.sh
else
  echo "    ACME against Pebble skipped (BLOK_CI_PEBBLE=1 runs scripts/edge-pebble-test.sh)."
fi

# Optional: the edge parity suite (CLOUD-47), BLOK's edge and Caddy through one scenario (ACME
# through Pebble with a forced renewal, routing by Host, HTTP/2, gzip/brotli, WebSocket, SSE,
# ranges, 304). Needs Docker, Go and network for the first tools download; off unless asked.
if [[ "${BLOK_CI_EDGE_PARITY:-0}" == "1" ]]; then
  echo "==> [optional] Edge parity suite (tests/edge_parity) against: ${BLOK_CI_EDGE_PARITY_TARGETS:-caddy edge}"
  if ! docker info >/dev/null 2>&1; then
    echo "ERROR: BLOK_CI_EDGE_PARITY=1 but Docker is not available." >&2
    exit 1
  fi
  if ! command -v caddy >/dev/null 2>&1 && [[ ! -x "${BLOK_EDGE_TOOLS:-$HOME/.cache/blok-edge-tools}/bin/caddy" ]]; then
    tests/edge_parity/fetch-tools.sh
  fi
  EDGE_BLOKCTL="$RELEASE_DIR/blokctl"
  [[ "$EDGE_BLOKCTL" == /* ]] || EDGE_BLOKCTL="$ROOT/$EDGE_BLOKCTL"
  for target in ${BLOK_CI_EDGE_PARITY_TARGETS:-caddy edge}; do
    BLOKCTL="$EDGE_BLOKCTL" tests/edge_parity/run.sh "$target"
  done
else
  echo "    Edge parity suite skipped (set BLOK_CI_EDGE_PARITY=1 to run it)."
fi

echo ""
echo "ALL BLOK 3 RUST CORE LOCAL CI GATES PASSED 100%!"
