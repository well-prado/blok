#!/usr/bin/env node
// Two `blokctl serve --workers` replicas on one Postgres under a steady load for hours (BLOK-57): reads,
// durable checkouts (one in twenty declined, so undone), queued jobs in Node.js and Python, a cron.
// Every minute it writes memory, connections, latency and errors to a CSV; at the end it fails unless
// they stayed flat and every order ended once.
//
//   DATABASE_URL=postgres://user:password@127.0.0.1:5432/soak BLOKCTL=blokctl node scripts/soak/soak.mjs
//
// HOURS (24), RATE requests a second (40), OUT the folder for the CSV and logs (./soak-out).
// Needs Node.js 24, Python 3, psql and an empty database.
import { execFileSync, spawn } from "node:child_process";
import { createServer } from "node:http";
import { appendFileSync, mkdirSync, openSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const app = join(dirname(fileURLToPath(import.meta.url)), "app");
const out = resolve(process.env.OUT ?? "soak-out");
const hours = Number(process.env.HOURS ?? 24);
const rate = Number(process.env.RATE ?? 40);
const database = process.env.DATABASE_URL;
const blokctl = process.env.BLOKCTL ?? "blokctl";
const ports = [8101, 8102];
const sampleMs = Math.min(60_000, (hours * 3_600_000) / 60);
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const sql = (text) => execFileSync("psql", [database, "-Atc", text], { encoding: "utf8" }).trim();
mkdirSync(out, { recursive: true });

// A second start on the same database counts the first one's rows as its own: it repeats order ids,
// and its cron runs and memory baseline are wrong.
if (sql("SELECT count(*) FROM pg_tables WHERE schemaname = 'public'") !== "0") throw new Error("the database is not empty: give the soak a new one");

// The payment provider: 5 ms an answer, one charge per key, 402 for an amount of 13.
const psp = createServer((req, res) => {
  let raw = "";
  req.on("data", (c) => (raw += c)).on("end", () => setTimeout(() => {
    const declined = JSON.parse(raw).amount === 13;
    const body = declined ? { error: "card_declined" } : { chargeId: `ch_${req.headers["idempotency-key"]}` };
    res.writeHead(declined ? 402 : 200, { "content-type": "application/json" }).end(JSON.stringify(body));
  }, 5));
}).listen(9000, "127.0.0.1");

const dead = [];
const replicas = ports.map((port, i) => {
  const log = openSync(join(out, `replica-${i + 1}.log`), "w");
  const child = spawn(blokctl, ["serve", "--port", String(port), "--workers"], {
    cwd: app,
    stdio: ["ignore", log, log],
    env: { ...process.env, DATABASE_URL: database, BLOK_HTTP_ALLOW_PRIVATE: "1", BLOK_JWT_SECRET: crypto.randomUUID() },
  });
  child.on("exit", (code) => dead.push(`replica ${i + 1} exited with ${code}`));
  return child;
});

/** MiB of a replica: the host and the workers under it. */
function memory(root) {
  const rows = execFileSync("ps", ["-eo", "pid=,ppid=,rss="], { encoding: "utf8" }).trim().split("\n").map((l) => l.trim().split(/\s+/).map(Number));
  const tree = new Set([root]);
  for (let grown = true; grown;) {
    grown = false;
    for (const [pid, ppid] of rows) if (tree.has(ppid) && !tree.has(pid)) grown = !!tree.add(pid);
  }
  const mib = (keep) => Math.round(rows.filter(([pid]) => keep(pid)).reduce((sum, r) => sum + r[2], 0) / 102.4) / 10;
  return { host: mib((pid) => pid === root), all: mib((pid) => tree.has(pid)) };
}

const errors = {};
let took = [];
let sent = 0;
let orders = 0;
let declined = 0;
async function request() {
  const n = sent++;
  const base = `http://127.0.0.1:${ports[n % 2]}`;
  const at = performance.now();
  let want;
  let status;
  try {
    let answer;
    if (n % 5 < 3 && orders > 100) {
      want = 200;
      // An order from a while ago, so it is committed; the other replica may have made it.
      answer = await fetch(`${base}/orders/o${Math.floor(Math.random() * (orders - 100))}`);
    } else {
      const id = orders++;
      const refused = id % 20 === 19;
      if (refused) declined++;
      want = refused ? 402 : 202;
      answer = await fetch(`${base}/checkout`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ id: `o${id}`, amount: refused ? 13 : 1990 }) });
    }
    await answer.arrayBuffer();
    status = answer.status;
  } catch (error) {
    status = error.cause?.code ?? error.message;
  }
  took.push(performance.now() - at);
  if (status !== want) errors[`${want} got ${status}`] = (errors[`${want} got ${status}`] ?? 0) + 1;
}

const samples = [];
const columns = ["minute", "host1", "all1", "host2", "all2", "connections", "p50", "p99", "requests", "errors", "queued", "databaseMiB"];
const csv = join(out, "samples.csv");
writeFileSync(csv, `${columns.join(",")}\n`);
function sample(started) {
  const sorted = took.sort((a, b) => a - b);
  took = [];
  const q = (p) => Math.round((sorted[Math.floor(sorted.length * p)] ?? 0) * 10) / 10;
  const [one, two] = replicas.map((r) => memory(r.pid));
  const [connections, databaseMiB, receipts] = sql(`SELECT (SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()),
    pg_database_size(current_database()) / 1048576, (SELECT count(*) FROM receipts)`).split("|").map(Number);
  const row = {
    minute: Math.round((Date.now() - started) / 6000) / 10, host1: one.host, all1: one.all, host2: two.host, all2: two.all, connections,
    p50: q(0.5), p99: q(0.99), requests: sorted.length, errors: Object.values(errors).reduce((a, b) => a + b, 0),
    queued: orders - declined - receipts, databaseMiB,
  };
  samples.push(row);
  appendFileSync(csv, `${columns.map((c) => row[c]).join(",")}\n`);
}

for (const port of ports) {
  for (let tries = 0; ; tries++) {
    if (dead.length || tries > 120) throw new Error(`the app did not start: ${dead.join()} (see ${out})`);
    if (await fetch(`http://127.0.0.1:${port}/ready`).then((r) => r.ok, () => false)) break;
    await sleep(500);
  }
}
const started = Date.now();
const end = started + hours * 3_600_000;
let next = started + sampleMs;
for (let n = 0; Date.now() < end && !dead.length; n++) {
  const wait = started + (n * 1000) / rate - Date.now();
  if (wait > 0) await sleep(wait);
  void request();
  if (Date.now() >= next) { sample(started); next += sampleMs; }
}

const problems = [...dead];
let state;
for (let i = 0; i < 60; i++) {
  state = JSON.parse(sql(`SELECT json_build_object('paid', count(*) FILTER (WHERE status = 'paid'), 'released', count(*) FILTER (WHERE status = 'released'),
    'open', count(*) FILTER (WHERE status = 'reserved'), 'receipts', (SELECT count(*) FROM receipts), 'ticks', (SELECT count(*) FROM ticks)) FROM orders`));
  if (state.open === 0 && state.receipts === state.paid && state.paid + state.released === orders) break;
  await sleep(1000);
}
if (state.paid !== orders - declined || state.released !== declined || state.receipts !== state.paid) problems.push(`sent ${orders} orders (${declined} declined), ended with ${JSON.stringify(state)}`);
if (Math.abs(state.ticks - hours * 60) > 2) problems.push(`${state.ticks} cron runs in ${hours * 60} minutes`);
if (Object.keys(errors).length) problems.push(`unexpected answers: ${JSON.stringify(errors)}`);

// Flat: the last tenth against the second one (the first is warm-up).
const tenth = Math.max(1, Math.floor(samples.length / 10));
// MiB an hour from the middle of the run on, by least squares: `flat` alone cannot tell a plateau
// reached late from a slow leak.
const slope = (column) => {
  const rows = samples.slice(Math.floor(samples.length / 2));
  const [x, y] = ["minute", column].map((c) => rows.reduce((sum, r) => sum + r[c], 0) / rows.length);
  const over = rows.reduce((sum, r) => sum + (r.minute - x) ** 2, 0);
  return over ? (60 * rows.reduce((sum, r) => sum + (r.minute - x) * (r[column] - y), 0)) / over : 0;
};
const mean = (rows, column) => rows.reduce((sum, r) => sum + r[column], 0) / rows.length;
const report = { hours, rate, requests: sent, orders: state, errors };
for (const [column, limit, slack] of [["host1", 1.1, 5], ["all1", 1.1, 10], ["host2", 1.1, 5], ["all2", 1.1, 10], ["connections", 1.1, 1], ["p50", 1.5, 1], ["p99", 1.5, 5]]) {
  const before = mean(samples.slice(tenth, 2 * tenth), column);
  const after = mean(samples.slice(-tenth), column);
  report[column] = { early: Math.round(before * 10) / 10, late: Math.round(after * 10) / 10, max: Math.max(...samples.map((s) => s[column])), perHour: Math.round(slope(column) * 1000) / 1000 };
  if (after > before * limit + slack) problems.push(`${column} grew from ${before.toFixed(1)} to ${after.toFixed(1)}`);
}
report.problems = problems;
writeFileSync(join(out, "report.json"), `${JSON.stringify(report, null, 2)}\n`);
console.log(JSON.stringify(report, null, 2));
for (const r of replicas) r.kill("SIGTERM");
psp.close();
await sleep(3000);
process.exit(problems.length ? 1 : 0);
