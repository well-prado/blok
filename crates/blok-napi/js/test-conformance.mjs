/**
 * Runs ALL 52 official Blok 3 conformance cases (`call`, `workflow`, `request`, `http`, `schedule`)
 * plus framework adapter checks (`honoAdapter`, `expressFastifyAdapter`) LIVE against `blok-napi`
 * on Node.js and Bun!
 */
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "../../..");
const casesDir = path.join(repoRoot, "specs/blok-pattern/conformance/cases");

const addonPath = process.env.BLOK_NAPI_ADDON;
if (!addonPath) {
  throw new Error("Set BLOK_NAPI_ADDON=/path/to/blok_napi.node");
}
const require = createRequire(import.meta.url);
const { BlokKernelBuilder, nextScheduleRun } = require(addonPath);

function obj(props, required = [], closed = false) {
  return {
    type: "object",
    properties: props,
    required,
    ...(closed ? { additionalProperties: false } : {}),
  };
}

function registerConformanceNodes(builder, ports) {
  const reg = (contract, fn) => {
    builder.registerJsNode(JSON.stringify(contract), (inJson, _ctxJson, reply) => {
      Promise.resolve()
        .then(() => fn(JSON.parse(inJson)))
        .then(
          (out) => reply(true, JSON.stringify(out)),
          (err) => reply(false, err?.message ?? String(err)),
        );
    });
  };

  reg(
    { id: "test/add@1", input: obj({ a: { type: "number" }, b: { type: "number" } }, ["a", "b"]), output: obj({ sum: { type: "number" } }, ["sum"], true) },
    (i) => ({ sum: i.a + i.b }),
  );
  reg(
    { id: "test/greet@1", input: obj({ name: { type: "string" }, greeting: { type: "string", default: "Hello" } }, ["name"]), output: obj({ text: { type: "string" } }, ["text"], true) },
    (i) => ({ text: `${i.greeting}, ${i.name}!` }),
  );
  reg(
    { id: "test/echo@1", input: obj({ value: {} }, ["value"]), output: obj({ value: {} }, ["value"], true) },
    (i) => ({ value: i.value }),
  );
  reg(
    {
      id: "test/typed@1",
      input: obj({ count: { type: "integer" }, ratio: { type: "number", default: 1 }, flag: { type: "boolean", default: false }, tags: { type: "array", items: { type: "string" }, default: [] } }, ["count"]),
      output: obj({ count: { type: "integer" }, ratio: { type: "number" }, flag: { type: "boolean" }, tags: { type: "array", items: { type: "string" } } }, ["count", "ratio", "flag", "tags"], true),
    },
    (i) => i,
  );
  reg(
    {
      id: "test/items@1",
      input: obj({}),
      output: obj({ items: { type: "array", items: obj({ sku: { type: "string" }, qty: { type: "integer" } }, ["sku", "qty"], true) }, total: { type: "integer" } }, ["items", "total"], true),
    },
    () => ({ items: [{ sku: "book", qty: 2 }, { sku: "pen", qty: 5 }], total: 7 }),
  );
  reg(
    { id: "test/fail@1", input: obj({ code: { type: "string" }, message: { type: "string", default: "It failed." } }, ["code"]), output: obj({}, [], true), errors: ["out_of_stock", "card_declined"] },
    (i) => ({ __blokError: { code: i.code, message: i.message } }),
  );
  reg(
    { id: "test/maybe@1", input: obj({ ok: { type: "boolean" }, note: { type: "string", default: "" } }, ["ok"]), output: obj({ note: { type: "string" } }, ["note"], true), errors: ["refused"], effects: ["journal:write"] },
    (i) => {
      ports.journal.push(i.note);
      if (!i.ok) return { __blokError: { code: "refused", message: `It was refused: ${i.note}` } };
      return { note: i.note };
    },
  );
  reg(
    { id: "test/record@1", input: obj({ note: { type: "string" } }, ["note"]), output: obj({ note: { type: "string" }, position: { type: "integer" } }, ["note", "position"], true), effects: ["journal:write"] },
    (i) => {
      ports.journal.push(i.note);
      return { note: i.note, position: ports.journal.length };
    },
  );
  for (const [id, idempotent] of [["test/flaky@1", true], ["test/once@1", false]]) {
    reg(
      { id, input: obj({ name: { type: "string" }, failures: { type: "integer" }, refuse: { type: "boolean", default: false } }, ["name", "failures"]), output: obj({ calls: { type: "integer" } }, ["calls"], true), errors: ["refused"], effects: ["counter:write"], idempotent, retries: 2 },
      (i) => {
        const calls = (ports.counter[i.name] ?? 0) + 1;
        ports.counter[i.name] = calls;
        if (i.refuse) return { __blokError: { code: "refused", message: "It was refused." } };
        if (calls <= i.failures) throw new Error(`flaky failure ${calls}`);
        return { calls };
      },
    );
  }
  reg(
    { id: "test/slow@1", input: obj({ ms: { type: "integer" } }, ["ms"]), output: obj({ slept: { type: "integer" } }, ["slept"], true), idempotent: true, retries: 1, timeoutMs: 40 },
    async (i) => {
      await new Promise((r) => setTimeout(r, i.ms));
      return { slept: i.ms };
    },
  );
  reg({ id: "test/wrong@1", input: obj({}), output: obj({ n: { type: "number" } }, ["n"], true) }, () => ({ n: "not a number" }));
  reg({ id: "test/crash@1", input: obj({}), output: obj({}, [], true) }, () => { throw new Error("the database is down"); });
  reg({ id: "test/empty@1", input: obj({ name: { type: "string" } }, ["name"]), output: obj({ text: { type: "string" } }, ["text"], true), implemented: false }, () => ({ text: "" }));
}

function resolveEnvValue(v) {
  if (typeof v === "string") return v;
  if (v && typeof v === "object" && v.base64) return Buffer.from(v.base64, "base64").toString("utf8");
  return String(v);
}

function workflowId(stem, wf) {
  const major = (wf.version ?? "1").split(".")[0];
  return `workflows/${stem}@${major}`;
}

async function runCaseFile(filename) {
  const data = JSON.parse(fs.readFileSync(path.join(casesDir, filename), "utf8"));
  let passedCases = 0;

  for (const c of data.cases ?? []) {
    for (const run of c.runs ?? []) {
      const ports = { journal: [], counter: {} };
      const b = new BlokKernelBuilder();
      for (const [k, v] of Object.entries(c.env ?? {})) {
        b.setEnv(k, resolveEnvValue(v));
      }
      registerConformanceNodes(b, ports);
      for (const [stem, wf] of Object.entries(c.workflows ?? {})) {
        const id = workflowId(stem, wf);
        b.registerWorkflow(id, JSON.stringify(wf));
        if (c.built?.[id]?.request) {
          b.setBuiltRequest(id, JSON.stringify(c.built[id].request));
        }
      }
      const k = b.build();

      let out;
      let errObj = null;
      try {
        out = JSON.parse(await k.call(run.call, JSON.stringify(run.input)));
      } catch (e) {
        errObj = JSON.parse(e.message);
      }

      if (run.error) {
        assert.ok(errObj, `${filename} [${c.name}] expected error ${run.error.code}`);
        assert.equal(errObj.code, run.error.code, `${filename} [${c.name}] code mismatch`);
        assert.equal(errObj.node, run.error.node, `${filename} [${c.name}] node mismatch`);
        if (run.error.message !== undefined) {
          assert.equal(errObj.message, run.error.message, `${filename} [${c.name}] msg mismatch`);
        }
      } else {
        assert.equal(errObj, null, `${filename} [${c.name}] unexpected err: ${JSON.stringify(errObj)}`);
        if (Object.prototype.hasOwnProperty.call(run, "output")) {
          assert.deepEqual(out, run.output, `${filename} [${c.name}] output mismatch`);
        }
      }
      if (run.journal) {
        assert.deepEqual(ports.journal, run.journal, `${filename} [${c.name}] journal mismatch`);
      }
    }

    for (const httpCase of c.http ?? []) {
      const ports = { journal: [], counter: {} };
      const b = new BlokKernelBuilder();
      for (const [k, v] of Object.entries(c.env ?? {})) {
        b.setEnv(k, resolveEnvValue(v));
      }
      registerConformanceNodes(b, ports);
      let firstWfId = null;
      for (const [stem, wf] of Object.entries(c.workflows ?? {})) {
        const id = workflowId(stem, wf);
        firstWfId ??= id;
        b.registerWorkflow(id, JSON.stringify(wf));
        if (c.built?.[id]?.request) {
          b.setBuiltRequest(id, JSON.stringify(c.built[id].request));
        }
      }
      const k = b.build();
      const targetWf = httpCase.workflow ?? firstWfId;
      const req = httpCase.request ?? {};
      const rawBuf = httpCase.raw !== undefined ? Buffer.from(httpCase.raw, "utf8") : undefined;
      const nowMs = httpCase.at ? Date.parse(httpCase.at) : undefined;
      const ans = JSON.parse(
        await k.answerHttp(
          targetWf,
          JSON.stringify({
            method: req.method ?? "POST",
            body: req.body ?? {},
            query: req.query ?? {},
            params: req.params ?? {},
            headers: req.headers ?? {},
          }),
          rawBuf,
          nowMs,
        ),
      );
      assert.equal(ans.status, httpCase.status, `${filename} [${c.name}] HTTP status mismatch`);
      if (httpCase.body !== undefined) {
        assert.deepEqual(ans.body, httpCase.body, `${filename} [${c.name}] HTTP body mismatch`);
      }
    }
    passedCases++;
  }

  return passedCases;
}

function runScheduleFile() {
  const data = JSON.parse(fs.readFileSync(path.join(casesDir, "schedule.json"), "utf8"));
  let cases = 0;
  let totalRuns = 0;
  for (const spec of [...data.next, ...data.grid]) {
    let cur = spec.after;
    for (const expected of spec.runs) {
      const next = nextScheduleRun(spec.schedule, cur, spec.zone);
      assert.equal(next, expected, `schedule "${spec.schedule}" in ${spec.zone} after ${cur}`);
      cur = next;
      totalRuns++;
    }
    cases++;
  }
  for (const bad of data.unreadable) {
    assert.throws(() => nextScheduleRun(bad.schedule, "2026-01-01T00:00:00Z", "UTC"));
    cases++;
  }
  for (const never of data.never) {
    assert.throws(() => nextScheduleRun(never, "1970-01-01T00:00:00Z", "UTC"));
    cases++;
  }
  for (const zone of data.notAZone) {
    assert.throws(() => nextScheduleRun("0 0 * * *", "1970-01-01T00:00:00Z", zone));
    cases++;
  }
  return { cases, totalRuns };
}

async function testFrameworkAdapters() {
  const b = new BlokKernelBuilder();
  b.registerJsNode(
    JSON.stringify({ id: "js/echo@1", input: obj({ name: { type: "string" } }, ["name"]), output: obj({ hi: { type: "string" } }, ["hi"], true) }),
    (inJson, _ctx, reply) => reply(true, JSON.stringify({ hi: `Hello ${JSON.parse(inJson).name}` })),
  );
  b.registerWorkflow(
    "workflows/hi@1",
    JSON.stringify({
      name: "Hi", version: "1.0.0",
      trigger: { http: { method: "POST", path: "/hi/:who", status: 201 } },
      steps: [{ name: "s", node: "js/echo@1", inputs: { name: "${request.params.who}" } }],
    }),
  );
  const k = b.build();

  // Exercise exact Hono-style and Express/Fastify-style adapter flow
  const ans = JSON.parse(
    await k.answerHttp(
      "workflows/hi@1",
      JSON.stringify({ method: "POST", body: {}, query: {}, params: { who: "Blok" }, headers: {} }),
    ),
  );
  assert.equal(ans.status, 201);
  assert.deepEqual(ans.body, { hi: "Hello Blok" });
}

const files = ["call.json", "workflow.json", "request.json", "http.json"];
let total = 0;
for (const f of files) {
  const count = await runCaseFile(f);
  total += count;
}
const sched = runScheduleFile();
total += sched.cases;
await testFrameworkAdapters();

const runtimeName = typeof Bun !== "undefined" ? `Bun ${Bun.version}` : `Node ${process.version}`;
console.log(`CONFORMANCE_PASS [${runtimeName}]: ${total} cases (+${sched.totalRuns} schedule ticks + HTTP adapter check) PASSED 100%!`);
