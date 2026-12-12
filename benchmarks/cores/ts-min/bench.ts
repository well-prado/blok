/**
 * `ts-min` bench: the SPEC.md matrix (../SPEC.md), a port of blok-rs `src/bench.rs`.
 *
 *   node benchmarks/cores/ts-min/bench.ts --scenario <name|all|a,b> [--quick] --out <path> [options]
 *
 * Scenarios: inproc, grpc-go, grpc-python3, grpc-rust. The gRPC scenarios use
 * the shared workers (benchmarks/cores/workers/start.sh), which must already run.
 */

import { mkdirSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { DEFAULT_DEADLINE_MS, GrpcRuntime } from "./adapters/grpc.ts";
import { echo } from "./adapters/native.ts";
import { Engine, type Workflow } from "./engine.ts";
import { git, machine, packageVersion, rssMb, utcNow } from "./sysinfo.ts";
import { type Json, echoKWorkflowJson, isObject } from "./workflow.ts";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, "../../..");

// -----------------------------------------------------------------------------
// Matrix (SPEC "Matrix and modes")
// -----------------------------------------------------------------------------

const SCENARIOS = ["inproc", "grpc-go", "grpc-python3", "grpc-rust"] as const;
type Scenario = (typeof SCENARIOS)[number];

/** The step `type` used in the generated echo-K workflow. */
const NODE_TYPE: Record<Scenario, string> = {
	inproc: "module",
	"grpc-go": "runtime.go",
	"grpc-python3": "runtime.python3",
	"grpc-rust": "runtime.rust",
};

/** SPEC: the P = 65536 cell runs only for `inproc` and `grpc-rust` (for this core). */
function hasLargePayloadCell(s: Scenario): boolean {
	return s === "inproc" || s === "grpc-rust";
}

type Mode = "seq" | "c64";

function concurrency(m: Mode): number {
	return m === "seq" ? 1 : 64;
}

type Cell = { steps: number; payload: number; mode: Mode };

/** The SPEC matrix for one scenario. */
function cellsFor(s: Scenario): Cell[] {
	const cells: Cell[] = [
		{ steps: 1, payload: 1024, mode: "seq" },
		{ steps: 1, payload: 1024, mode: "c64" },
		{ steps: 10, payload: 1024, mode: "seq" },
		{ steps: 10, payload: 1024, mode: "c64" },
	];
	if (hasLargePayloadCell(s)) cells.push({ steps: 10, payload: 65536, mode: "seq" });
	return cells;
}

/** [warmup, measured] run counts. `--quick` divides both by 10. */
function counts(cell: Cell, quick: boolean): [number, number] {
	let warmup = 200;
	let runs = 2000;
	if (cell.mode === "c64") runs = 5000;
	else if (cell.payload === 65536) runs = 500;
	if (quick) {
		warmup = Math.floor(warmup / 10);
		runs = Math.floor(runs / 10);
	}
	return [warmup, runs];
}

// -----------------------------------------------------------------------------
// CLI
// -----------------------------------------------------------------------------

const USAGE = `ts-min: minimal Blok workflow core in TypeScript (measured spike)

USAGE:
  node benchmarks/cores/ts-min/bench.ts --scenario <name|all|a,b,...> [--quick] --out <path> [--note <text>]... [options]

SCENARIOS: ${SCENARIOS.join(", ")}

OPTIONS (flag, else env var, else default):
  --host <h>           TS_MIN_GRPC_HOST      127.0.0.1
  --go-port <n>        TS_MIN_GO_PORT        50101
  --python3-port <n>   TS_MIN_PYTHON3_PORT   50102
  --rust-port <n>      TS_MIN_RUST_PORT      50103
  --deadline-ms <n>    TS_MIN_DEADLINE_MS    ${DEFAULT_DEADLINE_MS}
`;

type Options = {
	scenarios: Scenario[];
	quick: boolean;
	out: string;
	host: string;
	ports: Record<"go" | "python3" | "rust", number>;
	deadlineMs: number;
	/** Free-text notes appended to the report (`--note`, repeatable). */
	extraNotes: string[];
};

function parseCli(argv: string[]): Options | null {
	const { values } = parseArgs({
		args: argv,
		options: {
			scenario: { type: "string" },
			quick: { type: "boolean", default: false },
			out: { type: "string" },
			note: { type: "string", multiple: true, default: [] },
			host: { type: "string" },
			"go-port": { type: "string" },
			"python3-port": { type: "string" },
			"rust-port": { type: "string" },
			"deadline-ms": { type: "string" },
			help: { type: "boolean", short: "h", default: false },
		},
	});
	if (values.help) return null;
	if (values.scenario === undefined) throw new Error("--scenario is required");
	if (values.out === undefined) throw new Error("--out is required");
	const pick = (flag: string | undefined, env: string, def: string) => flag ?? (process.env[env] || def);
	const int = (name: string, v: string, max: number) => {
		const n = Number(v);
		if (!(Number.isInteger(n) && n >= 0 && n <= max)) throw new Error(`${name}: invalid \`${v}\``);
		return n;
	};
	const port = (name: string, flag: string | undefined, env: string, def: number) =>
		int(name, pick(flag, env, String(def)), 65535);
	const scenarios: Scenario[] =
		values.scenario === "all"
			? [...SCENARIOS]
			: values.scenario.split(",").map((raw) => {
					const s = raw.trim();
					const found = SCENARIOS.find((x) => x === s);
					if (found === undefined) throw new Error(`unknown scenario \`${s}\` (expected ${SCENARIOS.join(", ")}, all)`);
					return found;
				});
	return {
		scenarios,
		quick: values.quick,
		out: path.resolve(values.out),
		host: pick(values.host, "TS_MIN_GRPC_HOST", "127.0.0.1"),
		ports: {
			go: port("--go-port", values["go-port"], "TS_MIN_GO_PORT", 50101),
			python3: port("--python3-port", values["python3-port"], "TS_MIN_PYTHON3_PORT", 50102),
			rust: port("--rust-port", values["rust-port"], "TS_MIN_RUST_PORT", 50103),
		},
		deadlineMs: int(
			"--deadline-ms",
			pick(values["deadline-ms"], "TS_MIN_DEADLINE_MS", String(DEFAULT_DEADLINE_MS)),
			2 ** 31 - 1,
		),
		extraNotes: values.note,
	};
}

// -----------------------------------------------------------------------------
// Measurement
// -----------------------------------------------------------------------------

type ResultRow = {
	scenario: string;
	env: string;
	steps: number;
	payload_bytes: number;
	mode: string;
	runs: number;
	errors: number;
	p50_us: number;
	p90_us: number;
	p99_us: number;
	max_us: number;
	mean_us: number;
	throughput_rps: number;
	rss_mb: number;
};

const r3 = (x: number) => Math.round(x * 1000) / 1000;
const r1 = (x: number) => Math.round(x * 10) / 10;

/** Nearest-rank percentile on ascending-sorted samples. */
export function nearestRank(sorted: Float64Array, p: number): number {
	if (sorted.length === 0) return 0;
	const rank = Math.ceil((p / 100) * sorted.length);
	return sorted[Math.min(Math.max(rank, 1), sorted.length) - 1];
}

type Phase = {
	/** Latency of each successful run, ns. */
	samplesNs: Float64Array;
	errors: number;
	firstError: string | null;
	wallNs: number;
};

function errText(e: unknown): string {
	return e instanceof Error ? e.message : String(e);
}

function check(v: Json, expected: string): string | null {
	const s = isObject(v) ? v.value : undefined;
	if (typeof s === "string") {
		return s === expected ? null : `wrong \`value\`: ${s.length} chars, expected ${expected.length}`;
	}
	return `result has no string \`value\`: ${JSON.stringify(v).slice(0, 200)}`;
}

/**
 * Run `total` runs with `conc` runs in flight: `conc` async loops, each running
 * runs back-to-back until the shared counter reaches `total` (blok-rs: `conc`
 * tokio tasks). All loops share the one Node event loop.
 */
async function runPhase(wf: Workflow, expected: string, total: number, conc: number): Promise<Phase> {
	const samples = new Float64Array(total);
	let ok = 0;
	let errors = 0;
	let firstError: string | null = null;
	let next = 0;
	const lane = async (): Promise<void> => {
		while (next < total) {
			next++;
			// blok-rs clones the run input before the timer; here a fresh input
			// object that shares the (immutable) P-char string.
			const runInput: Json = { value: expected };
			let out: Json = null;
			let failure: string | null = null;
			const t0 = process.hrtime.bigint();
			try {
				out = await wf.run(runInput);
			} catch (e) {
				failure = errText(e);
			}
			const ns = Number(process.hrtime.bigint() - t0);
			if (failure === null) failure = check(out, expected);
			if (failure === null) {
				samples[ok++] = ns;
			} else {
				errors++;
				firstError ??= failure;
			}
		}
	};
	const lanes = Math.min(conc, Math.max(total, 1));
	const start = process.hrtime.bigint();
	await Promise.all(Array.from({ length: lanes }, lane));
	const wallNs = Number(process.hrtime.bigint() - start);
	return { samplesNs: samples.subarray(0, ok).sort(), errors, firstError, wallNs };
}

async function runCell(
	engine: Engine,
	scenario: Scenario,
	cell: Cell,
	quick: boolean,
): Promise<{ row: ResultRow; errNote: string | null }> {
	const json = echoKWorkflowJson(cell.steps, NODE_TYPE[scenario]);
	// Load once per cell: parse Blok JSON + bind every step (as Blok loads
	// workflows at startup). Runs then execute the loaded workflow.
	let wf: Workflow;
	try {
		wf = engine.loadJson(json);
	} catch (e) {
		throw new Error(`load echo-${cell.steps}: ${errText(e)}`);
	}
	// A flat P-char string ("x".repeat() would build a V8 rope).
	const expected = Buffer.alloc(cell.payload, "x").toString("latin1");
	const [warmup, runs] = counts(cell, quick);
	const conc = concurrency(cell.mode);

	const warm = await runPhase(wf, expected, warmup, conc);
	const phase = await runPhase(wf, expected, runs, conc);
	const rss = rssMb();

	const s = phase.samplesNs;
	const us = (ns: number) => r3(ns / 1000);
	let sum = 0;
	for (const x of s) sum += x;
	const mean = s.length === 0 ? 0 : sum / s.length / 1000;
	const row: ResultRow = {
		scenario,
		env: "none",
		steps: cell.steps,
		payload_bytes: cell.payload,
		mode: cell.mode,
		runs,
		errors: phase.errors,
		p50_us: us(nearestRank(s, 50)),
		p90_us: us(nearestRank(s, 90)),
		p99_us: us(nearestRank(s, 99)),
		max_us: us(s.length === 0 ? 0 : s[s.length - 1]),
		mean_us: r3(mean),
		throughput_rps: r1(runs / (phase.wallNs / 1e9)),
		rss_mb: r1(rss),
	};
	const errNote =
		warm.errors === 0 && phase.errors === 0
			? null
			: `${scenario} K=${cell.steps} P=${cell.payload} ${cell.mode}: ${warm.errors} warmup / ${phase.errors} measured errors; first: ${phase.firstError ?? warm.firstError ?? ""}`;
	return { row, errNote };
}

/** Build the engine for one scenario. Returns a note describing the binding and a close hook. */
async function buildEngine(s: Scenario, o: Options): Promise<{ engine: Engine; note: string; close: () => void }> {
	const engine = new Engine();
	engine.registerNative("echo", echo());
	if (s === "inproc") {
		return {
			engine,
			note: "inproc -> native TypeScript async function `echo` (type: module)",
			close: () => {},
		};
	}
	const kind = s === "grpc-go" ? "go" : s === "grpc-python3" ? "python3" : "rust";
	const rt = await GrpcRuntime.connect(o.host, o.ports[kind], o.deadlineMs);
	try {
		const h = await rt.health().catch((e) => {
			throw new Error(`Health on ${rt.target}: ${errText(e)}`);
		});
		if (h.status !== "SERVING") throw new Error(`Health on ${rt.target} is not SERVING (status ${h.status})`);
		const nodes = [...h.registeredNodes].sort();
		engine.registerRuntime(kind, { t: "grpc", rt });
		const note = `${s} -> runtime.${kind} at ${rt.target} (Health SERVING, sdk_version ${JSON.stringify(h.sdkVersion)}, nodes ${JSON.stringify(nodes)})`;
		return { engine, note, close: () => rt.close() };
	} catch (e) {
		rt.close();
		throw e;
	}
}

function baseNotes(o: Options): string[] {
	const notes: string[] = [];
	if (o.quick) notes.push("SMOKE RUN (--quick): every warmup/measured count divided by 10; not a measurement");
	const grpcJs = packageVersion("@grpc/grpc-js", import.meta.url);
	const loader = packageVersion("@grpc/proto-loader", import.meta.url);
	const loaderEntry = createRequire(import.meta.url).resolve("@grpc/proto-loader");
	const protobufjs = packageVersion("protobufjs", loaderEntry);
	notes.push(
		`ts-min is a minimal TypeScript core written for this benchmark (blok-bench benchmarks/cores/ts-min), a design-for-design port of blok-rs (workflow.rs, engine.rs, adapters/native.rs, adapters/grpc.rs, bench.rs): node ${process.versions.node} (V8 ${process.versions.v8}) runs the .ts sources directly with its built-in type stripping (erasable syntax only; no tsc, no bundler, no build step); Node flags: ${process.execArgv.join(" ") || "(none)"}; NODE_ENV=${process.env.NODE_ENV ?? "(unset)"}`,
		"one process, one JavaScript thread: no worker_threads, no cluster (that is how a Node core runs). Memory is V8's garbage-collected heap with default settings (blok-rs: mimalloc); GC pauses that land inside a run count in its latency, and no GC is forced between cells",
		'echo-K is generated as Blok v2 JSON (inline steps, {"$ref"} inputs: step 1 from @trigger body.value, step i from step i-1 value; text identical to `blok-rs gen-echo`) and parsed + bound ONCE per cell; a measured run is Workflow.run(input) until the result is available (workflow load not timed)',
		"the run input object is created before the timer starts; each step's inputs are built from the compiled {\"$ref\"}, and the referenced P-char string is SHARED, not copied: JS strings are immutable (blok-rs clones P bytes per step because Rust ownership requires it; a referenced object or array would be structuredClone'd, which echo-K never hits); step outputs are kept for the run's lifetime",
		"inproc: echo is an async function and the engine awaits every step, so each step costs a Promise and at least one microtask turn although echo itself is synchronous (blok-rs polls its already-ready boxed future inline)",
		"latency: process.hrtime.bigint() (monotonic), recorded in ns, reported in us with 3 decimals (a back-to-back hrtime.bigint() pair costs about 40 ns on this machine and sits inside every sample); percentiles nearest-rank over successful runs; throughput = measured runs / wall time of the measured phase",
		"every warmup and measured run is checked (result.value === the P-char string) after the clock stops; failures are errors, not samples",
		"seq = one async loop running runs back-to-back; c64 = 64 async loops (Promise chains) on the single Node event loop, each running runs back-to-back until the count is reached (64 in flight except the final tail). c64 overlaps waiting on the workers, but every line of JavaScript (inproc echo, input resolution, JSON and protobuf encode/decode, grpc-js) runs on one thread, where blok-rs c64 spreads that work over its tokio worker threads; the bench driver runs in the same process and event loop",
		`env=none on every row: ts-min has no environment forwarding. A gRPC ExecuteRequest carries node {name, type}, inputs (JSON bytes, unwrapped), step {name, index, total, depth 0}, workflow {run_id, name}, options {deadline_ms ${o.deadlineMs}, capture_metrics true} and a ${o.deadlineMs} ms gRPC deadline; NO trigger and NO state message. Fields at their proto3 default are left off the request object, so protobufjs encodes exactly what prost encodes: the ExecuteRequest bytes equal blok-rs's except the run id text (checked against blok-rs's own requests with a capture server). HTTP/2 framing is the same (one uncompressed message); the request headers differ only by client library: grpc-js adds grpc-accept-encoding: identity,deflate,gzip and accept-encoding: identity and writes grpc-timeout in ms (tonic in us), and the user-agent differs`,
		`gRPC client: @grpc/grpc-js ${grpcJs} + @grpc/proto-loader ${loader} (protobufjs ${protobufjs} reflection codec built from proto/blok/runtime/v1/runtime.proto at startup; loader options as Blok's GrpcCodec: keepCase false, longs String, enums String, defaults true, oneofs true). One Client = one channel = one HTTP/2 connection (node:http2) per worker, created once per scenario and shared by every call (multiplexed); 16 MiB max message both ways; TCP_NODELAY (grpc-js always sets it); grpc.enable_retries=0 and grpc.enable_http_proxy=0 (tonic has neither); grpc-js defaults otherwise (no keepalive pings, default h2 windows); no health polling/circuit breaker, no OTEL spans or trace metadata, no blob claim-check (blok-ts does these)`,
		"no persistence (runs are never journaled), no telemetry export, no per-step logging",
		"rss_mb = process.memoryUsage().rss (libuv uv_resident_set_memory: mach task_info resident_size on macOS, the counter blok-rs reads) / 1048576 right after each cell; process-wide and cumulative, and it includes V8 heap the GC has not given back yet. It also includes Node's type stripper (amaro: swc compiled to WebAssembly), which Node loads to run .ts sources: about 30 MB on this machine (bare node 42 MB, after importing one .ts file 74 MB; grpc-js + proto-loader add about 28 MB), which a core shipped as compiled .js would not carry",
		"run ids are 'run-<pid>-<counter>' strings (Blok uses UUIDs), as in blok-rs",
		"scenarios: inproc, grpc-go, grpc-python3, grpc-rust; embed-python and embed-js are blok-rs only (SPEC) and are not run",
	);
	const dirty = git(REPO, "status", "--porcelain", "--untracked-files=all", "--", path.relative(REPO, HERE));
	if (dirty !== "") {
		notes.push(
			"commit is the blok-bench HEAD; the ts-min sources (benchmarks/cores/ts-min) are not committed at that commit",
		);
	}
	notes.push(...o.extraNotes);
	return notes;
}

type Report = {
	core: string;
	runtime: string;
	machine: string;
	date: string;
	commit: string;
	notes: string[];
	results: ResultRow[];
};

/** Run the whole matrix for the selected scenarios and write the JSON report. */
async function runBench(o: Options): Promise<Report> {
	const notes = baseNotes(o);
	const results: ResultRow[] = [];
	for (const scenario of o.scenarios) {
		let built: Awaited<ReturnType<typeof buildEngine>>;
		try {
			built = await buildEngine(scenario, o);
		} catch (e) {
			console.error(`[ts-min] ${scenario}: SKIPPED: ${errText(e)}`);
			notes.push(`${scenario}: not run: ${errText(e)}`);
			continue;
		}
		notes.push(built.note);
		try {
			for (const cell of cellsFor(scenario)) {
				const { row, errNote } = await runCell(built.engine, scenario, cell, o.quick);
				console.error(
					`[ts-min] ${row.scenario.padEnd(13)} K=${String(row.steps).padEnd(2)} P=${String(row.payload_bytes).padEnd(5)} ${row.mode.padEnd(3)} runs=${String(row.runs).padEnd(5)} err=${row.errors} p50=${row.p50_us.toFixed(3).padStart(9)}us p99=${row.p99_us.toFixed(3).padStart(9)}us mean=${row.mean_us.toFixed(3).padStart(9)}us ${row.throughput_rps.toFixed(1).padStart(10)} rps rss=${row.rss_mb.toFixed(1)}MB`,
				);
				if (errNote !== null) {
					console.error(`[ts-min]   ${errNote}`);
					notes.push(errNote);
				}
				results.push(row);
			}
		} finally {
			built.close();
		}
	}

	const report: Report = {
		core: "ts-min",
		runtime: `node ${process.versions.node}`,
		machine: machine(),
		date: utcNow(),
		commit: git(REPO, "rev-parse", "--short=8", "HEAD") || "unknown",
		notes,
		results,
	};
	mkdirSync(path.dirname(o.out), { recursive: true });
	// Tabs: the repo's Biome format (blok-rs writes 2-space JSON).
	writeFileSync(o.out, `${JSON.stringify(report, null, "\t")}\n`);
	return report;
}

async function main(): Promise<void> {
	const o = parseCli(process.argv.slice(2));
	if (o === null) {
		process.stdout.write(USAGE);
		return;
	}
	const report = await runBench(o);
	console.log(`wrote ${o.out} (${report.results.length} rows)`);
}

main().catch((e: unknown) => {
	console.error(`ts-min: ${errText(e)}`);
	process.exitCode = 1;
});
