#!/usr/bin/env bash
# Runs the image of `blokctl deploy init --target aws-lambda` as AWS Lambda does (BLOK-45): under
# AWS's own Runtime Interface Emulator, with a read-only disk but /tmp, a user the image does not
# know, the Web Adapter as an extension and requests as API Gateway events. It needs no AWS account.
# What only the real service has (the freeze between requests, its cold start) is not covered.
#
#   BLOKCTL=target/release/blokctl scripts/deploy-image-e2e/lambda.sh
#
# BLOKCTL  blokctl binary to generate the app and to put in the image (default: target/release/blokctl)
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BLOKCTL="$(realpath "${BLOKCTL:-$HERE/../../target/release/blokctl}")"
RIE_URL=https://github.com/aws/aws-lambda-runtime-interface-emulator/releases/latest/download/aws-lambda-rie
TAG="blok-lambda-e2e-$$"
WORK="$(mktemp -d)"

cleanup() {
  docker rm -f "$TAG-fn" "$TAG-pg" >/dev/null 2>&1 || true
  docker network rm "$TAG" >/dev/null 2>&1 || true
  docker rmi -f "$TAG-app" "$TAG-blokctl" >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT
fail() { echo "FAIL: $*" >&2; docker logs "$TAG-fn" >&2 || true; exit 1; }

cd "$WORK"
"$BLOKCTL" init app --runtimes runtime.bun,runtime.python3 >/dev/null
cd app
"$BLOKCTL" new node "e2e/count@1" --runtime python3 >/dev/null
"$BLOKCTL" new workflow count --method POST --path /count --node "e2e/count@1" >/dev/null
"$BLOKCTL" deploy init --target aws-lambda

# Amazon's public registry answers a machine without an account with HTTP 429 when many ask from the
# same address (BLOK-665): the adapter's image is kept in CACHE, and asked for again after a wait.
CACHE="${BLOK_IMAGE_CACHE:-$HOME/.cache/blok/images}"
ADAPTER=$(sed -n 's/^COPY --from=\(public.ecr.aws[^ ]*\) .*/\1/p' Dockerfile.lambda)
[ -n "$ADAPTER" ] || fail "Dockerfile.lambda takes no adapter from public.ecr.aws"
KEPT="$CACHE/$(tr '/:' '__' <<<"$ADAPTER").tar"
if [ -s "$KEPT" ]; then
  docker load -q -i "$KEPT" >/dev/null
else
  for wait in 15 30 60 90 120 0; do
    if docker pull -q "$ADAPTER" >/dev/null; then break; fi
    [ "$wait" -gt 0 ] || fail "public.ecr.aws did not give $ADAPTER"
    sleep "$wait"
  done
  mkdir -p "$CACHE" && docker save -o "$KEPT.part" "$ADAPTER" && mv "$KEPT.part" "$KEPT"
fi

mkdir "$WORK/base" && cp "$BLOKCTL" "$WORK/base/blokctl"
printf 'FROM scratch\nCOPY blokctl /usr/local/bin/blokctl\n' >"$WORK/base/Dockerfile"
docker build -q -t "$TAG-blokctl" "$WORK/base" >/dev/null
docker build -q -f Dockerfile.lambda --build-arg BLOKCTL_IMAGE="$TAG-blokctl" -t "$TAG-app" . >/dev/null
curl -fsSL "$RIE_URL" -o "$WORK/aws-lambda-rie" && chmod 755 "$WORK/aws-lambda-rie"

docker network create "$TAG" >/dev/null
docker run -d --name "$TAG-pg" --network "$TAG" -e POSTGRES_HOST_AUTH_METHOD=trust postgres:16-alpine >/dev/null
until docker exec "$TAG-pg" pg_isready -h 127.0.0.1 -q; do sleep 1; done

docker run -d --name "$TAG-fn" --network "$TAG" -p 127.0.0.1::9000 \
  --read-only --tmpfs /tmp:size=512m --user 993:990 --memory 512m \
  -v "$WORK/aws-lambda-rie:/rie:ro" --entrypoint /rie \
  -e DATABASE_URL="postgres://postgres@$TAG-pg/postgres" -e BLOK_DB_POOL_MAX=2 \
  -e BLOK_JWT_SECRET="$(openssl rand -hex 32)" \
  "$TAG-app" --runtime-interface-emulator-address 0.0.0.0:9000 \
  blokctl serve --host 0.0.0.0 >/dev/null
URL="http://$(docker port "$TAG-fn" 9000 | head -1)/2015-03-31/functions/function/invocations"

# invoke METHOD PATH BODY: the answer the function gives API Gateway (an HTTP API, payload 2.0).
invoke() {
  python3 - "$URL" "$@" <<'PY'
import json, sys, time, urllib.request
url, method, path, body = sys.argv[1:]
event = {
    "version": "2.0", "routeKey": "$default", "rawPath": path, "rawQueryString": "", "isBase64Encoded": False,
    "headers": {"content-type": "application/json", "host": "e2e.lambda-url.local"}, "body": body,
    "requestContext": {
        "accountId": "0", "apiId": "e2e", "domainName": "e2e.lambda-url.local", "domainPrefix": "e2e",
        "requestId": "e2e", "routeKey": "$default", "stage": "$default", "timeEpoch": int(time.time() * 1000),
        "time": "01/Jan/2026:00:00:00 +0000",
        "http": {"method": method, "path": path, "protocol": "HTTP/1.1", "sourceIp": "127.0.0.1", "userAgent": "e2e"},
    },
}
start = time.time()
req = urllib.request.Request(url, json.dumps(event).encode())
answer = json.loads(urllib.request.urlopen(req, timeout=30).read())
print(f"{method} {path}: {answer.get('statusCode', answer)} in {(time.time() - start) * 1000:.0f} ms", file=sys.stderr)
print(json.dumps(answer))
PY
}

# answers METHOD PATH BODY TEXT: whether the answer holds TEXT. The whole answer is read first: with
# `invoke | grep -q`, grep may leave before invoke has written, and pipefail then fails the pipe.
answers() {
  local answer
  answer=$(invoke "$1" "$2" "$3") && [[ $answer == *"$4"* ]]
}

sleep 1
# The first one starts the function, as a cold start does.
answers POST /hello '{"name":"Lambda"}' 'Hello, Lambda!' || fail "POST /hello (Bun)"
answers POST /hello '{"name":"again"}' 'Hello, again!' || fail "a second POST /hello"
answers POST /count '{}' '"statusCode": 200' || fail "POST /count (Python)"
answers GET /health '' '"statusCode": 200' || fail "GET /health"
answers GET /nothing '' '"statusCode": 404' || fail "an unknown path is a 404"
echo "The Lambda image answers under AWS's emulator."
