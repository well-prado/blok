#!/usr/bin/env bash
# CLOUD-9: the streams' file-segment tier against Kafka on one machine (docs/benchmarks/streams.md).
#
# Kafka: one KRaft broker (controller and broker in one process) from a release tarball at
# $KAFKA_HOME, one topic with one partition, kafka-producer-perf-test (acks=1) and
# kafka-consumer-perf-test, at two durabilities: the broker's default (no fsync; the page cache and
# replicas carry durability) and flush.messages=1 (an fsync after every append the broker makes).
# BLOK: crates/blok-store-sql/examples/stream_bench.rs with BENCH_FSYNC=never and =always.
#
#   KAFKA_HOME=/path/to/kafka_2.13-3.9.1 scripts/bench/streams_vs_kafka.sh
#
# With docker it measures Redpanda too (REDPANDA_IMAGE, one node, driven by the same Kafka tools):
# acks=1 (no fsync before the answer) and acks=all (Redpanda fsyncs before it answers).
# BENCH_DSN=postgres://... runs BLOK's database half on Postgres instead of SQLite.
#
# Knobs: BENCH_RECORDS (1000000), BENCH_PAYLOAD (100 bytes), BENCH_BATCH (1000).
# Without KAFKA_HOME (or without java) it measures BLOK alone and says Kafka was not measured.
set -euo pipefail

RECORDS=${BENCH_RECORDS:-1000000}
PAYLOAD=${BENCH_PAYLOAD:-100}
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
WORK=$(mktemp -d "${TMPDIR:-/tmp}/streams-vs-kafka.XXXXXX")
PORT=${KAFKA_PORT:-19092}
CONTROLLER=${KAFKA_CONTROLLER_PORT:-19093}
KAFKA_PID=""
REDPANDA_IMAGE=${REDPANDA_IMAGE:-redpandadata/redpanda:v25.1.1}
REDPANDA_PORT=${REDPANDA_PORT:-19192}
REDPANDA_NAME="blok-bench-redpanda-$$"

cleanup() {
  if command -v docker >/dev/null; then docker rm -f "$REDPANDA_NAME" >/dev/null 2>&1 || true; fi
  if [ -n "$KAFKA_PID" ]; then kill "$KAFKA_PID" 2>/dev/null || true; wait "$KAFKA_PID" 2>/dev/null || true; fi
  rm -rf "$WORK"
}
trap cleanup EXIT

blok() {
  echo "== BLOK file-segment tier (records=$RECORDS payload=$PAYLOAD)"
  (cd "$ROOT" && cargo build --release --offline -q -p blok-store-sql --example stream_bench)
  local bin="${CARGO_TARGET_DIR:-$ROOT/target}/release/examples/stream_bench"
  for fsync in never always; do
    BENCH_DIR="$WORK/blok-$fsync" BENCH_FSYNC=$fsync BENCH_RECORDS=$RECORDS BENCH_PAYLOAD=$PAYLOAD "$bin"
  done
}

kafka_start() {
  local cfg="$WORK/server.properties"
  cat > "$cfg" <<CFG
process.roles=broker,controller
node.id=1
controller.quorum.voters=1@127.0.0.1:$CONTROLLER
listeners=PLAINTEXT://127.0.0.1:$PORT,CONTROLLER://127.0.0.1:$CONTROLLER
advertised.listeners=PLAINTEXT://127.0.0.1:$PORT
controller.listener.names=CONTROLLER
listener.security.protocol.map=PLAINTEXT:PLAINTEXT,CONTROLLER:PLAINTEXT
log.dirs=$WORK/kafka-logs
num.partitions=1
offsets.topic.replication.factor=1
transaction.state.log.replication.factor=1
transaction.state.log.min.isr=1
group.initial.rebalance.delay.ms=0
CFG
  "$KAFKA_HOME/bin/kafka-storage.sh" format -t "$("$KAFKA_HOME/bin/kafka-storage.sh" random-uuid)" -c "$cfg" >/dev/null
  "$KAFKA_HOME/bin/kafka-server-start.sh" "$cfg" >"$WORK/kafka.log" 2>&1 &
  KAFKA_PID=$!
  wait_for "$PORT" || { echo "Kafka did not start:"; tail -20 "$WORK/kafka.log"; return 1; }
}

redpanda_start() {
  docker run -d --name "$REDPANDA_NAME" --network host "$REDPANDA_IMAGE" redpanda start \
    --smp "${REDPANDA_SMP:-2}" --memory 2G --reserve-memory 0M --overprovisioned --node-id 0 --check=false \
    --kafka-addr "127.0.0.1:$REDPANDA_PORT" --advertise-kafka-addr "127.0.0.1:$REDPANDA_PORT" \
    --rpc-addr 127.0.0.1:19145 --set redpanda.admin.address=127.0.0.1 --set redpanda.admin.port=19644 \
    >/dev/null
  wait_for "$REDPANDA_PORT" || { echo "Redpanda did not start:"; docker logs --tail 20 "$REDPANDA_NAME"; return 1; }
}

wait_for() {
  for _ in $(seq 1 60); do
    if "$KAFKA_HOME/bin/kafka-topics.sh" --bootstrap-server "127.0.0.1:$1" --list >/dev/null 2>&1; then return 0; fi
    sleep 1
  done
  return 1
}

# produce_consume <name> <port> <acks> <topic> [topic options]
produce_consume() {
  local name=$1 port=$2 acks=$3 topic=$4; shift 4
  "$KAFKA_HOME/bin/kafka-topics.sh" --bootstrap-server "127.0.0.1:$port" --create --topic "$topic" \
    --partitions 1 --replication-factor 1 "$@" >/dev/null
  echo "== $name produce, topic $topic $* (acks=$acks)"
  "$KAFKA_HOME/bin/kafka-producer-perf-test.sh" --topic "$topic" --num-records "$RECORDS" \
    --record-size "$PAYLOAD" --throughput -1 \
    --producer-props "bootstrap.servers=127.0.0.1:$port" "acks=$acks" linger.ms=5 batch.size=131072 | tail -1
  echo "== $name consume, topic $topic"
  "$KAFKA_HOME/bin/kafka-consumer-perf-test.sh" --bootstrap-server "127.0.0.1:$port" --topic "$topic" \
    --messages "$RECORDS" --timeout 60000 2>&1 | grep -v "Picked up" | tail -2
}

blok
if [ -z "${KAFKA_HOME:-}" ] || ! command -v java >/dev/null; then
  echo "== Kafka: not measured here (set KAFKA_HOME to a Kafka release and install java)"
  exit 0
fi
kafka_start
produce_consume Kafka "$PORT" 1 bench-nofsync
produce_consume Kafka "$PORT" 1 bench-fsync --config flush.messages=1
kill "$KAFKA_PID"; wait "$KAFKA_PID" 2>/dev/null || true; KAFKA_PID=""
if ! docker info >/dev/null 2>&1; then
  echo "== Redpanda: not measured here (docker is not running)"
  exit 0
fi
redpanda_start
produce_consume Redpanda "$REDPANDA_PORT" 1 bench-nofsync
produce_consume Redpanda "$REDPANDA_PORT" all bench-fsync
