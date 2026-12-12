#!/usr/bin/env node
/**
 * blok-ts harness for the cross-core benchmark (../SPEC.md).
 *
 * Runs `echo-K` through the REAL Blok runner path, on the BUILT packages
 * (`core/<pkg>/dist`), on Node 24:
 *
 *   ManualTrigger.dispatch(name, args)            the programmatic trigger
 *     -> new Configuration().init(name, nodeMap, preloaded workflow)
 *     -> TriggerBase.createContext()             ctx, ctx.env (allowlist honoured)
 *     -> TriggerBase.applyMiddlewareChain()
 *     -> TriggerBase.run()                       RunTracker, Runner, RunnerSteps,
 *                                                Mapper ({$ref} inputs), persistence
 *        -> in-process FunctionNode (inproc) | GrpcRuntimeAdapter -> SDK worker
 *
 * This is the same sequence every Blok trigger (HTTP, MCP, webhook, SSE, cron…)
 * runs per event, minus the transport. Nothing is mocked or bypassed.
 *
 * Usage (from the repo root, after `bun run build` and workers/start.sh):
 *
 *   node benchmarks/cores/blok-ts/bench.mjs [--scenario <name|all>] [--quick] [--out <path>]
 *
 * Scenarios: inproc, grpc-go, grpc-python3, grpc-rust (default: all).
 * Default output: results/blok-ts.json, or results/smoke-blok-ts.json with --quick.
 */
import { execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const CORES = path.resolve(HERE, "..");
const REPO = path.resolve(CORES, "../..");

// -----------------------------------------------------------------------------
// CLI
// -----------------------------------------------------------------------------

const SCENARIOS = ["inproc", "grpc-go", "grpc-python3", "grpc-rust"];

/** The shared workers (workers/start.sh). `kind` is the Blok runtime kind. */
const WORKERS = {
	"grpc-go": { kind: "go", port: 50101 },
	"grpc-python3": { kind: "python3", port: 50102 },
	"grpc-rust": { kind: "rust", port: 50103 },
};

const { values: cli } = parseArgs({
	options: {
		scenario: { type: "string", default: "all" },
		quick: { type: "boolean", default: false },
		out: { type: "string" },
		help: { type: "boolean", default: false },
	},
});

if (cli.help) {
	console.log(
		"usage: node bench.mjs [--scenario <inproc|grpc-go|grpc-python3|grpc-rust|all>] [--quick] [--out <path>]",
	);
	process.exit(0);
}
const selected = cli.scenario === "all" ? SCENARIOS : [cli.scenario];
for (const s of selected) {
	if (!SCENARIOS.includes(s)) {
		console.error(`unknown scenario "${s}" (expected one of ${SCENARIOS.join(", ")}, all)`);
		process.exit(2);
	}
}
const QUICK = cli.quick;
const OUT = path.resolve(cli.out ?? path.join(CORES, "results", QUICK ? "smoke-blok-ts.json" : "blok-ts.json"));

// -----------------------------------------------------------------------------
// Environment. Set BEFORE the runner is imported: the runner loads .env files
// at module load and Configuration reads the runtime hosts/ports when the first
// instance is built.
// -----------------------------------------------------------------------------

const notes = [];

const otelVars = Object.keys(process.env).filter((k) => k.startsWith("OTEL_EXPORTER_OTLP"));
for (const k of otelVars) delete process.env[k];
if (otelVars.length > 0) notes.push(`Removed ${otelVars.join(", ")} from the environment (no telemetry export).`);

process.env.BLOK_DOTENV_DISABLED = "1"; // the environment is exactly the shell's + the lines below
process.env.BLOK_LOG_LEVEL = "warn"; // DefaultLogger: no per-run info lines
process.env.BLOK_TRACE_STORE = "memory"; // no persistence (Blok's default outside tests is SQLite)
process.env.BLOK_BENCH_DUMMY = "1"; // the one harmless name env=none allows
// biome-ignore lint/performance/noDelete: an empty string would still count as "set" for some readers
delete process.env.BLOK_NODE_ENV_ALLOW;
// biome-ignore lint/performance/noDelete: same as above
delete process.env.BLOK_NODE_ENV_ALLOW_PREFIX;
for (const { kind, port } of Object.values(WORKERS)) {
	// The documented way to point `runtime.<kind>` at a sidecar (Configuration.ts).
	process.env[`RUNTIME_${kind.toUpperCase()}_HOST`] = "127.0.0.1";
	process.env[`RUNTIME_${kind.toUpperCase()}_GRPC_PORT`] = String(port);
}

// -----------------------------------------------------------------------------
// Blok, from the built dist (package "exports" point at dist/*.js)
// -----------------------------------------------------------------------------

const coreEntry = fileURLToPath(import.meta.resolve("@blokjs/core"));
const runtimeEntry = fileURLToPath(import.meta.resolve("@blokjs/core/runtime"));
for (const entry of [coreEntry, runtimeEntry]) {
	if (!entry.includes(`${path.sep}dist${path.sep}`)) {
		console.error(`@blokjs/core resolved to ${entry}, not a built dist. Run \`bun run build\` first.`);
		process.exit(1);
	}
}

const { defineNode, runtimeNode, step, workflow } = await import("@blokjs/core");
const { ManualTrigger, NodeMap, RunTracker, RuntimeRegistry } = await import("@blokjs/core/runtime");
const { z } = await import("zod");

// -----------------------------------------------------------------------------
// The workload: echo-K
// -----------------------------------------------------------------------------

const echo = defineNode({
	name: "echo",
	description: "Returns its input unchanged (benchmark node)",
	input: z.object({ value: z.string() }),
	output: z.object({ value: z.string() }),
	execute: (_ctx, input) => ({ value: input.value }),
});

/** The node each scenario's steps call: the in-process node, or a typed stub for a gRPC worker. */
const NODE_FOR = {
	inproc: echo,
	"grpc-go": runtimeNode("echo", "runtime.go"),
	"grpc-python3": runtimeNode("echo", "runtime.python3"),
	"grpc-rust": runtimeNode("echo", "runtime.rust"),
};

const wfName = (scenario, k) => `echo-${scenario}-k${k}`;

/** Step 1 reads the run input; step i reads step i-1's output; the result is step K's output. */
function echoWorkflow(scenario, k) {
	const node = NODE_FOR[scenario];
	return workflow(wfName(scenario, k), { version: "1.0.0", trigger: { manual: {} } }, (args) => {
		let prev = step("s1", node, { value: args.body.value });
		for (let i = 2; i <= k; i++) prev = step(`s${i}`, node, { value: prev.value });
	});
}

// -----------------------------------------------------------------------------
// Matrix and counts (SPEC "Matrix and modes")
// -----------------------------------------------------------------------------

const BIG_PAYLOAD_SCENARIOS = new Set(["inproc", "grpc-rust", "grpc-node"]);

function cellsFor(scenario) {
	const cells = [
		{ k: 1, p: 1024, mode: "seq" },
		{ k: 1, p: 1024, mode: "c64" },
		{ k: 10, p: 1024, mode: "seq" },
		{ k: 10, p: 1024, mode: "c64" },
	];
	if (BIG_PAYLOAD_SCENARIOS.has(scenario)) cells.push({ k: 10, p: 65536, mode: "seq" });
	return cells;
}

const div = QUICK ? 10 : 1;
function counts(mode, p) {
	if (mode === "c64") return { warmup: 200 / div, measured: 5000 / div, concurrency: 64 };
	return { warmup: 200 / div, measured: (p === 65536 ? 500 : 2000) / div, concurrency: 1 };
}

const envsFor = (scenario) => (scenario === "inproc" ? ["none"] : ["all", "none"]);

/** `env=all` is Blok as shipped (no allowlist); `env=none` allows one harmless name. */
function applyEnvMode(scenario, env) {
	if (scenario !== "inproc" && env === "none") {
		process.env.BLOK_NODE_ENV_ALLOW = "BLOK_BENCH_DUMMY";
	} else {
		// biome-ignore lint/performance/noDelete: unset, not empty
		delete process.env.BLOK_NODE_ENV_ALLOW;
	}
}

// -----------------------------------------------------------------------------
// Measurement
// -----------------------------------------------------------------------------

class CheckError extends Error {}

function preview(v) {
	const s = typeof v === "string" ? v : JSON.stringify(v);
	return s === undefined ? String(v) : s.length > 120 ? `${s.slice(0, 120)}…` : s;
}

/** One run: wall time from dispatch to result, then (outside the clock) the result check. */
async function oneRun(name, payload) {
	const t0 = process.hrtime.bigint();
	let out;
	let err = null;
	try {
		out = await trigger.dispatch(name, { value: payload });
	} catch (e) {
		err = e;
	}
	const us = Number(process.hrtime.bigint() - t0) / 1000;
	if (!err && (out === null || typeof out !== "object" || out.value !== payload)) {
		err = new CheckError(`result check failed: expected {value: <${payload.length} x "x">}, got ${preview(out)}`);
	}
	return { us, err };
}

/** Run `n` runs, `concurrency` in flight at all times. Returns samples (us), errors and wall seconds. */
async function runBatch(name, payload, n, concurrency) {
	const samples = new Float64Array(n);
	let ok = 0;
	let errors = 0;
	let firstError = null;
	let started = 0;
	const lane = async () => {
		while (started < n) {
			started++;
			const r = await oneRun(name, payload);
			if (r.err) {
				errors++;
				firstError ??= r.err;
			} else {
				samples[ok++] = r.us;
			}
		}
	};
	const t0 = process.hrtime.bigint();
	await Promise.all(Array.from({ length: concurrency }, lane));
	const seconds = Number(process.hrtime.bigint() - t0) / 1e9;
	return { samples: samples.subarray(0, ok).sort(), errors, firstError, seconds };
}

/** Nearest-rank percentile on sorted samples. */
function pct(sorted, p) {
	if (sorted.length === 0) return 0;
	const rank = Math.max(1, Math.ceil((p / 100) * sorted.length));
	return sorted[rank - 1];
}

const r1 = (x) => Math.round(x * 10) / 10;

/** Proof that the cell went through the runner: the RunTracker saw K completed steps on the right runtime. */
function pathCheck(scenario, k) {
	const tracker = RunTracker.getInstance();
	const { runs } = tracker.getRuns({ workflow: wfName(scenario, k), limit: 1 });
	const run = runs[0];
	if (!run) throw new Error(`path check: RunTracker has no run of ${wfName(scenario, k)}`);
	const nodes = tracker.getNodeRuns(run.id);
	const completed = nodes.filter((n) => n.status === "completed");
	const kinds = [...new Set(nodes.map((n) => n.runtimeKind ?? n.nodeType ?? "?"))].join(",");
	if (run.status !== "completed" || completed.length !== k) {
		throw new Error(
			`path check: ${wfName(scenario, k)} run ${run.id} status=${run.status}, ${completed.length}/${k} steps completed`,
		);
	}
	return `${wfName(scenario, k)}: RunTracker run status=${run.status}, ${completed.length}/${k} steps completed, step runtime=${kinds}`;
}

async function measureCell(scenario, env, { k, p, mode }) {
	applyEnvMode(scenario, env);
	const name = wfName(scenario, k);
	const payload = "x".repeat(p);
	const { warmup, measured, concurrency } = counts(mode, p);

	const w = await runBatch(name, payload, warmup, concurrency);
	if (w.errors > 0) {
		throw new Error(`${name} env=${env} ${mode}: ${w.errors}/${warmup} warmup runs failed: ${w.firstError?.message}`);
	}

	const m = await runBatch(name, payload, measured, concurrency);
	const rss = process.memoryUsage().rss / (1024 * 1024);
	const s = m.samples;
	let sum = 0;
	for (const v of s) sum += v;

	const row = {
		scenario,
		env,
		steps: k,
		payload_bytes: p,
		mode,
		runs: measured,
		errors: m.errors,
		p50_us: r1(pct(s, 50)),
		p90_us: r1(pct(s, 90)),
		p99_us: r1(pct(s, 99)),
		max_us: r1(s.length ? s[s.length - 1] : 0),
		mean_us: r1(s.length ? sum / s.length : 0),
		throughput_rps: r1(s.length / m.seconds),
		rss_mb: r1(rss),
	};
	console.log(
		`${scenario.padEnd(12)} env=${env.padEnd(4)} K=${String(k).padEnd(2)} P=${String(p).padEnd(5)} ${mode}  ` +
			`p50 ${row.p50_us}us  p99 ${row.p99_us}us  ${row.throughput_rps} rps  rss ${row.rss_mb}MB  errors ${row.errors}`,
	);
	if (m.errors > 0) console.error(`  first error: ${m.firstError?.message}`);
	return row;
}

// -----------------------------------------------------------------------------
// Main
// -----------------------------------------------------------------------------

/**
 * ManualTrigger as shipped, plus the one post-run step HttpTrigger performs and
 * ManualTrigger lacks. Module (defineNode) steps leave a `{ data, contentType }`
 * envelope on `ctx.response`; `runtime.*` steps leave their raw output there
 * (RunnerSteps: `ctx.response = model.data`). HttpTrigger wraps a raw value with
 * `normalizeResponseEnvelope` before reading it; `ManualTrigger.dispatch()` reads
 * `ctx.response.data` directly, so for a workflow whose last step is `runtime.*`
 * it returns `undefined`. This applies the same wrap, so `dispatch()` returns the
 * workflow result for both kinds. Everything else is the stock trigger.
 */
class BenchTrigger extends ManualTrigger {
	async run(ctx, configuration) {
		const out = await super.run(ctx, configuration);
		const res = ctx.response;
		if (!(res && typeof res === "object" && "data" in res && "contentType" in res)) {
			ctx.response = {
				data: res,
				contentType: ctx._stepContentType || "application/json",
				success: true,
				error: null,
			};
		}
		return out;
	}
}

const nodes = new NodeMap();
nodes.addNode(echo.name, echo);
const workflows = {};
for (const scenario of selected) {
	for (const k of [1, 10]) workflows[wfName(scenario, k)] = await echoWorkflow(scenario, k);
}
const trigger = new BenchTrigger();
trigger.setNodeMap({ nodes, workflows });
await trigger.listen();

// Every requested gRPC worker must answer Health before anything is measured.
for (const scenario of selected) {
	const w = WORKERS[scenario];
	if (!w) continue;
	const adapter = RuntimeRegistry.getInstance().get(w.kind);
	if (!(await adapter.checkHealth())) {
		console.error(
			`${scenario}: the ${w.kind} worker on 127.0.0.1:${w.port} does not answer Health. Start it with benchmarks/cores/workers/start.sh.`,
		);
		process.exit(1);
	}
}

/** What `env=all` puts on the wire: every string-valued process.env entry (GrpcCodec.stringEnv). */
function envFootprint() {
	let n = 0;
	let bytes = 0;
	for (const [key, val] of Object.entries(process.env)) {
		if (typeof val !== "string") continue;
		n++;
		bytes += Buffer.byteLength(key) + Buffer.byteLength(val);
	}
	return { n, bytes };
}

function git(...args) {
	try {
		return execFileSync("git", ["-C", REPO, ...args], { encoding: "utf8" }).trim();
	} catch {
		return "";
	}
}

const results = [];
const pathChecks = [];
for (const scenario of selected) {
	for (const env of envsFor(scenario)) {
		for (const cell of cellsFor(scenario)) {
			results.push(await measureCell(scenario, env, cell));
			const check = pathCheck(scenario, cell.k);
			if (!pathChecks.includes(check)) pathChecks.push(check);
		}
	}
}

const fp = envFootprint();
const dirty = git("status", "--porcelain", "--", ".", ":(exclude)benchmarks/cores");
const cpus = os.cpus();
const doc = {
	core: "blok-ts",
	runtime: `node ${process.versions.node}`,
	machine: `${cpus[0]?.model ?? os.arch()}, ${cpus.length} cores, ${Math.round(os.totalmem() / 2 ** 30)} GB`,
	date: new Date().toISOString().replace(/\.\d{3}Z$/, "Z"),
	commit: git("rev-parse", "--short=8", "HEAD"),
	notes: [
		...(QUICK ? ["SMOKE RUN (--quick): every count divided by 10. Not a measurement."] : []),
		"Path: ManualTrigger.dispatch (the programmatic trigger) -> fresh Configuration.init with the preloaded workflow -> TriggerBase.createContext -> applyMiddlewareChain -> TriggerBase.run (RunTracker, Runner, RunnerSteps, Mapper) -> in-process FunctionNode or GrpcRuntimeAdapter. Same per-event sequence as the HTTP/MCP/webhook triggers, without their transport.",
		"ManualTrigger.dispatch returns ctx.response.data, which is undefined when the last step is runtime.* (runtime steps leave their raw output on ctx.response; HttpTrigger wraps it with normalizeResponseEnvelope, ManualTrigger does not). The harness subclasses ManualTrigger and applies that same wrap after run(), nothing else.",
		`Built packages: @blokjs/core resolved to ${path.relative(REPO, coreEntry)} and ${path.relative(REPO, runtimeEntry)} (run \`bun run build\` first).`,
		"Workflow: typed-handle DSL (workflow/step), trigger { manual: {} }. inproc: defineNode + Zod input/output schemas. grpc-*: runtimeNode('echo', 'runtime.<kind>') steps, routed by RuntimeRegistry to GrpcRuntimeAdapter (unary NodeRuntime/Execute), host/port from RUNTIME_<KIND>_HOST / RUNTIME_<KIND>_GRPC_PORT.",
		"Persistence: Blok's run tracing stays on (its default) with BLOK_TRACE_STORE=memory (InMemoryRunStore, keeps the last 1000 runs and their step records). Outside tests Blok defaults to SQLite (.blok/trace.db).",
		"Logging/telemetry: BLOK_LOG_LEVEL=warn, no OTEL_EXPORTER_OTLP_* env, no OpenTelemetry provider registered (OTel API calls are no-ops). BLOK_DOTENV_DISABLED=1.",
		`env=all: Blok as shipped, ctx.env = process.env, so every gRPC call carries the whole environment: ${fp.n} variables, ${fp.bytes} bytes of keys+values in this run (depends on the shell that started the harness).`,
		"env=none: BLOK_NODE_ENV_ALLOW=BLOK_BENCH_DUMMY, so ctx.env is the allowlist Proxy and each gRPC call carries 1 variable.",
		"Every gRPC call also carries trigger.body (the run input, P bytes + JSON framing) and the step's resolved inputs; that is Blok's ExecuteRequest design. State diet is on (Blok default): no vars / previous_output.",
		"inproc: ctx.env is process.env by reference (nothing is serialized); recorded as env=none per SPEC.",
		"Latency: process.hrtime from dispatch() to the resolved result; the result check (value === the P-char input) runs after the clock stops. A failed check is an error, not a sample. throughput_rps = successful runs / wall seconds of the measured phase.",
		"c64: 64 dispatch() loops share the trigger in one process; each dispatch builds its own Configuration (concurrency-safe by design).",
		"Workers: one process per SDK (workers/start.sh), started through the SDK entry points (Go blok.ListenAndServe + DefineNode, Python bin/serve.py + @node/pydantic, Rust grpc_server::serve_grpc_on + TypedNode, release build). The Python SDK's gRPC server uses a ThreadPoolExecutor with max_workers=10 (SDK default, not configurable by env), so at most 10 python3 calls run at once under c64.",
		"GrpcRuntimeAdapter health probes run every 30 s in the background for every SDK kind (Blok default); kinds with no worker just fail their probe.",
		`NODE_ENV=${process.env.NODE_ENV ?? "(unset)"}. Node flags: ${process.execArgv.join(" ") || "(none)"}.`,
		...(dirty ? ["The repo worktree has changes outside benchmarks/cores at measurement time (see git status)."] : []),
		...pathChecks.map((c) => `Path check (last run of each cell, read back from RunTracker): ${c}.`),
	],
	results,
};

mkdirSync(path.dirname(OUT), { recursive: true });
writeFileSync(OUT, `${JSON.stringify(doc, null, "\t")}\n`);
console.log(`wrote ${path.relative(process.cwd(), OUT)}`);

// Background health-probe timers would keep the process alive.
process.exit(results.some((r) => r.errors > 0) ? 1 : 0);
