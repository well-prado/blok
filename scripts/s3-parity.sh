#!/usr/bin/env bash
# The S3 subset of `blokctl objects` against MinIO and against BLOK (CLOUD-18, ADR 0021 gate 1):
# the same cases (crates/blok-cli/tests/objects_s3.rs), then the clients apps use as they come
# (boto3, @blok/storage, Bun's S3 client), on both servers. Green on both or it fails.
#
#   scripts/s3-parity.sh            # needs docker, python3 with boto3, bun
#   BLOKCTL=/path/to/blokctl scripts/s3-parity.sh
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# MinIO's community fork: minio/minio is no longer published.
IMAGE="${MINIO_IMAGE:-docker.io/pgsty/silo:RELEASE.2026-09-16T00-00-00Z}"
BLOKCTL="${BLOKCTL:-$ROOT/target/debug/blokctl}"
export NO_PROXY='*' no_proxy='*'
WORK="$(mktemp -d)"
NAME="s3-parity-$$"
PID=""
cleanup() {
  [[ -n "$PID" ]] && kill "$PID" 2>/dev/null || true
  docker rm -f "$NAME" >/dev/null 2>&1 || true
  rm -rf "$WORK"
}
trap cleanup EXIT

wait_for() { for _ in $(seq 100); do curl -fsS -o /dev/null "$1" 2>/dev/null && return; sleep 0.2; done; echo "$1 does not answer" >&2; exit 1; }

suite() {
  echo "==> $1 at $S3_ENDPOINT"
  BLOK_S3_PARITY_ENDPOINT="$S3_ENDPOINT" BLOK_S3_PARITY_ACCESS_KEY="$S3_ACCESS_KEY" BLOK_S3_PARITY_SECRET_KEY="$S3_SECRET_KEY" \
    cargo test -q -p blok-cli --test objects_s3 the_subset_on_another_server
  python3 "$ROOT/scripts/s3/clients.py"
  # The bucket for the nodes, which make none.
  python3 -c 'import boto3,os
boto3.client("s3", endpoint_url=os.environ["S3_ENDPOINT"], aws_access_key_id=os.environ["S3_ACCESS_KEY"], aws_secret_access_key=os.environ["S3_SECRET_KEY"], region_name="us-east-1").create_bucket(Bucket="storage-block")'
  bun "$ROOT/scripts/s3/storage-block.mjs"
}

[[ -x "$BLOKCTL" ]] || cargo build -q -p blok-cli

export S3_ACCESS_KEY=paritytest S3_SECRET_KEY=paritytest-secret
docker run -d --rm --name "$NAME" -p 127.0.0.1::9000 -e MINIO_ROOT_USER="$S3_ACCESS_KEY" \
  -e MINIO_ROOT_PASSWORD="$S3_SECRET_KEY" "$IMAGE" server /data >/dev/null
S3_ENDPOINT="http://$(docker port "$NAME" 9000 | head -1)"
export S3_ENDPOINT
wait_for "$S3_ENDPOINT/minio/health/live"
suite MinIO

KEY="$("$BLOKCTL" objects keys add --data "$WORK" --json)"
S3_ACCESS_KEY="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["accessKeyId"])' <<<"$KEY")"
S3_SECRET_KEY="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["secretAccessKey"])' <<<"$KEY")"
S3_ENDPOINT="http://127.0.0.1:${PORT:-19091}"
"$BLOKCTL" objects serve --data "$WORK" --listen "${S3_ENDPOINT#http://}" \
  --replica "a=$WORK/a" --replica "b=$WORK/b" --replica "c=$WORK/c" 2>"$WORK/log" &
PID=$!
wait_for "$S3_ENDPOINT/-/health"
suite BLOK
echo "parity: green on both"
