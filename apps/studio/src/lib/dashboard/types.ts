/**
 * The BLOK dashboard format: `dashboards/<name>.json` in an app, validated by
 * `.blok/dashboard.schema.json` (`schemas/v1/dashboard.schema.json`). See
 * `docs/guides/studio-dashboards.md`.
 */

export const PANEL_TYPES = ["timeseries", "stat", "gauge", "table", "bar", "logs", "runs", "text"] as const;
export type PanelType = (typeof PANEL_TYPES)[number];

export interface GridPos {
	/** Column, 0..23 (24 columns, as Grafana). */
	x: number;
	/** Row, in 30px units. */
	y: number;
	/** Width in columns, 1..24. */
	w: number;
	/** Height in 30px units. */
	h: number;
}

export interface PanelQuery {
	/** PromQL for metric panels; the search text for a `logs` panel. */
	expr: string;
	/** `{{label}}` template naming each series. */
	legend?: string;
}

export interface Threshold {
	/** `null` is the base step (from minus infinity). */
	value: number | null;
	/** A CSS color or a Grafana color name (`green`, `red`, `dark-red`...). */
	color: string;
}

export interface PanelOptions {
	/** `logs`: a metric panel counts log lines; its queries are search texts. */
	source?: "logs";
	/** With `source: "logs"`: one series per value of this field or label. */
	by?: string;
	/** With `source: "logs"`: adds up this label's number instead of counting lines. */
	sum?: string;
	/** With `source: "logs"`: the time each point covers (`1h`). */
	every?: string;
	level?: string;
	app?: string;
	workflow?: string;
	status?: string;
	limit?: number;
}

export interface DashboardPanel {
	id: number;
	title: string;
	type: PanelType;
	description?: string;
	queries?: PanelQuery[];
	unit?: string;
	decimals?: number;
	min?: number;
	max?: number;
	noValue?: string;
	thresholds?: Threshold[];
	/** Markdown or plain text for a `text` panel. */
	content?: string;
	options?: PanelOptions;
	grid: GridPos;
}

export interface DashboardVariable {
	name: string;
	type: "query" | "custom" | "interval" | "constant";
	label?: string;
	/** PromQL (or Grafana `label_values(metric, label)`) for a `query` variable. */
	query?: string;
	options?: string[];
	default?: string;
	multi?: boolean;
	includeAll?: boolean;
}

export interface BlokDashboard {
	$schema?: string;
	title: string;
	description?: string;
	refresh?: string;
	time?: { from: string; to: string };
	variables?: DashboardVariable[];
	panels: DashboardPanel[];
}

export interface DashboardSummary {
	name: string;
	title: string;
	panels: number;
	file: string;
	error?: string;
}
