#!/usr/bin/env python3
"""CLOUD-5: the RabbitMQ half of docs/benchmarks/queues.md.

Durable publish-to-ack throughput and end-to-end latency on a quorum queue: producers publish
persistent messages with publisher confirms (one confirm per message, like one committed
transaction per message on the BLOK side), consumers ack each message by hand. Producers and
consumers are separate processes so the Python client is not the bottleneck.

    pip install pika
    BENCH_AMQP=amqp://guest:guest@127.0.0.1:5672/ python3 scripts/bench/rabbitmq_queue_bench.py

Knobs: BENCH_MESSAGES (20000), BENCH_PRODUCERS (8), BENCH_CONSUMERS (8), BENCH_PAYLOAD (256),
BENCH_PREFETCH (1, as a BLOK consumer claims one message at a time). Prints one JSON line.
"""
import json
import multiprocessing as mp
import os
import time

import pika

URL = os.environ.get("BENCH_AMQP", "amqp://guest:guest@127.0.0.1:5672/")
MESSAGES = int(os.environ.get("BENCH_MESSAGES", "20000"))
PRODUCERS = int(os.environ.get("BENCH_PRODUCERS", "8"))
CONSUMERS = int(os.environ.get("BENCH_CONSUMERS", "8"))
PAYLOAD = "x" * int(os.environ.get("BENCH_PAYLOAD", "256"))
PREFETCH = int(os.environ.get("BENCH_PREFETCH", "1"))
# 0 floods (closed loop); N paces the producers to N messages per second in total (open loop).
RATE = int(os.environ.get("BENCH_RATE", "0"))


def channel():
    conn = pika.BlockingConnection(pika.URLParameters(URL))
    return conn, conn.channel()


def produce(queue, start, count, t0):
    conn, ch = channel()
    ch.confirm_delivery()
    props = pika.BasicProperties(delivery_mode=2)
    for i in range(start, start + count):
        if RATE > 0:
            wait = t0 + (i - start) * PRODUCERS / RATE - time.time()
            if wait > 0:
                time.sleep(wait)
        body = json.dumps({"i": i, "body": PAYLOAD, "sent": time.time()})
        ch.basic_publish("", queue, body, properties=props, mandatory=True)
    conn.close()


def consume(queue, share, out):
    conn, ch = channel()
    ch.basic_qos(prefetch_count=PREFETCH)
    latencies = []
    for method, _props, body in ch.consume(queue, inactivity_timeout=30):
        if method is None:
            break
        sent = json.loads(body)["sent"]
        ch.basic_ack(method.delivery_tag)
        latencies.append(time.time() - sent)
        if len(latencies) >= share:
            break
    ch.cancel()
    conn.close()
    out.put(latencies)


def main():
    queue = f"bench-{int(time.time() * 1000)}"
    conn, ch = channel()
    ch.queue_declare(queue, durable=True, arguments={"x-queue-type": "quorum"})
    conn.close()
    shares = [MESSAGES // CONSUMERS + (1 if c < MESSAGES % CONSUMERS else 0) for c in range(CONSUMERS)]
    out = mp.Queue()
    started = time.time()
    consumers = [mp.Process(target=consume, args=(queue, s, out)) for s in shares]
    per = [MESSAGES // PRODUCERS + (1 if p < MESSAGES % PRODUCERS else 0) for p in range(PRODUCERS)]
    starts = [sum(per[:p]) for p in range(PRODUCERS)]
    producers = [mp.Process(target=produce, args=(queue, starts[p], per[p], started)) for p in range(PRODUCERS)]
    for p in consumers + producers:
        p.start()
    latencies = []
    for _ in consumers:
        latencies.extend(out.get())
    elapsed = time.time() - started
    for p in consumers + producers:
        p.join()
    latencies.sort()

    def pct(p):
        return latencies[int((len(latencies) - 1) * p)] * 1000

    print(json.dumps({
        "system": "rabbitmq-quorum-queue",
        "messages": len(latencies),
        "producers": PRODUCERS,
        "consumers": CONSUMERS,
        "rate_per_s": RATE,
        "prefetch": PREFETCH,
        "seconds": elapsed,
        "throughput_per_s": len(latencies) / elapsed,
        "latency_ms": {"p50": pct(0.5), "p99": pct(0.99), "max": pct(1.0)},
    }))


if __name__ == "__main__":
    main()
