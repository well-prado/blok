// Closed-loop HTTP load: `concurrency` clients each send one request after the other for
// `seconds`, and the run prints one JSON line with throughput, latency percentiles and the count
// of each answer (status plus error code). Run with bun or node:
//
//   bun bench/hardening/load.mjs --url http://127.0.0.1:3000/notes --method POST \
//     --body '{"id":"{{id}}","body":"x","at":{{now}}}' --concurrency 32 --seconds 10
//
// `{{id}}` is a fresh id per request, `{{now}}` the time in ms. `--urls a,b` spreads the clients
// over several replicas. `--label` names the line.
const args = Object.fromEntries(
  process.argv.slice(2).reduce((pairs, arg, i, all) => {
    if (arg.startsWith("--")) pairs.push([arg.slice(2), all[i + 1]]);
    return pairs;
  }, []),
);
const urls = (args.urls ?? args.url).split(",");
const method = args.method ?? "GET";
const concurrency = Number(args.concurrency ?? 16);
const seconds = Number(args.seconds ?? 10);
const timeoutMs = Number(args.timeout ?? 60_000);
const template = args.body;
const prefix = args.prefix ?? `r${Date.now().toString(36)}`;

const latencies = [];
const answers = {};
let seq = 0;

async function shot(client) {
  const id = `${prefix}-${client}-${seq++}`;
  const url = urls[(client + seq) % urls.length];
  const body = template?.replaceAll("{{id}}", id).replaceAll("{{now}}", String(Date.now()));
  const started = performance.now();
  let key;
  try {
    const res = await fetch(url, {
      method,
      body,
      headers: body ? { "content-type": "application/json" } : {},
      signal: AbortSignal.timeout(timeoutMs),
    });
    const text = await res.text();
    let code = "";
    if (res.status >= 400 || res.status === 202) {
      try {
        const json = JSON.parse(text);
        code = json?.error?.code ?? json?.code ?? json?.status ?? "";
      } catch {}
    }
    key = `${res.status}${code ? ` ${code}` : ""}`;
  } catch (err) {
    key = `0 ${err.name}`;
  }
  latencies.push(performance.now() - started);
  answers[key] = (answers[key] ?? 0) + 1;
}

const deadline = performance.now() + seconds * 1000;
const t0 = performance.now();
await Promise.all(
  Array.from({ length: concurrency }, async (_, client) => {
    while (performance.now() < deadline) await shot(client);
  }),
);
const elapsed = (performance.now() - t0) / 1000;
latencies.sort((a, b) => a - b);
const pct = (p) => latencies[Math.max(0, Math.ceil((p / 100) * latencies.length) - 1)] ?? 0;
const round = (n) => Math.round(n * 10) / 10;
console.log(
  JSON.stringify({
    label: args.label ?? "",
    concurrency,
    requests: latencies.length,
    rps: round(latencies.length / elapsed),
    p50: round(pct(50)),
    p90: round(pct(90)),
    p99: round(pct(99)),
    max: round(latencies.at(-1) ?? 0),
    answers,
  }),
);
