#!/usr/bin/env bash
# End-to-end test of the image `blokctl deploy init` writes (BLOK-89).
#
# Generates an app with one node per language (all 13 by default), each reading the project
# database through ctx.sql, runs `blokctl deploy init`, builds the image with Docker, starts it
# against a Postgres container and calls every route: each must answer 200 with the row Postgres
# returned. BLOK Cloud builds apps with this same Dockerfile.
#
#   BLOKCTL=target/release/blokctl scripts/deploy-image-e2e/run.sh
#
# BLOKCTL        blokctl binary to generate the app and to put in the base image
#                (default: target/release/blokctl). Built on a glibc no newer than the build
#                stages' images (Ubuntu 24.04's 2.39 is fine).
# BLOKCTL_IMAGE  base image holding /usr/local/bin/blokctl; default: one made from $BLOKCTL.
# LANGS          languages to include, space separated (default: all 13).
# KEEP=1         keep the app folder, the image and the containers for a look afterwards.
# A handler may import a third-party package (ADR 0042): handlers/<lang>.packages.json goes into
# its contract's uses.packages, `blokctl deps lock` locks it, and its route must answer the same
# "package" value as handlers/<lang>.expect (when there is one).
# CA_BUNDLE      PEM bundle every build stage trusts, for a network behind a TLS-intercepting
#                proxy (changes only the test app's Dockerfile, never what deploy init writes).
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
BLOKCTL="$(realpath "${BLOKCTL:-$ROOT/target/release/blokctl}")"
LANGS="${LANGS:-nodejs bun python3 ruby php elixir dart go rust swift java kotlin csharp}"
DOCKER="${DOCKER:-docker}"
TAG="blok-deploy-e2e-$$"
NET="$TAG-net"
WORK="$(mktemp -d)"

log() { printf '\n==> %s\n' "$*" >&2; }

cleanup() {
  if [ "${KEEP:-0}" = 1 ]; then
    log "kept: app $WORK/app, image $TAG-app, containers $TAG-pg $TAG-app"
    return
  fi
  $DOCKER rm -f "$TAG-app" "$TAG-pg" >/dev/null 2>&1 || true
  $DOCKER network rm "$NET" >/dev/null 2>&1 || true
  $DOCKER rmi -f "$TAG-app" "$TAG-blokctl" >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT

ext_of() {
  case "$1" in
    nodejs) echo mjs ;; bun) echo ts ;; python3) echo py ;; ruby) echo rb ;; elixir) echo ex ;;
    rust) echo rs ;; kotlin) echo kt ;; csharp) echo cs ;; *) echo "$1" ;;
  esac
}

# Contract: { lang } in, { lang, db, package? } out, reads the database; packages from $2 if any.
write_contract() {
  python3 - "$1" "${2:-}" <<'PY'
import json, os, sys
path, packages = sys.argv[1], sys.argv[2]
c = json.load(open(path))
if packages and os.path.isfile(packages):
    c.setdefault("uses", {})["packages"] = json.load(open(packages))
c["effects"] = ["db.read"]
c["input"] = {"type": "object", "properties": {"lang": {"type": "string"}}, "required": ["lang"]}
c["output"] = {
    "type": "object",
    "additionalProperties": False,
    "properties": {"lang": {"type": "string"}, "db": {"type": "string"}, "package": {"type": "string"}},
    "required": ["lang", "db"],
}
c["reuse"] = {"checked": ["db/query@1"], "why": "deploy image e2e: ctx.sql from each language"}
json.dump(c, open(path, "w"), indent=2)
PY
}

make_app() {
  local ids=() lang
  for lang in $LANGS; do ids+=("runtime.$lang"); done
  cd "$WORK"
  "$BLOKCTL" init app --runtimes "$(IFS=,; echo "${ids[*]}")" >/dev/null
  cd app
  rm -rf nodes/v1/greet workflows/v1/hello
  for lang in $LANGS; do
    "$BLOKCTL" new node "e2e/$lang@1" --runtime "$lang" >/dev/null
    local dir="nodes/v1/$lang" ext cls
    ext="$(ext_of "$lang")"
    cls="$(tr '[:lower:]' '[:upper:]' <<<"${lang:0:1}")${lang:1}"
    find "$dir" -type f ! -name '*.contract.json' -delete
    sed "s/__CLASS__/$cls/" "$HERE/handlers/$lang.$ext" >"$dir/$lang.$ext"
    # A second file of the node (BLOK-656): helper.<ext> (Helper.java) beside the handler.
    local helper="helper"
    if [ "$lang" = java ]; then helper="Helper"; fi
    if [ -f "$HERE/handlers/$lang.beside.$ext" ]; then
      cp "$HERE/handlers/$lang.beside.$ext" "$dir/$helper.$ext"
    fi
    write_contract "$dir/$lang.contract.json" "$HERE/handlers/$lang.packages.json"
    "$BLOKCTL" new workflow "$lang" --method POST --path "/$lang" --node "e2e/$lang@1" >/dev/null
    python3 - "workflows/v1/$lang/$lang.json" "$lang" <<'PY'
import json, sys
path, lang = sys.argv[1], sys.argv[2]
w = json.load(open(path))
# Each route says its own language, so the caller has nothing to send.
w["steps"][0]["inputs"] = {"lang": lang}
w["trigger"]["http"].pop("body", None)
json.dump(w, open(path, "w"), indent=2)
PY
  done
  "$BLOKCTL" deps lock
  "$BLOKCTL" check
  "$BLOKCTL" deploy init --target fly >/dev/null
  if [ -n "${CA_BUNDLE:-}" ]; then trust_ca; fi
}

# After each FROM: curl, apt, cargo, go and the rest read the bundle instead of the system store.
trust_ca() {
  cp "$CA_BUNDLE" .e2e-ca.pem
  python3 - <<'PY'
lines = []
for line in open("Dockerfile").read().splitlines():
    lines.append(line)
    if line.startswith("FROM "):
        lines += [
            "COPY .e2e-ca.pem /e2e-ca.pem",
            "RUN mkdir -p /etc/apt/apt.conf.d && echo 'Acquire::https::CAInfo \"/e2e-ca.pem\";' > /etc/apt/apt.conf.d/99e2e-ca",
            "ENV SSL_CERT_FILE=/e2e-ca.pem CURL_CA_BUNDLE=/e2e-ca.pem CARGO_HTTP_CAINFO=/e2e-ca.pem NODE_EXTRA_CA_CERTS=/e2e-ca.pem HEX_CACERTS_PATH=/e2e-ca.pem GIT_SSL_CAINFO=/e2e-ca.pem",
        ]
open("Dockerfile", "w").write("\n".join(lines) + "\n")
PY
}

base_image() {
  if [ -n "${BLOKCTL_IMAGE:-}" ]; then
    echo "$BLOKCTL_IMAGE"
    return
  fi
  local ctx="$WORK/blokctl-image"
  mkdir -p "$ctx"
  cp "$BLOKCTL" "$ctx/blokctl"
  printf 'FROM debian:trixie-slim\nCOPY --chmod=0755 blokctl /usr/local/bin/blokctl\n' >"$ctx/Dockerfile"
  $DOCKER build -q -t "$TAG-blokctl" "$ctx" >/dev/null
  echo "$TAG-blokctl"
}

serve() {
  $DOCKER network create "$NET" >/dev/null
  $DOCKER run -d --name "$TAG-pg" --network "$NET" -e POSTGRES_PASSWORD=e2e -e POSTGRES_DB=app \
    postgres:16-alpine >/dev/null
  until $DOCKER exec "$TAG-pg" pg_isready -U postgres -d app >/dev/null 2>&1; do sleep 1; done
  $DOCKER run -d --name "$TAG-app" --network "$NET" -p 127.0.0.1::8080 \
    -e DATABASE_URL="postgres://postgres:e2e@$TAG-pg:5432/app" \
    -e BLOK_JWT_SECRET=deploy-image-e2e-secret-0123456789abcdef \
    "$TAG-app" >/dev/null
  PORT="$($DOCKER port "$TAG-app" 8080/tcp | head -n1 | sed 's/.*://')"
  local i
  for i in $(seq 1 120); do
    curl -fsS "http://127.0.0.1:$PORT/ready" >/dev/null 2>&1 && return 0
    sleep 1
  done
  $DOCKER logs "$TAG-app" >&2
  echo "the app never became ready" >&2
  return 1
}

call_routes() {
  local lang body code failed=0
  for lang in $LANGS; do
    body="$WORK/$lang.out"
    code="$(curl -sS -o "$body" -w '%{http_code}' -X POST -H 'content-type: application/json' \
      -d '{}' "http://127.0.0.1:$PORT/$lang" || echo 000)"
    if [ "$code" = 200 ] && python3 - "$body" "$lang" "$HERE/handlers" <<'PY'; then
import json, os, sys
out = json.load(open(sys.argv[1]))
expect = os.path.join(sys.argv[3], sys.argv[2] + ".expect")
package = open(expect).read().strip() if os.path.isfile(expect) else None
ok = out.get("lang") == sys.argv[2] and "PostgreSQL" in out.get("db", "")
sys.exit(0 if ok and (package is None or out.get("package") == package) else 1)
PY
      printf '  ok    %-8s %s\n' "$lang" "$(cut -c1-80 "$body")"
    else
      printf '  FAIL  %-8s HTTP %s %s\n' "$lang" "$code" "$(cut -c1-300 "$body" 2>/dev/null)"
      failed=1
    fi
  done
  if [ "$failed" = 1 ]; then
    $DOCKER logs "$TAG-app" 2>&1 | tail -n 100 >&2
    return 1
  fi
}

log "app with one node per language: $LANGS"
make_app
log "docker build (Dockerfile from blokctl deploy init)"
IMAGE="$(base_image)"
$DOCKER build --build-arg "BLOKCTL_IMAGE=$IMAGE" -t "$TAG-app" "$WORK/app"
log "serve against Postgres"
serve
log "routes"
call_routes
log "every route answered 200 from Postgres inside the image"
