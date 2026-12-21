#!/usr/bin/env bash
# Single sign-on between two BLOK apps (CLOUD-20, the bar of ADR 0054): a provider app with
# `@blok/auth --with provider` and two client apps with `--with oidc`, each with its own
# BLOK_JWT_SECRET (no shared secret), served by `blokctl serve`. sso.py signs in once at the
# provider and opens both apps, then runs the device grant, a key rotation under live tokens,
# refresh rotation and logout. Needs blokctl on PATH, node 22+, python3 and openssl.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
pids=()
cleanup() { for p in "${pids[@]:-}"; do kill "$p" 2>/dev/null || true; done; rm -rf "$work"; }
trap cleanup EXIT
cd "$work"
for port in 4100 4101 4102; do
  if curl -fs "http://127.0.0.1:$port/ready" >/dev/null 2>&1; then echo "port $port is taken: stop what serves it first" >&2; exit 1; fi
done
blokctl init idp --runtimes runtime.nodejs >/dev/null
(cd idp && blokctl add block @blok/auth --db sql --with provider >/dev/null)
mkdir -p idp/workflows/v1/login && cp "$here/login.json" idp/workflows/v1/login/login.json
(cd idp && blokctl connection add oauth --name oauth --field issuer=http://127.0.0.1:4100 \
  --field secret="$(openssl rand -hex 32)" --field emailsVerified=true >/dev/null)
add_client() { (cd idp && blokctl run workflows/auth/oauth-client-add@1 --input "$1" 2>/dev/null | sed -n 's/.*"clientSecret": "\(ocs_[^"]*\)".*/\1/p'); }
for app in appb:4101 appc:4102; do
  name="${app%%:*}"; port="${app##*:}"
  secret="$(add_client "{\"name\":\"$name\",\"clientId\":\"$name\",\"redirectUris\":[\"http://127.0.0.1:$port/auth/oidc/callback\"]}")"
  blokctl init "$name" --runtimes runtime.nodejs >/dev/null
  (cd "$name" && blokctl add block @blok/auth --db sql --with oidc >/dev/null && blokctl connection add oidc --name oidc \
    --field issuer=http://127.0.0.1:4100 --field clientId="$name" --field clientSecret="$secret" \
    --field redirectUri="http://127.0.0.1:$port/auth/oidc/callback" >/dev/null)
done
add_client '{"name":"blokctl CLI","clientId":"blokctl","public":true,"grantTypes":["urn:ietf:params:oauth:grant-type:device_code","refresh_token"],"postLogoutRedirectUris":["http://127.0.0.1:9/bye"]}' >/dev/null
for app in idp:4100 appb:4101 appc:4102; do
  name="${app%%:*}"; port="${app##*:}"
  (cd "$name" && BLOK_HTTP_ALLOW_PRIVATE=1 BLOK_JWT_SECRET="$(openssl rand -hex 32)" exec blokctl serve --port "$port" >"$work/$name.log" 2>&1) &
  pids+=($!)
done
for port in 4100 4101 4102; do
  for _ in $(seq 1 60); do curl -fs "http://127.0.0.1:$port/ready" >/dev/null && break; sleep 0.5; done
done
IDP_DIR="$work/idp" python3 "$here/sso.py"
