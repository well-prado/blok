/**
 * Prometheus HTTP API answers (`/__blok/api/metrics/query[_range]`) turned into the
 * series Studio's panels draw.
 */

export type PromSample = [number, string];

export interface PromMatrixItem {
	metric: Record<string, string>;
	values: PromSample[];
}

export interface PromVectorItem {
	metric: Record<string, string>;
	value: PromSample;
}

export type PromData =
	| { resultType: "matrix"; result: PromMatrixItem[] }
	| { resultType: "vector"; result: PromVectorItem[] }
	| { resultType: "scalar"; result: PromSample }
	| { resultType: "string"; result: PromSample };

export interface PromResponse {
	status: "success" | "error";
	data?: PromData;
	errorType?: string;
	error?: string;
	warnings?: string[];
}

export interface Series {
	name: string;
	labels: Record<string, string>;
	/** Unix seconds and value; NaN/Inf samples are dropped. */
	points: Array<[number, number]>;
}

/** Parses a sample value, keeping only finite numbers. */
export function sampleValue(raw: string): number | null {
	const n = Number(raw);
	return Number.isFinite(n) ? n : null;
}

/**
 * Renders a legend template: `{{workflow}} {{status}}` with the series labels. Without a
 * template, the series is named like Prometheus does: `name{a="1", b="2"}`.
 */
export function legendName(labels: Record<string, string>, template?: string): string {
	if (template && template !== "__auto") {
		return template.replace(/\{\{\s*([A-Za-z_][A-Za-z0-9_]*)\s*\}\}/g, (_, key: string) => labels[key] ?? "");
	}
	const { __name__: metricName, ...rest } = labels;
	const pairs = Object.keys(rest)
		.sort()
		.map((k) => `${k}="${rest[k]}"`);
	if (pairs.length === 0) return metricName ?? "value";
	return `${metricName ?? ""}{${pairs.join(", ")}}`;
}

function points(samples: PromSample[]): Array<[number, number]> {
	const out: Array<[number, number]> = [];
	for (const [t, raw] of samples) {
		const v = sampleValue(raw);
		if (v !== null) out.push([t, v]);
	}
	return out;
}

/** Every result type as a list of series (a vector is one point per series). */
export function toSeries(data: PromData | undefined, legend?: string): Series[] {
	if (!data) return [];
	switch (data.resultType) {
		case "matrix":
			return data.result.map((item) => ({
				name: legendName(item.metric, legend),
				labels: item.metric,
				points: points(item.values),
			}));
		case "vector":
			return data.result.map((item) => ({
				name: legendName(item.metric, legend),
				labels: item.metric,
				points: points([item.value]),
			}));
		case "scalar":
			return [{ name: legend || "scalar", labels: {}, points: points([data.result]) }];
		default:
			return [];
	}
}

/**
 * Series merged into rows keyed by timestamp (what Recharts draws): `{ t, s0, s1, ... }`,
 * with the key of each series in `keys`. A missing sample stays undefined (a gap).
 */
export function toRows(series: Series[]): { rows: Array<Record<string, number>>; keys: string[] } {
	const byTime = new Map<number, Record<string, number>>();
	const keys = series.map((_, i) => `s${i}`);
	series.forEach((s, i) => {
		for (const [t, v] of s.points) {
			let row = byTime.get(t);
			if (!row) {
				row = { t };
				byTime.set(t, row);
			}
			row[`s${i}`] = v;
		}
	});
	const rows = [...byTime.values()].sort((a, b) => (a.t ?? 0) - (b.t ?? 0));
	return { rows, keys };
}

/** The last value of each series (what a stat, gauge or bar panel shows). */
export function lastValues(series: Series[]): Array<{ name: string; value: number | null }> {
	return series.map((s) => ({ name: s.name, value: s.points.length ? (s.points[s.points.length - 1]?.[1] ?? null) : null }));
}

/** Table rows from series: one row per series, a column per label plus `Value`. */
export function toTable(series: Series[]): { columns: string[]; rows: Array<Record<string, string | number | null>> } {
	const labelKeys = new Set<string>();
	for (const s of series) for (const k of Object.keys(s.labels)) if (k !== "__name__") labelKeys.add(k);
	const columns = [...labelKeys].sort();
	const rows = series.map((s) => {
		const row: Record<string, string | number | null> = {};
		for (const c of columns) row[c] = s.labels[c] ?? "";
		const last = s.points[s.points.length - 1];
		row.Value = last ? last[1] : null;
		return row;
	});
	return { columns: [...columns, "Value"], rows };
}
