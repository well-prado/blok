// The durable half: accept `count` checkouts (at `rate` a second, or 50 at a time), wait until every order is
// settled, and print throughput and the time from request to settlement.
//   node durable.mjs <burst|steady> <count> [rate]
import { execFileSync } from "node:child_process";
const [mode, countArg, rateArg] = process.argv.slice(2);
const count = Number(countArg);
const tag = `${mode}-${Date.now()}`;
const sql = (text) => execFileSync("docker", ["compose", "exec", "-T", "db", "psql", "-U", "app", "-Atc", text], { encoding: "utf8" }).trim();
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
let refused = 0;
async function checkout(n) {
  const body = JSON.stringify({ id: `${tag}-${n}`, customer: "bench", amount: 1000, requestedAt: Date.now() });
  try {
    const answer = await fetch("http://127.0.0.1:8080/checkout", { method: "POST", headers: { "content-type": "application/json" }, body });
    await answer.arrayBuffer();
    if (answer.status !== 202) refused++;
  } catch { refused++; }
}
const started = Date.now();
if (mode === "burst") {
  let next = 0;
  await Promise.all(Array.from({ length: 50 }, async () => { while (next < count) await checkout(next++); }));
} else {
  const sent = [];
  for (let n = 0; n < count; n++) {
    await sleep(started + (n * 1000) / Number(rateArg) - Date.now());
    sent.push(checkout(n));
  }
  await Promise.all(sent);
}
const accepted = Date.now() - started;
let left = count;
for (const until = Date.now() + 240_000; Date.now() < until; await sleep(500)) {
  left = count - Number(sql(`SELECT count(*) FROM orders WHERE id LIKE '${tag}-%' AND status = 'paid'`));
  if (left <= 0) break;
}
const row = sql(`SELECT json_build_object(
  'settledPerSecond', round(count(*) * 1000.0 / (max(settled_at_ms) - min(requested_at_ms)), 1),
  'p50', percentile_cont(0.5) WITHIN GROUP (ORDER BY settled_at_ms - requested_at_ms),
  'p95', percentile_cont(0.95) WITHIN GROUP (ORDER BY settled_at_ms - requested_at_ms),
  'p99', percentile_cont(0.99) WITHIN GROUP (ORDER BY settled_at_ms - requested_at_ms))
  FROM orders WHERE id LIKE '${tag}-%' AND status = 'paid'`);
console.log(JSON.stringify({ mode, count, refused, unsettled: left, acceptedPerSecond: Math.round((count * 1000) / accepted), ...JSON.parse(row) }));
