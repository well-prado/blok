/** Units, decimals and thresholds of dashboard panels (Grafana unit ids). */

import type { Threshold } from "./types";

const BYTES_IEC = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
const BYTES_SI = ["B", "kB", "MB", "GB", "TB", "PB"];
const SHORT = ["", "K", "Mil", "Bil", "Tri"];

function fixed(value: number, decimals: number | undefined, auto = 2): string {
	if (decimals !== undefined) return value.toFixed(decimals);
	if (Number.isInteger(value)) return String(value);
	const abs = Math.abs(value);
	const places = abs >= 100 ? 0 : abs >= 10 ? 1 : abs >= 1 ? auto : 3;
	return String(Number(value.toFixed(places)));
}

function scaled(value: number, steps: string[], base: number, decimals?: number, space = true): string {
	let v = value;
	let i = 0;
	while (Math.abs(v) >= base && i < steps.length - 1) {
		v /= base;
		i += 1;
	}
	const suffix = steps[i] ?? "";
	return `${fixed(v, decimals)}${suffix && space ? " " : ""}${suffix}`;
}

/** Durations from a value in `unit` (ns, µs, ms, s) to the largest unit that keeps it >= 1. */
function duration(value: number, unitSeconds: number, decimals?: number): string {
	const seconds = value * unitSeconds;
	const abs = Math.abs(seconds);
	if (abs === 0) return `0 ${unitSeconds >= 1 ? "s" : unitSeconds >= 1e-3 ? "ms" : "µs"}`;
	if (abs < 1e-6) return `${fixed(seconds * 1e9, decimals)} ns`;
	if (abs < 1e-3) return `${fixed(seconds * 1e6, decimals)} µs`;
	if (abs < 1) return `${fixed(seconds * 1e3, decimals)} ms`;
	if (abs < 60) return `${fixed(seconds, decimals)} s`;
	if (abs < 3600) return `${fixed(seconds / 60, decimals)} min`;
	if (abs < 86400) return `${fixed(seconds / 3600, decimals)} hour`;
	return `${fixed(seconds / 86400, decimals)} day`;
}

/** A value formatted in a Grafana unit id; an unknown unit is a suffix. */
export function formatValue(value: number | null | undefined, unit?: string, decimals?: number): string {
	if (value === null || value === undefined || Number.isNaN(value)) return "No data";
	switch (unit ?? "short") {
		case "none":
			return fixed(value, decimals);
		case "short":
			return scaled(value, SHORT, 1000, decimals, false);
		case "percent":
			return `${fixed(value, decimals)}%`;
		case "percentunit":
			return `${fixed(value * 100, decimals)}%`;
		case "ns":
			return duration(value, 1e-9, decimals);
		case "µs":
		case "us":
			return duration(value, 1e-6, decimals);
		case "ms":
			return duration(value, 1e-3, decimals);
		case "s":
			return duration(value, 1, decimals);
		case "bytes":
			return scaled(value, BYTES_IEC, 1024, decimals);
		case "decbytes":
			return scaled(value, BYTES_SI, 1000, decimals);
		case "reqps":
			return `${scaled(value, SHORT, 1000, decimals, false)} req/s`;
		case "ops":
			return `${scaled(value, SHORT, 1000, decimals, false)} ops/s`;
		case "rps":
			return `${scaled(value, SHORT, 1000, decimals, false)} rd/s`;
		case "wps":
			return `${scaled(value, SHORT, 1000, decimals, false)} wr/s`;
		case "bps":
			return `${scaled(value, ["b/s", "kb/s", "Mb/s", "Gb/s", "Tb/s"], 1000, decimals)}`;
		case "Bps":
			return `${scaled(value, ["B/s", "kB/s", "MB/s", "GB/s", "TB/s"], 1000, decimals)}`;
		default:
			return `${fixed(value, decimals)} ${unit}`;
	}
}

const NAMED: Record<string, string> = {
	green: "#0aac23",
	red: "#eb6263",
	yellow: "#d28e05",
	orange: "#e76624",
	blue: "#338ced",
	purple: "#9887ef",
	text: "var(--color-ink)",
	transparent: "transparent",
};

/** A Grafana color name (`dark-red`, `semi-dark-green`, `light-blue`) or any CSS color. */
export function resolveColor(color: string): string {
	const base = color.replace(/^(super-light|light|semi-dark|dark)-/, "");
	return NAMED[base] ?? color;
}

/** The threshold step a value falls in: the last step whose value is <= it (null = base). */
export function thresholdColor(value: number | null | undefined, thresholds?: Threshold[]): string | undefined {
	if (!thresholds || thresholds.length === 0) return undefined;
	const sorted = [...thresholds].sort((a, b) => (a.value ?? Number.NEGATIVE_INFINITY) - (b.value ?? Number.NEGATIVE_INFINITY));
	let picked = sorted[0];
	if (value !== null && value !== undefined) {
		for (const step of sorted) {
			if (step.value === null || value >= step.value) picked = step;
		}
	}
	return picked ? resolveColor(picked.color) : undefined;
}

/** The gauge's range: explicit min/max, else 0..1 or 0..100 by unit, else up to the highest threshold or value. */
export function gaugeRange(
	value: number | null,
	opts: { unit?: string; min?: number; max?: number; thresholds?: Threshold[] },
): [number, number] {
	const min = opts.min ?? 0;
	if (opts.max !== undefined) return [min, opts.max];
	if (opts.unit === "percentunit") return [min, 1];
	if (opts.unit === "percent") return [min, 100];
	const top = Math.max(...(opts.thresholds ?? []).map((t) => t.value ?? 0), value ?? 0, 0);
	return [min, top > 0 ? top * 1.2 : 1];
}

/** Categorical series colors (validated for the dark surface), in fixed order. */
export const SERIES_COLORS = ["#338ced", "#e76624", "#00a888", "#d28e05", "#e24d8b", "#0aac23", "#9887ef", "#eb6263"];

export function seriesColor(index: number): string {
	return SERIES_COLORS[index % SERIES_COLORS.length] ?? "#338ced";
}
