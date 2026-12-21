/** Relative time ranges (`now-1h`), query steps and refresh intervals. */

const UNITS: Record<string, number> = { s: 1, m: 60, h: 3600, d: 86400, w: 604800, y: 31536000 };

/** Seconds in a duration such as `5m`, `1h`, `30s`; null when it is not one. */
export function durationSeconds(raw: string): number | null {
	const m = raw.trim().match(/^(\d+)(ms|s|m|h|d|w|y)$/);
	if (!m) return null;
	const n = Number(m[1]);
	if (m[2] === "ms") return n / 1000;
	return n * (UNITS[m[2] ?? "s"] ?? 1);
}

/** `now`, `now-1h` or an absolute time (ISO or unix ms) as unix seconds. */
export function resolveTime(raw: string, nowSeconds: number): number {
	const t = raw.trim();
	if (t === "now") return nowSeconds;
	const rel = t.match(/^now-(.+)$/);
	if (rel?.[1]) {
		const secs = durationSeconds(rel[1]);
		if (secs !== null) return nowSeconds - secs;
	}
	if (/^\d+$/.test(t)) return Number(t) / 1000;
	const parsed = Date.parse(t);
	return Number.isNaN(parsed) ? nowSeconds - 3600 : parsed / 1000;
}

/** A step that gives about `points` samples over the range, never under 15s, on a round value. */
export function stepFor(startSeconds: number, endSeconds: number, points = 240): number {
	const raw = Math.max((endSeconds - startSeconds) / points, 15);
	const nice = [15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 21600, 43200, 86400];
	return nice.find((n) => n >= raw) ?? Math.ceil(raw);
}

/** A seconds count as a PromQL duration (`300` → `5m`). */
export function promDuration(seconds: number): string {
	if (seconds % 86400 === 0) return `${seconds / 86400}d`;
	if (seconds % 3600 === 0) return `${seconds / 3600}h`;
	if (seconds % 60 === 0) return `${seconds / 60}m`;
	return `${Math.round(seconds)}s`;
}

export const TIME_PRESETS = [
	{ from: "now-5m", label: "Last 5 minutes" },
	{ from: "now-15m", label: "Last 15 minutes" },
	{ from: "now-1h", label: "Last 1 hour" },
	{ from: "now-6h", label: "Last 6 hours" },
	{ from: "now-24h", label: "Last 24 hours" },
	{ from: "now-7d", label: "Last 7 days" },
] as const;

export const REFRESH_PRESETS = ["off", "5s", "10s", "30s", "1m", "5m"] as const;

/** Milliseconds between refreshes, or false for `off`/empty/invalid. */
export function refreshMs(refresh: string | undefined): number | false {
	if (!refresh || refresh === "off") return false;
	const secs = durationSeconds(refresh);
	return secs && secs > 0 ? secs * 1000 : false;
}
