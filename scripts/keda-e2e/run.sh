#!/usr/bin/env bash
# The manifests of `blokctl deploy init --target keda`, as generated, on a real Kubernetes (kind) with
# KEDA and its HTTP Add-on (BLOK-44): the app goes to zero, a request wakes it, a burst of jobs scales it
# out and every job runs once while it scales in, and a delayed job wakes it with no request at all.
#
#   BLOKCTL=target/debug/blokctl scripts/keda-e2e/run.sh
#
# Needs docker, kind, kubectl, helm, jq and a blokctl built on this machine.
set -euo pipefail

KEDA_VERSION="${KEDA_VERSION:-2.21.2}"
HTTP_ADDON_VERSION="${HTTP_ADDON_VERSION:-0.16.0}"
HERE="$(cd "$(dirname "$0")" && pwd)"
BLOKCTL="$(realpath "${BLOKCTL:-$(command -v blokctl)}")"
WORK="$(mktemp -d)"
CLUSTER=blok-keda-e2e
IMAGE=blok-keda-e2e:local
HOST=keda.example.com
JOBS=40

say() { printf '\n== %s (%ss)\n' "$*" "$SECONDS"; }
fail() {
	printf '\nFAIL: %s\n' "$*" >&2
	kubectl get deploy,pods,scaledobject,interceptorroute,hpa -o wide >&2 || true
	kubectl describe scaledobject >&2 || true
	kubectl logs -l app=shop --tail 40 >&2 || true
	kubectl -n keda logs deploy/keda-operator --tail 40 >&2 || true
	exit 1
}
cleanup() {
	[ -n "${KEEP:-}" ] || kind delete cluster --name "$CLUSTER" >/dev/null 2>&1 || true
	rm -rf "$WORK"
}
trap cleanup EXIT

sql() { kubectl exec deploy/postgres -- psql -U postgres -d shop -Atc "$1"; }
replicas() { kubectl get deploy shop -o json | jq '.status.replicas // 0'; }
until_replicas() { # until_replicas <jq test on the number> <seconds> <what>
	local end=$((SECONDS + $2))
	until replicas | jq -e "$1" >/dev/null; do
		[ "$SECONDS" -lt "$end" ] || fail "$3 (replicas: $(replicas))"
		sleep 2
	done
}
post() { # post <first job> <last job> <ms each takes> <delay>
	curl -sS -o "$WORK/answer" -w '%{http_code} in %{time_total}s\n' --max-time 90 -H "Host: $HOST" \
		-H 'content-type: application/json' http://127.0.0.1:18081/jobs \
		-d "$(jq -nc --argjson a "$1" --argjson b "$2" --argjson ms "$3" --arg delay "$4" '{jobs: [range($a; $b + 1) | tostring], ms: $ms, delay: $delay}')"
}

say "App and image"
cp -r "$HERE/app" "$WORK/shop"
cd "$WORK/shop"
"$BLOKCTL" init . --runtimes runtime.bun
rm -rf nodes/v1/greet workflows/v1/hello
"$BLOKCTL" check
"$BLOKCTL" deploy init --target keda --image "$IMAGE" --domain "$HOST" --studio
mkdir "$WORK/base"
cp "$BLOKCTL" "$WORK/base/blokctl"
printf 'FROM scratch\nCOPY blokctl /usr/local/bin/blokctl\n' >"$WORK/base/Dockerfile"
docker build -q -t blokctl:keda-e2e "$WORK/base"
docker build -q --build-arg BLOKCTL_IMAGE=blokctl:keda-e2e -t "$IMAGE" .

say "Cluster, Postgres, KEDA $KEDA_VERSION, HTTP Add-on $HTTP_ADDON_VERSION"
kind create cluster --name "$CLUSTER" --wait 120s
kind load docker-image "$IMAGE" --name "$CLUSTER"
kubectl create deployment postgres --image=postgres:17-alpine
kubectl set env deployment/postgres POSTGRES_PASSWORD=postgres POSTGRES_DB=shop
kubectl expose deployment postgres --port 5432
kubectl create secret generic shop-secrets \
	--from-literal=DATABASE_URL=postgres://postgres:postgres@postgres.default.svc.cluster.local:5432/shop?sslmode=disable \
	--from-literal=BLOK_JWT_SECRET=a-long-random-secret-for-this-test
helm repo add kedacore https://kedacore.github.io/charts >/dev/null
helm install keda kedacore/keda --version "$KEDA_VERSION" -n keda --create-namespace --wait --timeout 5m >/dev/null
helm install http-add-on kedacore/keda-add-ons-http --version "$HTTP_ADDON_VERSION" -n keda --wait --timeout 5m >/dev/null
kubectl rollout status deploy/postgres --timeout 120s

say "kubectl apply -f deploy/keda/"
kubectl apply -f deploy/keda/
kubectl rollout status deploy/shop --timeout 180s || fail "the app never became ready"
kubectl wait --for=condition=Ready scaledobject --all --timeout 90s || fail "a ScaledObject is not ready"
kubectl -n keda port-forward svc/keda-add-ons-http-interceptor-proxy 18081:8080 >"$WORK/forward.log" 2>&1 &
sleep 2

say "Idle: down to zero"
until_replicas '. == 0' 300 "the idle app did not go to zero"

say "A request wakes it, and its $JOBS jobs scale it out"
post 1 "$JOBS" 4000 0s
grep -q '"queued":true' "$WORK/answer" || fail "the request that woke the app got $(cat "$WORK/answer")"
until_replicas '. >= 2' 120 "the queue did not scale the app out"
end=$((SECONDS + 240))
until [ "$(sql 'SELECT count(DISTINCT job) FROM done')" = "$JOBS" ]; do
	[ "$SECONDS" -lt "$end" ] || fail "only $(sql 'SELECT count(DISTINCT job) FROM done') of $JOBS jobs ran"
	sleep 2
done
echo "jobs per pod:" && sql 'SELECT pod, count(*) FROM done GROUP BY pod'
[ "$(sql 'SELECT count(DISTINCT pod) FROM done')" -ge 2 ] || fail "one replica ran every job"

say "A job due in 5 minutes, then down to zero"
post 1001 1001 100 300s
grep -q '"queued":true' "$WORK/answer" || fail "the delayed job got $(cat "$WORK/answer")"
until_replicas '. == 0' 290 "the app did not go back to zero with only a job for later"
[ "$(sql "SELECT count(*) FROM done WHERE job = '1001'")" = 0 ] || fail "the delayed job ran before the app slept"

say "The due job wakes it with no request"
until_replicas '. >= 1' 330 "the due job did not wake the app"
end=$((SECONDS + 60))
until [ "$(sql "SELECT count(*) FROM done WHERE job = '1001'")" = 1 ]; do
	[ "$SECONDS" -lt "$end" ] || fail "the due job did not run"
	sleep 2
done
[ "$(sql 'SELECT count(*) FROM done')" = $((JOBS + 1)) ] || fail "a job ran twice: $(sql 'SELECT job, count(*) FROM done GROUP BY job HAVING count(*) > 1')"

say "Studio, asked for: from zero to a page, and an action that the sleeping app does"
kubectl exec deploy/shop -- blokctl studio keys add --name Ana --can see,operate >"$WORK/key"
KEY="$(head -1 "$WORK/key")"
# The interceptor inside the cluster stands for the app's public address.
sed -i "s|https://$HOST|http://$HOST:8080|" deploy/keda/studio/studio.yaml
kubectl apply -f deploy/keda/studio/
INTERCEPTOR="$(kubectl -n keda get svc keda-add-ons-http-interceptor-proxy -o jsonpath='{.spec.clusterIP}')"
kubectl patch deploy shop-studio --type merge -p "{\"spec\":{\"template\":{\"spec\":{\"hostAliases\":[{\"ip\":\"$INTERCEPTOR\",\"hostnames\":[\"$HOST\"]}]}}}}"
kubectl wait --for=condition=Ready scaledobject/shop-studio --timeout 90s || fail "Studio's ScaledObject is not ready"
studio_replicas() { kubectl get deploy shop-studio -o json | jq '.status.replicas // 0'; }
end=$((SECONDS + 420))
until [ "$(studio_replicas)" = 0 ] && [ "$(replicas)" = 0 ]; do
	[ "$SECONDS" -lt "$end" ] || fail "nobody uses Studio or the app, and they run (studio: $(studio_replicas), app: $(replicas))"
	sleep 2
done
code="$(curl -sS -o "$WORK/pause" -w '%{http_code}' --max-time 120 -X PUT -H "Host: studio.$HOST" -H "authorization: Bearer $KEY" \
	http://127.0.0.1:18081/__blok/api/v1/pauses/workflows/enqueue@1 -d '{"reason": "test"}')"
[ "$code" = 200 ] || fail "the action answered $code: $(cat "$WORK/pause")"
[ "$(sql "SELECT count(*) FROM blok_studio_acts WHERE status = 200")" = 1 ] || fail "the action is not in the record once"

say "PASS"
