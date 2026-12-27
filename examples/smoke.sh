#!/usr/bin/env bash
# Starts an example the way its README says and uses it: examples/smoke.sh <app>
# BLOKCTL_IMAGE picks the blokctl image it is built on (default: the released one in its Dockerfile).
set -euo pipefail
cd "$(dirname "$0")/$1"
export PORT="${PORT:-8080}"
base="http://127.0.0.1:$PORT"
trap 'code=$?; [ $code = 0 ] || docker compose logs --tail 60; docker compose down -v >/dev/null 2>&1; exit $code' EXIT

call() { # call <expected status> <method> <path> [json]: prints the body
  local want=$1 method=$2 path=$3 out status
  out=$(curl -sS -X "$method" "$base$path" -w '\n%{http_code}' ${token:+-H "authorization: Bearer $token"} \
    ${4:+-H 'content-type: application/json' -d "$4"})
  status=${out##*$'\n'}
  [ "$status" = "$want" ] || { echo "$method $path: expected $want, got $status: ${out%$'\n'*}" >&2; return 1; }
  printf '%s' "${out%$'\n'*}"
}
sign_up() { token='' call 201 POST /auth/signup "{\"email\":\"$1@example.com\",\"password\":\"a long passphrase\"}" | jq -r .token; }

docker compose up --build --wait
call 200 GET /ready >/dev/null
case $1 in
  taskhub)
    call 401 GET /projects >/dev/null
    token=$(sign_up ana)
    project=$(call 201 POST /projects '{"name":"Launch"}' | jq -r .id)
    task=$(call 201 POST /tasks "{\"project_id\":\"$project\",\"title\":\"Announce\"}" | jq -r .id)
    call 200 PATCH "/tasks/$task" '{"done":true}' >/dev/null
    [ "$(call 200 GET "/tasks?project_id=$project" | jq -c '[.items[].title]')" = '["Announce"]' ]
    token=$(sign_up bob)
    call 404 GET "/tasks/$task" >/dev/null
    call 404 POST /tasks "{\"project_id\":\"$project\",\"title\":\"Not mine\"}" >/dev/null
    # A restart keeps the data: it is in Postgres, not in the container.
    docker compose restart app >/dev/null 2>&1 && docker compose up --wait >/dev/null 2>&1
    call 200 POST /auth/login '{"email":"ana@example.com","password":"a long passphrase"}' >/dev/null
    ;;
  saas-pilot)
    page=$(call 200 GET /login)
    [[ $page == *'<html'* ]]
    token=$(sign_up ana)
    call 201 POST /projects '{"name":"Launch"}' >/dev/null
    ;;
  polyglot-chain)
    order='{"customer":" ana silva","state":"SP","lines":[{"name":"Coffee","quantity":2,"unitCents":1990},{"name":"Filter","quantity":1,"unitCents":850}]}'
    [ "$(call 200 POST /checkout "$order" | jq .totalCents)" = 7199 ]
    call 422 POST /checkout "${order/SP/XX}" >/dev/null
    ;;
esac
echo "$1: ok"
