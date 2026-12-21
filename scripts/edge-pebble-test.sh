#!/usr/bin/env bash
# Runs blok-router's ACME tests (crates/blok-router/tests/acme_pebble.rs) against Pebble, Let's
# Encrypt's test CA. Pebble runs in Docker on the host network (ghcr.io/letsencrypt/pebble), or,
# without Docker, from `go run` with pebble-challtestsrv as its DNS. Either way the VA resolves
# the tests' *.blok.test names to 127.0.0.1 and validates HTTP-01 on BLOK_TEST_PEBBLE_HTTP_PORT
# (5002) and TLS-ALPN-01 on BLOK_TEST_PEBBLE_TLS_PORT (5001), where the tests' router listens.
#
#   ./scripts/edge-pebble-test.sh            # start Pebble, run the tests, stop Pebble
#   BLOK_PEBBLE_RUNNER=go ./scripts/edge-pebble-test.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

HTTP_PORT="${BLOK_TEST_PEBBLE_HTTP_PORT:-5002}"
TLS_PORT="${BLOK_TEST_PEBBLE_TLS_PORT:-5001}"
ACME_PORT="${BLOK_PEBBLE_PORT:-14000}"
MGMT_PORT="${BLOK_PEBBLE_MANAGEMENT_PORT:-15000}"
DNS_PORT="${BLOK_PEBBLE_DNS_PORT:-8053}"
CTS_MGMT_PORT="${BLOK_PEBBLE_CTS_MANAGEMENT_PORT:-8055}"
IMAGE="${BLOK_PEBBLE_IMAGE:-ghcr.io/letsencrypt/pebble:latest}"
PEBBLE_VERSION="${BLOK_PEBBLE_VERSION:-latest}"
NAMES=(http01.blok.test alpn.blok.test www.alpn.blok.test renew.blok.test down.blok.test restart.blok.test)

RUNNER="${BLOK_PEBBLE_RUNNER:-}"
if [[ -z "$RUNNER" ]]; then
  if command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1; then RUNNER=docker
  elif command -v go >/dev/null 2>&1; then RUNNER=go
  else
    echo "ERROR: Pebble needs Docker or Go" >&2
    exit 1
  fi
fi

# A Pebble (or anything) already on these ports would answer instead of ours: refuse to start.
for port in "$ACME_PORT" "$MGMT_PORT" "$HTTP_PORT" "$TLS_PORT"; do
  if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
    echo "ERROR: port $port is already in use; stop what listens there or set BLOK_PEBBLE_*_PORT" >&2
    exit 1
  fi
done

WORK="$(mktemp -d /tmp/blok-pebble.XXXXXX)"
CONTAINER="blok-pebble-$$"
PIDS=()
cleanup() {
  if [[ "$RUNNER" == docker ]]; then docker rm -f "$CONTAINER" >/dev/null 2>&1 || true; fi
  for pid in "${PIDS[@]}"; do kill "$pid" 2>/dev/null || true; done
  rm -rf "$WORK"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# Pebble's own config, with its test certificates (localhost, signed by pebble.minica.pem).
write_config() {
  local certs="$1"
  cat >"$WORK/pebble-config.json" <<JSON
{
  "pebble": {
    "listenAddress": "0.0.0.0:${ACME_PORT}",
    "managementListenAddress": "127.0.0.1:${MGMT_PORT}",
    "certificate": "${certs}/localhost/cert.pem",
    "privateKey": "${certs}/localhost/key.pem",
    "httpPort": ${HTTP_PORT},
    "tlsPort": ${TLS_PORT},
    "ocspResponderURL": "",
    "externalAccountBindingRequired": false,
    "retryAfter": { "authz": 1, "order": 1 },
    "keyAlgorithm": "ecdsa",
    "profiles": { "default": { "description": "tests", "validityPeriod": 7776000 } }
  }
}
JSON
}

# No random VA sleeps, no injected bad nonces, every order validated again.
export PEBBLE_VA_NOSLEEP=1 PEBBLE_WFE_NONCEREJECT=0 PEBBLE_AUTHZREUSE=0

if [[ "$RUNNER" == docker ]]; then
  echo "==> Starting Pebble in Docker ($IMAGE)"
  id="$(docker create "$IMAGE")"
  docker cp "$id:/test/certs" "$WORK/certs" >/dev/null
  docker rm "$id" >/dev/null
  write_config /work/certs
  hosts=()
  for name in "${NAMES[@]}"; do hosts+=(--add-host "$name:127.0.0.1"); done
  docker run -d --rm --name "$CONTAINER" --network host "${hosts[@]}" -v "$WORK:/work:ro" \
    -e PEBBLE_VA_NOSLEEP -e PEBBLE_WFE_NONCEREJECT -e PEBBLE_AUTHZREUSE \
    "$IMAGE" -config /work/pebble-config.json -strict >/dev/null
else
  echo "==> Starting Pebble and pebble-challtestsrv with go install (pebble/v2@${PEBBLE_VERSION})"
  GOBIN="$WORK/bin" go install "github.com/letsencrypt/pebble/v2/cmd/pebble@${PEBBLE_VERSION}" \
    "github.com/letsencrypt/pebble/v2/cmd/pebble-challtestsrv@${PEBBLE_VERSION}"
  src="$(go env GOMODCACHE)/github.com/letsencrypt/pebble/v2@$(go list -m -f '{{.Version}}' "github.com/letsencrypt/pebble/v2@${PEBBLE_VERSION}")"
  cp -r "$src/test/certs" "$WORK/certs"
  chmod -R u+w "$WORK/certs"
  write_config "$WORK/certs"
  # Answers every A query with 127.0.0.1; its own challenge servers stay off the tests' ports.
  "$WORK/bin/pebble-challtestsrv" -defaultIPv4 127.0.0.1 -defaultIPv6 "" -dnsserver "127.0.0.1:${DNS_PORT}" \
    -management "127.0.0.1:${CTS_MGMT_PORT}" -http01 "" -https01 "" -tlsalpn01 "" -doh "" \
    >"$WORK/challtestsrv.log" 2>&1 &
  PIDS+=($!)
  "$WORK/bin/pebble" -config "$WORK/pebble-config.json" -strict -dnsserver "127.0.0.1:${DNS_PORT}" \
    >"$WORK/pebble.log" 2>&1 &
  PIDS+=($!)
fi

echo "==> Waiting for the directory on :${ACME_PORT}"
for _ in $(seq 1 50); do
  if curl -fsS --cacert "$WORK/certs/pebble.minica.pem" "https://localhost:${ACME_PORT}/dir" >/dev/null 2>&1; then
    break
  fi
  sleep 0.2
done
curl -fsS --cacert "$WORK/certs/pebble.minica.pem" "https://localhost:${ACME_PORT}/dir" >/dev/null

echo "==> Running blok-router's ACME tests against Pebble"
BLOK_TEST_PEBBLE=1 \
BLOK_TEST_PEBBLE_DIRECTORY="https://localhost:${ACME_PORT}/dir" \
BLOK_TEST_PEBBLE_CA="$WORK/certs/pebble.minica.pem" \
BLOK_TEST_PEBBLE_HTTP_PORT="$HTTP_PORT" \
BLOK_TEST_PEBBLE_TLS_PORT="$TLS_PORT" \
  cargo test ${BLOK_CI_OFFLINE_FLAG:-} -p blok-router --test acme_pebble -- --test-threads=1 "$@"
