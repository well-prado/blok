/**
 * Grafana dashboard JSON → BLOK dashboard (`dashboards/<name>.json`). A pure function: Studio's
 * "Import Grafana JSON" shows its result, and `blokctl obs import-grafana` runs the same mapping
 * in Rust (crates/blok-cli/src/commands/obs/grafana_import.rs). Both are checked against the
 * fixtures in crates/blok-cli/tests/fixtures/grafana-import/: change them together.
 */

import { resolveOverlaps } from "./dashboard/layout";
import type {
	BlokDashboard,
	DashboardPanel,
	DashboardVariable,
	GridPos,
	PanelOptions,
	PanelQuery,
	PanelType,
	Threshold,
} from "./dashboard/types";

export interface GrafanaImportResult {
	dashboard: BlokDashboard;
	warnings: string[];
}

type Obj = Record<string, unknown>;

export const DASHBOARD_SCHEMA_REF = "../.blok/dashboard.schema.json";
export const FIXED_INTERVAL = "5m";

const TYPE_MAP: Record<string, PanelType> = {
	timeseries: "timeseries",
	graph: "timeseries",
	stat: "stat",
	singlestat: "stat",
	gauge: "gauge",
	table: "table",
	"table-old": "table",
	bargauge: "bar",
	barchart: "bar",
	logs: "logs",
	text: "text",
};

function isObj(v: unknown): v is Obj {
	return typeof v === "object" && v !== null && !Array.isArray(v);
}

function str(v: unknown): string | undefined {
	return typeof v === "string" && v !== "" ? v : undefined;
}

function num(v: unknown): number | undefined {
	return typeof v === "number" && Number.isFinite(v) ? v : undefined;
}

function arr(v: unknown): unknown[] {
	return Array.isArray(v) ? v : [];
}

interface Ctx {
	warnings: string[];
	intervalReplaced: boolean;
}

interface Flat {
	panel: Obj;
	grid: Partial<GridPos> | undefined;
}

function gridOf(panel: Obj, offset: number): Partial<GridPos> | undefined {
	const g = panel.gridPos;
	if (!isObj(g)) return undefined;
	const y = num(g.y);
	return { x: num(g.x), y: y === undefined ? undefined : y + offset, w: num(g.w), h: num(g.h) };
}

/** Panels of a schema ≥ 16 dashboard, rows flattened (a collapsed row's panels pushed in place). */
function flattenPanels(panels: unknown[]): Flat[] {
	const collapsed: Array<{ y: number; height: number }> = [];
	for (const p of panels) {
		if (!isObj(p) || p.type !== "row" || p.collapsed !== true) continue;
		const rowY = isObj(p.gridPos) ? (num(p.gridPos.y) ?? 0) : 0;
		let bottom = rowY + 1;
		for (const child of arr(p.panels)) {
			if (isObj(child) && isObj(child.gridPos)) {
				bottom = Math.max(bottom, (num(child.gridPos.y) ?? 0) + (num(child.gridPos.h) ?? 0));
			}
		}
		collapsed.push({ y: rowY, height: bottom - (rowY + 1) });
	}
	const offset = (y: number) => collapsed.filter((r) => r.y < y).reduce((sum, r) => sum + r.height, 0);
	const out: Flat[] = [];
	for (const p of panels) {
		if (!isObj(p)) continue;
		const y = isObj(p.gridPos) ? (num(p.gridPos.y) ?? 0) : 0;
		if (p.type === "row") {
			for (const child of arr(p.panels)) {
				if (isObj(child)) out.push({ panel: child, grid: gridOf(child, offset(y)) });
			}
			continue;
		}
		out.push({ panel: p, grid: gridOf(p, offset(y)) });
	}
	return out;
}

/** Panels of an old (schema < 16) dashboard: `rows[].panels[]` with a 12-column `span`. */
function flattenLegacyRows(rows: unknown[]): Flat[] {
	const out: Flat[] = [];
	let y = 0;
	for (const row of rows) {
		if (!isObj(row)) continue;
		const rawHeight = typeof row.height === "string" ? Number.parseInt(row.height, 10) : num(row.height);
		const h = rawHeight && rawHeight > 0 ? Math.ceil(rawHeight / 30) : 8;
		let x = 0;
		let used = false;
		for (const p of arr(row.panels)) {
			if (!isObj(p)) continue;
			const w = Math.min(Math.max(Math.round((num(p.span) ?? 6) * 2), 1), 24);
			if (x + w > 24) {
				y += h;
				x = 0;
			}
			out.push({ panel: p, grid: { x, y, w, h } });
			x += w;
			used = true;
		}
		if (used) y += h;
	}
	return out;
}

function replaceIntervals(expr: string, ctx: Ctx): string {
	const out = expr.replace(/\$\{?(__rate_interval|__interval)\}?/g, FIXED_INTERVAL);
	if (out !== expr) ctx.intervalReplaced = true;
	return out;
}

const OR_VECTOR = /^(.*\S)\s+or\s+vector\(\s*(-?[0-9.]+)\s*\)\s*$/s;

function metricQueries(panel: Obj, label: string, ctx: Ctx): { queries: PanelQuery[]; noValue?: string } {
	const queries: PanelQuery[] = [];
	let noValue: string | undefined;
	for (const t of arr(panel.targets)) {
		if (!isObj(t) || t.hide === true) continue;
		const raw = str(t.expr);
		if (!raw) {
			const ref = str(t.refId) ?? "?";
			ctx.warnings.push(`${label}: target ${ref} has no PromQL expression; dropped.`);
			continue;
		}
		let expr = replaceIntervals(raw, ctx);
		const m = expr.match(OR_VECTOR);
		if (m?.[1] && m[2]) {
			expr = m[1];
			noValue = noValue ?? m[2];
		}
		const legend = str(t.legendFormat);
		queries.push(legend && legend !== "__auto" ? { expr, legend } : { expr });
	}
	return { queries, noValue };
}

/** A LogQL target as a Studio logs search: `{app="x", level="error"} |= "text"`. */
function logsQueries(panel: Obj, label: string, ctx: Ctx): { queries: PanelQuery[]; options?: PanelOptions } {
	const target = arr(panel.targets).find((t) => isObj(t) && t.hide !== true && str(t.expr));
	if (!isObj(target)) return { queries: [] };
	const expr = str(target.expr) ?? "";
	const options: PanelOptions = {};
	const selector = expr.match(/^\s*\{([^}]*)\}/);
	let rest = selector ? expr.slice(selector[0].length) : expr;
	for (const m of (selector?.[1] ?? "").matchAll(/([A-Za-z_][A-Za-z0-9_]*)\s*=\s*"([^"]*)"/g)) {
		if (m[1] === "app" || m[1] === "level") options[m[1]] = m[2] ?? "";
	}
	let text = "";
	const filter = rest.match(/\|=\s*"([^"]*)"/);
	if (filter) {
		text = filter[1] ?? "";
		rest = rest.replace(filter[0], "");
	}
	if (rest.trim() !== "") {
		ctx.warnings.push(`${label}: LogQL beyond a label selector and one |= filter was dropped.`);
	}
	return { queries: [{ expr: text }], options: Object.keys(options).length ? options : undefined };
}

function thresholdsOf(panel: Obj, defaults: Obj): Threshold[] | undefined {
	const t = defaults.thresholds;
	if (isObj(t) && Array.isArray(t.steps)) {
		const steps: Threshold[] = [];
		for (const s of t.steps) {
			if (!isObj(s)) continue;
			const color = str(s.color);
			if (color) steps.push({ value: num(s.value) ?? null, color });
		}
		return steps.length ? steps : undefined;
	}
	if (typeof panel.thresholds === "string" && panel.thresholds.trim() !== "") {
		const colors = arr(panel.colors).filter((c): c is string => typeof c === "string");
		const values = panel.thresholds
			.split(",")
			.map((v) => v.trim())
			.filter((v) => v !== "")
			.map(Number)
			.filter((v) => Number.isFinite(v));
		const steps: Threshold[] = [{ value: null, color: colors[0] ?? "green" }];
		values.forEach((v, i) => {
			steps.push({ value: v, color: colors[i + 1] ?? "red" });
		});
		return steps;
	}
	return undefined;
}

function convertPanel(flat: Flat, ctx: Ctx): Omit<DashboardPanel, "id" | "grid"> & { rawId: unknown } {
	const p = flat.panel;
	const grafanaType = str(p.type) ?? "";
	const title = typeof p.title === "string" ? p.title : "";
	const label = `Panel "${title}"`;
	let type = TYPE_MAP[grafanaType];
	const out: Omit<DashboardPanel, "id" | "grid"> & { rawId: unknown } = { rawId: p.id, title, type: "text" };
	const description = str(p.description);
	if (description) out.description = description;
	const defaults = isObj(p.fieldConfig) && isObj(p.fieldConfig.defaults) ? p.fieldConfig.defaults : {};
	if (!type) {
		ctx.warnings.push(`${label}: Grafana type "${grafanaType}" has no Studio equivalent; imported as a text placeholder.`);
		type = "text";
		out.content = `Grafana panel type "${grafanaType}" is not supported in Studio yet; its queries are kept.`;
		const { queries } = metricQueries(p, label, ctx);
		if (queries.length) out.queries = queries;
	} else if (type === "text") {
		const options = isObj(p.options) ? p.options : {};
		out.content = typeof options.content === "string" ? options.content : typeof p.content === "string" ? p.content : "";
	} else if (type === "logs") {
		const { queries, options } = logsQueries(p, label, ctx);
		if (queries.length) out.queries = queries;
		if (options) out.options = options;
	} else {
		const { queries, noValue } = metricQueries(p, label, ctx);
		if (queries.length) out.queries = queries;
		const yaxes = arr(p.yaxes);
		const firstAxis = isObj(yaxes[0]) ? yaxes[0] : {};
		const unit = str(defaults.unit) ?? str(firstAxis.format) ?? str(p.format);
		if (unit) out.unit = unit;
		const decimals = num(defaults.decimals) ?? num(p.decimals);
		if (decimals !== undefined && Number.isInteger(decimals)) out.decimals = decimals;
		const min = num(defaults.min);
		if (min !== undefined) out.min = min;
		const max = num(defaults.max);
		if (max !== undefined) out.max = max;
		const nv = str(defaults.noValue) ?? noValue;
		if (nv !== undefined) out.noValue = nv;
		const thresholds = thresholdsOf(p, defaults);
		if (thresholds) out.thresholds = thresholds;
	}
	out.type = type;
	return out;
}

function convertVariables(templating: unknown, ctx: Ctx): DashboardVariable[] {
	const out: DashboardVariable[] = [];
	const list = isObj(templating) ? arr(templating.list) : [];
	for (const v of list) {
		if (!isObj(v)) continue;
		const name = str(v.name);
		const type = str(v.type) ?? "";
		if (!name || type === "datasource") continue;
		const rawQuery = isObj(v.query) ? str(v.query.query) : str(v.query);
		const current = isObj(v.current) ? v.current.value : undefined;
		const def = typeof current === "string" && current !== "$__all" ? current : undefined;
		const base: DashboardVariable = { name, type: "query" };
		const label = str(v.label);
		if (label) base.label = label;
		if (type === "query") {
			const query = rawQuery ?? str(v.definition);
			if (query) base.query = replaceIntervals(query, ctx);
		} else if (type === "custom" || type === "interval") {
			base.type = type;
			base.options = (rawQuery ?? "")
				.split(",")
				.map((s) => s.trim())
				.filter((s) => s !== "");
			if (def) base.default = def;
		} else if (type === "constant") {
			base.type = "constant";
			base.options = rawQuery ? [rawQuery] : [];
			if (rawQuery) base.default = rawQuery;
		} else {
			ctx.warnings.push(`Variable "${name}" of type "${type}" is not supported; dropped.`);
			continue;
		}
		if (v.multi === true) base.multi = true;
		if (v.includeAll === true) base.includeAll = true;
		out.push(base);
	}
	return out;
}

function assignIds(raw: unknown[]): number[] {
	const used = new Set<number>();
	const ids: Array<number | null> = raw.map((r) => {
		if (typeof r === "number" && Number.isInteger(r) && r > 0 && !used.has(r)) {
			used.add(r);
			return r;
		}
		return null;
	});
	let next = used.size ? Math.max(...used) + 1 : 1;
	return ids.map((id) => {
		if (id !== null) return id;
		const taken = next;
		next += 1;
		return taken;
	});
}

/** Converts a Grafana dashboard (or an API export `{ dashboard: {...} }`). Throws on a non-object. */
export function importGrafana(input: unknown): GrafanaImportResult {
	if (!isObj(input)) throw new Error("A Grafana dashboard is a JSON object.");
	const root = isObj(input.dashboard) ? input.dashboard : input;
	const ctx: Ctx = { warnings: [], intervalReplaced: false };
	const dashboard = { $schema: DASHBOARD_SCHEMA_REF, title: str(root.title) ?? "Imported dashboard" } as BlokDashboard;
	const description = str(root.description);
	if (description) dashboard.description = description;
	const refresh = str(root.refresh);
	if (refresh) dashboard.refresh = refresh;
	if (isObj(root.time) && str(root.time.from) && str(root.time.to)) {
		dashboard.time = { from: root.time.from as string, to: root.time.to as string };
	}
	const variables = convertVariables(root.templating, ctx);
	if (variables.length) dashboard.variables = variables;
	const flat = Array.isArray(root.panels) ? flattenPanels(root.panels) : flattenLegacyRows(arr(root.rows));
	const converted = flat.map((f) => convertPanel(f, ctx));
	const grids = resolveOverlaps(flat.map((f) => f.grid));
	const ids = assignIds(converted.map((c) => c.rawId));
	dashboard.panels = converted.map(({ rawId: _rawId, ...panel }, i) => ({
		id: ids[i] ?? i + 1,
		...panel,
		grid: grids[i] ?? { x: 0, y: 0, w: 12, h: 8 },
	}));
	if (ctx.intervalReplaced) {
		ctx.warnings.push(
			`$__rate_interval and $__interval were replaced by a fixed ${FIXED_INTERVAL}; adjust the range in the queries if the step needs another.`,
		);
	}
	return { dashboard, warnings: ctx.warnings };
}

/** A file name for the converted dashboard: the title in kebab case. */
export function dashboardFileName(title: string): string {
	const slug = title
		.normalize("NFKD")
		.replace(/[\u0300-\u036f]/g, "")
		.toLowerCase()
		.replace(/[^a-z0-9]+/g, "-")
		.replace(/^-+|-+$/g, "");
	return `${slug || "dashboard"}.json`;
}
