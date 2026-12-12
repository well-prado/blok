/**
 * Merge the measurement rounds into one result file per core, by median.
 *
 *   node benchmarks/cores/merge-rounds.ts [roundsDir] [outDir]
 *
 * Reads `roundsDir/r<N>/<core>.json` (default `results/rounds`; only folders
 * named `r` + a number, so `r0-noisy` and the like are skipped) and writes
 * `outDir/<core>.json` (default `results/`) in the SPEC format. Every number is
 * the median of the rounds for that cell; `errors` is the sum. Two extra fields
 * show the spread: `p50_min_us` and `p50_max_us` across rounds.
 *
 * Why rounds: one pass per core is at the mercy of whatever else the machine
 * was doing at that minute. The run script rotates the order of the cores in
 * every round, so no core always runs first or last.
 */
import { mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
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
	[extra: string]: unknown;
}

interface CoreResult {
	core: string;
	runtime: string;
	machine: string;
	date: string;
	commit: string;
	notes: string[];
	results: Row[];
}

const here = path.dirname(fileURLToPath(import.meta.url));
const roundsDir = path.resolve(process.argv[2] ?? path.join(here, "results", "rounds"));
const outDir = path.resolve(process.argv[3] ?? path.join(here, "results"));

const rounds = readdirSync(roundsDir, { withFileTypes: true })
	.filter((d) => d.isDirectory() && /^r\d+$/.test(d.name))
	.map((d) => d.name)
	.sort((a, b) => Number(a.slice(1)) - Number(b.slice(1)));
if (rounds.length === 0) throw new Error(`no r<N> round folders in ${roundsDir}`);

const median = (xs: number[]): number => {
	const s = [...xs].sort((a, b) => a - b);
	const mid = Math.floor(s.length / 2);
	const m = s.length % 2 === 1 ? s[mid] : (s[mid - 1] + s[mid]) / 2;
	return Math.round(m * 1000) / 1000;
};

const cellKey = (r: Row) => [r.scenario, r.env, r.steps, r.payload_bytes, r.mode].join("|");

const byCore = new Map<string, { round: string; data: CoreResult }[]>();
for (const round of rounds) {
	for (const file of readdirSync(path.join(roundsDir, round)).filter((f) => f.endsWith(".json"))) {
		const data = JSON.parse(readFileSync(path.join(roundsDir, round, file), "utf8")) as CoreResult;
		const list = byCore.get(data.core) ?? [];
		list.push({ round, data });
		byCore.set(data.core, list);
	}
}

mkdirSync(outDir, { recursive: true });
for (const [core, list] of byCore) {
	const cells = new Map<string, Row[]>();
	for (const { data } of list) {
		for (const row of data.results) {
			const rows = cells.get(cellKey(row)) ?? [];
			rows.push(row);
			cells.set(cellKey(row), rows);
		}
	}
	const results: Row[] = [];
	for (const rows of cells.values()) {
		const first = rows[0];
		const pick = (k: keyof Row) => median(rows.map((r) => Number(r[k])));
		results.push({
			scenario: first.scenario,
			env: first.env,
			steps: first.steps,
			payload_bytes: first.payload_bytes,
			mode: first.mode,
			runs: first.runs,
			errors: rows.reduce((n, r) => n + r.errors, 0),
			p50_us: pick("p50_us"),
			p90_us: pick("p90_us"),
			p99_us: pick("p99_us"),
			max_us: pick("max_us"),
			mean_us: pick("mean_us"),
			throughput_rps: pick("throughput_rps"),
			rss_mb: pick("rss_mb"),
			rounds: rows.length,
			p50_min_us: Math.min(...rows.map((r) => r.p50_us)),
			p50_max_us: Math.max(...rows.map((r) => r.p50_us)),
		});
	}
	const base = list[0].data;
	const merged: CoreResult = {
		...base,
		date: list.map((l) => l.data.date).sort()[0],
		notes: [
			`median of ${list.length} rounds (${list.map((l) => l.round).join(", ")}); the core order was rotated each round; p50_min_us / p50_max_us show the spread`,
			...base.notes,
		],
		results,
	};
	const out = path.join(outDir, `${core}.json`);
	writeFileSync(out, `${JSON.stringify(merged, null, "\t")}\n`);
	console.log(`${core}: ${list.length} rounds, ${results.length} cells -> ${path.relative(process.cwd(), out)}`);
}
