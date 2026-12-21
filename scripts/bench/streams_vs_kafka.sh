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

cleanup() {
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
  for _ in $(seq 1 60); do
    if "$KAFKA_HOME/bin/kafka-topics.sh" --bootstrap-server 127.0.0.1:$PORT --list >/dev/null 2>&1; then return 0; fi
    sleep 1
  done
  echo "Kafka did not start:"; tail -20 "$WORK/kafka.log"; return 1
}

kafka_round() {
  local topic=$1; shift
  "$KAFKA_HOME/bin/kafka-topics.sh" --bootstrap-server 127.0.0.1:$PORT --create --topic "$topic" \
    --partitions 1 --replication-factor 1 "$@" >/dev/null
  echo "== Kafka produce, topic $topic $* (acks=1)"
  "$KAFKA_HOME/bin/kafka-producer-perf-test.sh" --topic "$topic" --num-records "$RECORDS" \
    --record-size "$PAYLOAD" --throughput -1 \
    --producer-props bootstrap.servers=127.0.0.1:$PORT acks=1 linger.ms=5 batch.size=131072 | tail -1
  echo "== Kafka consume, topic $topic"
  "$KAFKA_HOME/bin/kafka-consumer-perf-test.sh" --bootstrap-server 127.0.0.1:$PORT --topic "$topic" \
    --messages "$RECORDS" --timeout 60000 2>&1 | grep -v "Picked up" | tail -2
}

blok
if [ -z "${KAFKA_HOME:-}" ] || ! command -v java >/dev/null; then
  echo "== Kafka: not measured here (set KAFKA_HOME to a Kafka release and install java)"
  exit 0
fi
kafka_start
kafka_round bench-nofsync
kafka_round bench-fsync --config flush.messages=1
