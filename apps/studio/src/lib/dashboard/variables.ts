/** Dashboard variables in queries: `$name`, `${name}`, `[[name]]` and the built-in intervals. */

import type { DashboardVariable } from "./types";

export const ALL_VALUE = "$__all";

/** The value a variable has before the user picks one. */
export function initialValue(v: DashboardVariable): string[] {
	if (v.default !== undefined) return [v.default];
	if (v.includeAll) return [ALL_VALUE];
	const first = v.options?.[0];
	return first !== undefined ? [first] : [];
}

function render(values: string[]): string {
	if (values.includes(ALL_VALUE)) return ".*";
	if (values.length === 1) return values[0] ?? "";
	return `(${values.join("|")})`;
}

/**
 * Replaces the variables in a query. `$__interval` and `$__rate_interval` take the step (at
 * least 4 times the step for the rate interval, as Grafana), `$__range` the range.
 */
export function interpolate(
	expr: string,
	values: Record<string, string[]>,
	builtins: { step: string; rateInterval: string; range: string },
): string {
	let out = expr
		.replace(/\$\{?__rate_interval\}?/g, builtins.rateInterval)
		.replace(/\$\{?__interval\}?/g, builtins.step)
		.replace(/\$\{?__range\}?/g, builtins.range);
	const names = Object.keys(values).sort((a, b) => b.length - a.length);
	for (const name of names) {
		const value = render(values[name] ?? []);
		const esc = name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
		out = out
			.replace(new RegExp(`\\$\\{${esc}(?::[^}]*)?\\}`, "g"), value)
			.replace(new RegExp(`\\[\\[${esc}\\]\\]`, "g"), value)
			.replace(new RegExp(`\\$${esc}(?![A-Za-z0-9_])`, "g"), value);
	}
	return out;
}

/**
 * A `query` variable's options come from an instant query. Grafana's
 * `label_values(metric, label)` becomes `sum by (label) (metric)`, inside the supported
 * PromQL subset; `label_values(label)` without a metric has no query (null).
 */
export function variableQuery(v: DashboardVariable): { expr: string; label: string | null } | null {
	const q = v.query?.trim();
	if (!q) return null;
	const lv = q.match(/^label_values\(\s*(.+?)\s*,\s*([A-Za-z_][A-Za-z0-9_]*)\s*\)$/);
	if (lv?.[1] && lv[2]) return { expr: `sum by (${lv[2]}) (${lv[1]})`, label: lv[2] };
	if (/^label_values\(/.test(q)) return null;
	return { expr: q, label: null };
}
