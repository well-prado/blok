/**
 * Print the cross-core comparison tables (markdown) from the harness outputs.
 *
 *   node benchmarks/cores/compare.ts [dir] [--smoke]
 *   bun benchmarks/cores/compare.ts [dir] [--smoke]
 *
 * Reads every `*.json` in `dir` (default: `results/` next to this file).
 * `smoke-*.json` files are skipped, unless `--smoke` is given, which reads ONLY
 * them (to check the harnesses, never to compare cores).
 *
 * Node 24 runs this file directly (type stripping); on older Node add
 * `--experimental-strip-types`.
 */
import { readFileSync, readdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

interface Row {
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
}

interface CoreResult {
	core: string;
	runtime: string;
	machine: string;
	date: string;
	commit: string;
	notes: string[];
	results: Row[];
	file: string;
}

const CORE_ORDER = ["blok-ts", "newblok-go", "blok-rs"];
const SCENARIO_ORDER = ["inproc", "grpc-go", "grpc-python3", "grpc-rust", "grpc-node", "embed-python", "embed-js"];
const ENV_ORDER = ["all", "none"];
const MODE_ORDER = ["seq", "c64"];

function orderBy(order: string[]): (a: string, b: string) => number {
	const rank = (x: string) => {
		const i = order.indexOf(x);
		return i === -1 ? order.length : i;
	};
	return (a, b) => rank(a) - rank(b) || a.localeCompare(b);
}

// --- args ----------------------------------------------------------------------

const here = path.dirname(fileURLToPath(import.meta.url));
const argv = process.argv.slice(2);
const smoke = argv.includes("--smoke");
const dirArg = argv.find((a) => !a.startsWith("--"));
const dir = path.resolve(dirArg ?? path.join(here, "results"));

// --- load ----------------------------------------------------------------------

const files = readdirSync(dir)
	.filter((f) => f.endsWith(".json"))
	.filter((f) => (smoke ? f.startsWith("smoke-") : !f.startsWith("smoke-")))
	.sort();

if (files.length === 0) {
	console.error(`no ${smoke ? "smoke-*" : "result"} .json files in ${dir}`);
	process.exit(1);
}

const cores: CoreResult[] = [];
for (const file of files) {
	const doc = JSON.parse(readFileSync(path.join(dir, file), "utf8")) as Omit<CoreResult, "file">;
	if (typeof doc.core !== "string" || !Array.isArray(doc.results)) {
		console.error(`skipping ${file}: not a harness result (needs "core" and "results")`);
		continue;
	}
	cores.push({ ...doc, notes: Array.isArray(doc.notes) ? doc.notes : [], file });
}
const byCoreOrder = orderBy(CORE_ORDER);
cores.sort((a, b) => byCoreOrder(a.core, b.core));

// --- formatting ----------------------------------------------------------------

function us(x: number): string {
	return x < 100 ? x.toFixed(1) : Math.round(x).toLocaleString("en-US");
}
function rps(x: number): string {
	return x < 100 ? x.toFixed(1) : Math.round(x).toLocaleString("en-US");
}
function mb(x: number): string {
	return x.toFixed(0);
}
/** Markdown table; the first `textCols` columns are left-aligned, the rest (numbers) right-aligned. */
function table(header: string[], rows: string[][], textCols = 2): string {
	const line = (cells: string[]) => `| ${cells.join(" | ")} |`;
	const align = header.map((_, i) => (i < textCols ? "---" : "---:"));
	return [line(header), line(align), ...rows.map(line)].join("\n");
}

const out: string[] = [];
out.push(smoke ? "# Core benchmark (SMOKE runs: not a measurement)" : "# Core benchmark");
out.push("");
out.push(
	table(
		["core", "file", "runtime", "machine", "date", "commit", "rows"],
		cores.map((c) => [c.core, c.file, c.runtime, c.machine, c.date, c.commit, String(c.results.length)]),
		6,
	),
);
const machines = new Set(cores.map((c) => c.machine));
if (machines.size > 1) {
	out.push("");
	out.push(`**Warning:** the files come from different machines (${[...machines].join(" / ")}).`);
}

// --- one table per (steps, payload, mode) --------------------------------------

const key = (r: Row) => `${r.steps}|${r.payload_bytes}|${r.mode}`;
const groups = new Map<string, { steps: number; payload: number; mode: string }>();
for (const c of cores) {
	for (const r of c.results) groups.set(key(r), { steps: r.steps, payload: r.payload_bytes, mode: r.mode });
}
const byMode = orderBy(MODE_ORDER);
const groupList = [...groups.values()].sort(
	(a, b) => a.steps - b.steps || a.payload - b.payload || byMode(a.mode, b.mode),
);

const byScenario = orderBy(SCENARIO_ORDER);
const byEnv = orderBy(ENV_ORDER);

out.push("");
out.push("Latency in µs (p50 / p99), throughput in runs/s, RSS of the core process in MB after the cell.");

for (const g of groupList) {
	const rowsHere = cores.flatMap((c) =>
		c.results.filter((r) => r.steps === g.steps && r.payload_bytes === g.payload && r.mode === g.mode),
	);
	const lines = new Map<string, { scenario: string; env: string }>();
	for (const r of rowsHere) lines.set(`${r.scenario}|${r.env}`, { scenario: r.scenario, env: r.env });
	const lineList = [...lines.values()].sort((a, b) => byScenario(a.scenario, b.scenario) || byEnv(a.env, b.env));

	const header = ["scenario", "env"];
	for (const c of cores) header.push(`${c.core} p50`, `${c.core} p99`, `${c.core} rps`, `${c.core} RSS`);

	const body = lineList.map((l) => {
		const cells = [l.scenario, l.env];
		for (const c of cores) {
			const r = c.results.find(
				(x) =>
					x.scenario === l.scenario &&
					x.env === l.env &&
					x.steps === g.steps &&
					x.payload_bytes === g.payload &&
					x.mode === g.mode,
			);
			if (!r) {
				cells.push("–", "–", "–", "–");
				continue;
			}
			const err = r.errors > 0 ? ` (${r.errors} err)` : "";
			cells.push(`${us(r.p50_us)}${err}`, us(r.p99_us), rps(r.throughput_rps), mb(r.rss_mb));
		}
		return cells;
	});

	out.push("");
	out.push(`## K=${g.steps} steps, P=${g.payload} bytes, ${g.mode}`);
	out.push("");
	out.push(table(header, body));
}

// --- per-step overhead: (p50 at K=10 - p50 at K=1) / 9, seq, P=1024 ------------

const overheadLines = new Map<string, { scenario: string; env: string }>();
for (const c of cores) {
	for (const r of c.results) {
		if (r.mode === "seq" && r.payload_bytes === 1024) {
			overheadLines.set(`${r.scenario}|${r.env}`, { scenario: r.scenario, env: r.env });
		}
	}
}
const overheadRows = [...overheadLines.values()]
	.sort((a, b) => byScenario(a.scenario, b.scenario) || byEnv(a.env, b.env))
	.map((l) => {
		const cells = [l.scenario, l.env];
		for (const c of cores) {
			const pick = (k: number) =>
				c.results.find(
					(r) =>
						r.scenario === l.scenario &&
						r.env === l.env &&
						r.mode === "seq" &&
						r.payload_bytes === 1024 &&
						r.steps === k,
				);
			const k1 = pick(1);
			const k10 = pick(10);
			cells.push(k1 && k10 ? us((k10.p50_us - k1.p50_us) / 9) : "–");
		}
		return cells;
	});

out.push("");
out.push("## Per-step overhead (seq, P=1024)");
out.push("");
out.push("(p50 at K=10 − p50 at K=1) / 9, in µs: the cost of one more step.");
out.push("");
out.push(table(["scenario", "env", ...cores.map((c) => c.core)], overheadRows));

// --- notes ---------------------------------------------------------------------

out.push("");
out.push("## Notes");
for (const c of cores) {
	out.push("");
	out.push(`### ${c.core}`);
	out.push("");
	for (const n of c.notes) out.push(`- ${n}`);
}

console.log(out.join("\n"));
