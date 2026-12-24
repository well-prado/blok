// Writes the requests beside this file: what the official OpenTelemetry JavaScript exporters send
// for the same spans, logs and metrics, in JSON and in protobuf. Run it in a folder with
//   npm i @opentelemetry/exporter-{trace,logs,metrics}-otlp-{http,proto}@0.219.0
// as `node capture.mjs <where to write>`; with a URL in place of the folder it sends them there
// and prints what each exporter answered.
import { writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { join } from "node:path";

const require = createRequire(join(process.cwd(), "x.js"));
const load = (name) => require(`@opentelemetry/${name}`);
const to = process.argv[2];
const live = /^https?:/.test(to);

const resource = load("resources").resourceFromAttributes({
  "service.name": "tasks",
  "service.namespace": "shop",
  "service.instance.id": "i-1",
  "process.pid": 42,
});
const scope = { name: "trigger-dev", version: "4.9.10" };
const base = live ? BigInt(Date.now()) * 1_000_000n : 1_766_300_000_123_456_789n;
const time = (ns = 0n) => [Number((base + ns) / 1_000_000_000n), Number((base + ns) % 1_000_000_000n)];
const context = (spanId) => ({ traceId: "4bf92f3577b34da6a3ce929d0e0e4736", spanId, traceFlags: 1 });
const attributes = { "run.id": "run_1", attempt: 2, ratio: 0.5, cached: true, tags: ["a", "b"], negative: -3 };

const spans = [
  {
    name: "attempt", kind: 0, spanContext: () => context("00f067aa0ba902b7"),
    startTime: time(), endTime: time(500_000_000n), duration: [0, 500_000_000], ended: true,
    status: { code: 2, message: "boom" }, attributes, resource, instrumentationScope: scope,
    links: [{ context: context("00f067aa0ba902b9"), attributes: { why: "retry" } }],
    events: [{ name: "exception", time: time(1n), attributes: { "exception.message": "boom ção" } }],
    droppedAttributesCount: 0, droppedEventsCount: 0, droppedLinksCount: 0,
  },
  {
    name: "fetch", kind: 2, spanContext: () => context("00f067aa0ba902b8"),
    parentSpanContext: context("00f067aa0ba902b7"),
    startTime: time(), endTime: time(2n), duration: [0, 2], ended: true,
    status: { code: 0 }, attributes: {}, resource, instrumentationScope: scope, links: [], events: [],
    droppedAttributesCount: 0, droppedEventsCount: 0, droppedLinksCount: 0,
  },
];

const logs = [
  {
    hrTime: time(), hrTimeObserved: time(5n), severityNumber: 17, severityText: "ERROR",
    body: "card declined", spanContext: context("00f067aa0ba902b7"), attributes, resource,
    instrumentationScope: scope, droppedAttributesCount: 0,
  },
  {
    hrTime: time(1n), hrTimeObserved: time(5n), severityNumber: 9, body: { order: 7, items: ["x"] },
    attributes: {}, resource, instrumentationScope: scope, droppedAttributesCount: 0,
  },
];

const descriptor = (name, unit, type, valueType) =>
  ({ name, unit, type, valueType, description: `The ${name}.`, advice: {} });
const point = (value) => [{ startTime: time(), endTime: time(1_000_000_000n), attributes: { queue: "mail" }, value }];
const metrics = {
  resource,
  scopeMetrics: [{
    scope,
    metrics: [
      { descriptor: descriptor("runs.started", "{run}", "COUNTER", 0), aggregationTemporality: 1, dataPointType: 3, isMonotonic: true, dataPoints: point(12) },
      { descriptor: descriptor("memory.used", "By", "GAUGE", 1), aggregationTemporality: 1, dataPointType: 2, dataPoints: point(1.5) },
      { descriptor: descriptor("run.duration", "ms", "HISTOGRAM", 1), aggregationTemporality: 1, dataPointType: 0,
        dataPoints: point({ min: 1, max: 40, sum: 61, count: 4, buckets: { boundaries: [5, 10.5], counts: [1, 2, 1] } }) },
      { descriptor: descriptor("run.size", "By", "HISTOGRAM", 1), aggregationTemporality: 0, dataPointType: 1,
        dataPoints: point({ min: 1, max: 4, sum: 7, count: 3, scale: 1, zeroCount: 1, positive: { offset: -1, bucketCounts: [1, 1] }, negative: { offset: 0, bucketCounts: [] } }) },
    ],
  }],
};

const signals = [
  ["traces", "trace", "OTLPTraceExporter", spans],
  ["logs", "logs", "OTLPLogExporter", logs],
  ["metrics", "metrics", "OTLPMetricExporter", metrics],
];

const server = createServer((request, response) => {
  const chunks = [];
  request.on("data", (chunk) => chunks.push(chunk));
  request.on("end", () => {
    const type = request.headers["content-type"];
    const name = `${request.url.split("/").at(-1)}.${type === "application/json" ? "json" : "bin"}`;
    writeFileSync(join(to, name), Buffer.concat(chunks));
    response.writeHead(200, { "content-type": type }).end();
  });
});
if (!live) await new Promise((done) => server.listen(0, "127.0.0.1", done));
const url = live ? to : `http://127.0.0.1:${server.address().port}`;
const headers = process.env.OTLP_TOKEN ? { authorization: `Bearer ${process.env.OTLP_TOKEN}` } : {};
for (const encoding of ["http", "proto"]) {
  for (const [path, name, exporter, items] of signals) {
    const { [exporter]: Exporter } = load(`exporter-${name}-otlp-${encoding}`);
    const compression = process.env.OTLP_COMPRESSION ?? "none";
    const out = new Exporter({ url: `${url}/v1/${path}`, headers, compression });
    const result = await new Promise((done) => out.export(items, done));
    console.log(encoding, path, result.code === 0 ? "ok" : `failed: ${result.error}`);
    await out.shutdown();
  }
}
server.close();
