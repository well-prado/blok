/** Metric panels that count the app's log lines (`options.source: "logs"`). */

import type { LogCount } from "./api";
import type { Series } from "./promSeries";
import { durationSeconds } from "./timeRange";
import type { DashboardPanel } from "./types";

/** What a panel asks `/logs/count` for; only a `timeseries` asks for a point per step. */
export function logCount(panel: DashboardPanel, q: string, range: { start: number; end: number; step: number }): LogCount {
	const { by, sum, level, app, limit, every } = panel.options ?? {};
	const step = panel.type === "timeseries" ? durationSeconds(every ?? "") || range.step : undefined;
	return { q, by, sum, level, app, limit, step, start: range.start, end: range.end };
}

/** Names each series by its value of `by` alone (`error`), not `{level="error"}`. */
export function nameByValue(series: Series[], by: string | undefined): Series[] {
	return series.map((s) => ({ ...s, name: by ? s.labels[by] || `no ${by}` : "lines" }));
}
