import type { Point, Series, Span } from "@/api/observe";
import { stepFor } from "@/lib/dashboard/timeRange";
import type { Threshold } from "@/lib/dashboard/types";
import { duration } from "@/lib/format";
import { LOCALE, t } from "@/lib/lang";
import { split } from "@/lib/names";

export interface Drawn {
	name: string;
	color: string;
	points: Point[];
}

const SLOTS = ["var(--c1)", "var(--c2)", "var(--c3)", "var(--c4)"];
/** Past four, colours stop telling lines apart: the rest are quiet, and the pointer names them. */
const REST = "var(--port)";

const STATE: Record<string, string> = { error: "var(--red)", failed: "var(--red)", critical: "var(--red)", warn: "var(--amber)", warning: "var(--amber)", ok: "var(--c1)" };

/** A workflow's id is said by its name. */
const said = (value: string) => (value.startsWith("workflows/") ? split(value).name : value);

/** A series' name: the query's `{{label}}` line, or the values of its labels. */
export function nameOf(labels: Record<string, string>, legend?: string): string {
	if (legend) return legend.replace(/\{\{\s*([\w.]+)\s*\}\}/g, (_, label: string) => said(labels[label] ?? "")).trim() || t("tudo");
	return (
		Object.entries(labels)
			.filter(([name]) => name !== "__name__")
			.map(([, value]) => said(value))
			.join(" ") || t("tudo")
	);
}

/**
 * The lines with their colours. The only one of a state wears its colour; the others take theirs by
 * name, so a line keeps it whatever its place is.
 */
export function paint(series: { labels: Record<string, string>; name: string; points: Point[] }[]): Drawn[] {
	const wears = (labels: Record<string, string>) => STATE[labels.status ?? labels.level ?? labels.severity ?? ""];
	const alone = (color: string) => series.filter((one) => wears(one.labels) === color).length === 1;
	const state = (labels: Record<string, string>) => {
		const color = wears(labels);
		return color && alone(color) ? color : undefined;
	};
	const free = [...new Set(series.filter((one) => !state(one.labels)).map((one) => one.name))].sort();
	const used = new Set(series.map((one) => state(one.labels)).filter(Boolean));
	const slots = SLOTS.filter((slot) => !used.has(slot));
	const only = series.length === 1;
	return series.map(({ labels, name, points }) => ({
		name,
		points,
		color: only && !state(labels) ? "var(--green)" : (state(labels) ?? slots[free.indexOf(name)] ?? REST),
	}));
}

/** A range of minutes as the queries take it. */
export const spanOf = (minutes: number, points = 60): Span => ({ seconds: minutes * 60, step: stepFor(0, minutes * 60, points) });

/** Zero where nothing was counted, so that a quiet hour is seen as one. */
export function filled(points: Point[], span: Span, end: number): Point[] {
	const known = new Map(points.map(([at, value]) => [Math.round(at / span.step), value]));
	const last = Math.round(end / span.step);
	const many = Math.floor(span.seconds / span.step);
	return Array.from({ length: many + 1 }, (_, index) => {
		const key = last - many + index;
		return [key * span.step, known.get(key) ?? 0];
	});
}

const NUMBER = new Intl.NumberFormat(LOCALE, { maximumFractionDigits: 2 });
const SHORT = new Intl.NumberFormat(LOCALE, { notation: "compact", maximumFractionDigits: 1 });
const BYTES = ["B", "KB", "MB", "GB", "TB"];

function bytes(value: number, base: number): string {
	const at = Math.min(BYTES.length - 1, Math.max(0, Math.floor(Math.log(Math.max(Math.abs(value), 1)) / Math.log(base))));
	return `${NUMBER.format(value / base ** at)} ${BYTES[at]}`;
}

/** A value with its unit, by the unit's Grafana name. */
export function unitText(value: number, unit?: string, decimals?: number): string {
	if (!Number.isFinite(value)) return t("sem valor");
	const number = (one: number) => (decimals === undefined ? NUMBER.format(one) : one.toLocaleString(LOCALE, { minimumFractionDigits: decimals, maximumFractionDigits: decimals }));
	switch (unit) {
		case undefined:
		case "":
		case "none":
			return number(value);
		case "short":
			return Math.abs(value) >= 10_000 && decimals === undefined ? SHORT.format(value) : number(value);
		case "percent":
			return `${number(value)}%`;
		case "percentunit":
			return `${number(value * 100)}%`;
		case "s":
			return value === 0 ? "0 s" : duration(value * 1000);
		case "ms":
			return value === 0 ? "0 ms" : duration(value);
		case "µs":
			return value < 1000 ? `${number(value)} µs` : duration(value / 1000);
		case "ns":
			return value < 1e6 ? `${number(value / 1000)} µs` : duration(value / 1e6);
		case "bytes":
			return bytes(value, 1024);
		case "decbytes":
			return bytes(value, 1000);
		case "Bps":
			return `${bytes(value, 1000)}/s`;
		case "reqps":
		case "ops":
			return `${number(value)}/s`;
		default:
			return `${number(value)} ${unit}`;
	}
}

/** The colour of the highest step at or below the value, in the Studio's own. */
export function levelColor(value: number, steps: Threshold[] | undefined): string | undefined {
	const at = steps?.filter((step) => step.value === null || value >= step.value).at(-1);
	const name = at?.color ?? "";
	if (/red/.test(name)) return "var(--rtxt)";
	if (/orange|yellow|amber/.test(name)) return "var(--atxt)";
	if (/green/.test(name)) return "var(--gtxt)";
	return undefined;
}

/** What each series is worth at the end, the biggest first. */
export const ranked = (series: Series[]) =>
	series
		.map((one) => ({ labels: one.labels, value: one.points.at(-1)?.[1] ?? Number.NaN }))
		.filter((one) => Number.isFinite(one.value) && one.value > 0)
		.sort((a, b) => b.value - a.value);

/** `12%` more or less than before, or nothing when there was nothing to compare with. */
export function change(now: number, before: number | undefined): string | undefined {
	if (!before || !Number.isFinite(before) || !Number.isFinite(now)) return undefined;
	const by = Math.round(((now - before) / before) * 100);
	return by === 0 ? t("igual") : `${by > 0 ? "+" : ""}${NUMBER.format(by)}%`;
}
