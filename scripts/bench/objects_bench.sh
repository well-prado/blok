#!/usr/bin/env bash
# `blokctl objects` against MinIO and Garage (CLOUD-18, ADR 0021 gate 2) with minio/warp: one
# copy on the same disk, synced before it is acknowledged, one server at a time.
#
#   scripts/bench/objects_bench.sh minio | garage | blok   # measure one (about a minute)
#   scripts/bench/objects_bench.sh table                   # the table and the bar: at least 70% of MinIO
#
# Knobs: BENCH_DURATION (8s), BENCH_DATA (a folder on the disk to measure), BENCH_OUT, BLOKCTL (a
# release build), BENCH_DB (a postgres:// URL for BLOK's index; SQLite without it).
# Needs docker, python3 and curl.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
WHICH="${1:?minio, garage, blok or table}"
MINIO="${MINIO_IMAGE:-docker.io/pgsty/silo:RELEASE.2026-09-16T00-00-00Z}"
GARAGE="${GARAGE_IMAGE:-docker.io/dxflrs/garage:v2.1.0}"
WARP="${WARP_IMAGE:-quay.io/minio/warp:latest}"
BLOKCTL="${BLOKCTL:-$ROOT/target/release/blokctl}"
DURATION="${BENCH_DURATION:-8s}"
OUT="${BENCH_OUT:-/tmp/blok-objects-bench}"
DATA="${BENCH_DATA:-$OUT/data}/$WHICH"
PORT=19300
KEY=benchbench SECRET=benchbench-secret
export NO_PROXY='*' no_proxy='*'
mkdir -p "$OUT"

if [[ "$WHICH" == table ]]; then
  exec python3 - "$OUT" <<'PY'
import pathlib, re, sys
cases = [("put-10MiB", "MiB/s"), ("get-10MiB", "MiB/s"), ("put-4KiB", "obj/s"), ("get-4KiB", "obj/s")]
def read(target, case, unit):
    path = pathlib.Path(sys.argv[1], f"{target}-{case}.txt")
    if not path.exists():
        return None
    numbers = re.findall(rf"\* Average: .*?([\d.]+) {unit}", path.read_text())
    return float(numbers[-1]) if numbers else None
missed = []
print("| Case | MinIO | Garage | BLOK | BLOK / MinIO |\n|---|---|---|---|---|")
for case, unit in cases:
    m, g, b = (read(t, case, unit) for t in ("minio", "garage", "blok"))
    share = b / m if b and m else None
    if share is not None and share < 0.7:
        missed.append(case)
    cell = lambda v: "-" if v is None else f"{v:,.0f} {unit}"
    print(f"| {case} | {cell(m)} | {cell(g)} | {cell(b)} | {'-' if share is None else f'{share:.0%}'} |")
print("bar (70% of MinIO): " + ("missed in " + ", ".join(missed) if missed else "met"))
sys.exit(bool(missed))
PY
fi

NAME="objects-bench-$WHICH"
PID=""
cleanup() {
  [[ -n "$PID" ]] && kill "$PID" 2>/dev/null && wait "$PID" 2>/dev/null || true
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  docker run --rm -v "$(dirname "$DATA"):/d" --entrypoint /bin/sh "$MINIO" -c "rm -rf /d/$WHICH" >/dev/null 2>&1 || true
}
trap cleanup EXIT
cleanup
mkdir -p "$DATA"

case "$WHICH" in
  minio)
    docker run -d --name "$NAME" --network host -v "$DATA:/data" -e MINIO_ROOT_USER="$KEY" \
      -e MINIO_ROOT_PASSWORD="$SECRET" "$MINIO" server /data --address "127.0.0.1:$PORT" --console-address 127.0.0.1:19301 >/dev/null
    HEALTH=/minio/health/live ;;
  garage)
    mkdir -p "$DATA"/{meta,data}
    # The two fsync settings are off by default; the others sync.
    cat > "$DATA/garage.toml" <<TOML
metadata_dir = "/var/lib/garage/meta"
data_dir = "/var/lib/garage/data"
db_engine = "lmdb"
metadata_fsync = true
data_fsync = true
replication_factor = 1
rpc_bind_addr = "127.0.0.1:19302"
rpc_public_addr = "127.0.0.1:19302"
rpc_secret = "$(python3 -c 'print("ab" * 32)')"
[s3_api]
s3_region = "us-east-1"
api_bind_addr = "127.0.0.1:$PORT"
root_domain = ".s3.garage"
[admin]
api_bind_addr = "127.0.0.1:19303"
TOML
    docker run -d --name "$NAME" --network host -v "$DATA:/var/lib/garage" -v "$DATA/garage.toml:/etc/garage.toml" "$GARAGE" >/dev/null
    garage() { docker exec "$NAME" /garage "$@" 2>/dev/null; }
    for _ in $(seq 50); do garage status >/dev/null && break; sleep 0.2; done
    garage layout assign -z here -c 50G "$(garage node id -q | cut -d@ -f1)" >/dev/null
    garage layout apply --version 1 >/dev/null
    CREATED="$(garage key create bench)"
    KEY="$(grep -o 'GK[0-9a-f]*' <<<"$CREATED" | head -1)"
    SECRET="$(grep -oE '\b[0-9a-f]{64}\b' <<<"$CREATED" | head -1)"
    garage key allow --create-bucket "$KEY" >/dev/null
    HEALTH="" ;;
  blok)
    ADDED="$("$BLOKCTL" objects keys add --data "$DATA" --json)"
    KEY="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["accessKeyId"])' <<<"$ADDED")"
    SECRET="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["secretAccessKey"])' <<<"$ADDED")"
    BLOK_OBJECTS_DB="${BENCH_DB:-sqlite://$DATA/index.sqlite?mode=rwc}" \
      "$BLOKCTL" objects serve --data "$DATA" --listen "127.0.0.1:$PORT" 2>"$OUT/blok.log" &
    PID=$!
    HEALTH=/-/health ;;
  *) echo "unknown target $WHICH" >&2; exit 2 ;;
esac
for _ in $(seq 100); do curl -sS -o /dev/null "http://127.0.0.1:$PORT$HEALTH" 2>/dev/null && break; sleep 0.1; done

bench() { # <case> <op> <size> <concurrency> [more]
  docker run --rm --network host "$WARP" "$2" --host "127.0.0.1:$PORT" --access-key "$KEY" --secret-key "$SECRET" \
    --bucket "bench-$2-$4" --obj.size "$3" --concurrent "$4" --duration "$DURATION" --no-color "${@:5}" >"$OUT/$WHICH-$1.txt" 2>&1 \
    || { tail -5 "$OUT/$WHICH-$1.txt" >&2; exit 1; }
  echo "$WHICH $1: $(grep -oE 'Average: .*' "$OUT/$WHICH-$1.txt" | tail -1)"
}
bench put-10MiB put 10MiB 8
bench get-10MiB get 10MiB 8 --objects 60
bench put-4KiB put 4KiB 32
bench get-4KiB get 4KiB 32 --objects 2000
