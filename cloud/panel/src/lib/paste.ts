// Pasting a JSON object or `.env` lines into a connection or the variables
// fills the fields. Returns null for text that is neither (a plain value).
export function parsePasted(text: string): Record<string, unknown> | null {
	const t = text.trim();
	if (t.startsWith("{")) {
		try {
			const v = JSON.parse(t);
			return v && typeof v === "object" && !Array.isArray(v) ? v : null;
		} catch {
			return null;
		}
	}
	const out: Record<string, string> = {};
	for (const line of t.split(/\r?\n/)) {
		const l = line.trim();
		if (!l || l.startsWith("#")) continue;
		const m = /^(?:export\s+)?([A-Za-z_][A-Za-z0-9_.-]*)\s*=\s*(.*)$/.exec(l);
		if (!m) return null;
		let value = m[2] ?? "";
		const q = value[0];
		if ((q === '"' || q === "'") && value.endsWith(q) && value.length > 1) value = value.slice(1, -1);
		else value = value.replace(/\s+#.*$/, "");
		out[m[1] as string] = value;
	}
	return Object.keys(out).length ? out : null;
}

/** Field names match loosely: apiKey, API_KEY and api-key are the same field. */
export const sameKey = (a: string, b: string) => norm(a) === norm(b);
const norm = (s: string) => s.toLowerCase().replace(/[^a-z0-9]/g, "");

/** Merges pasted pairs into rows of [key, value], matching keys loosely. */
export function fillRows(rows: [string, string][], pasted: Record<string, unknown>): [string, string][] {
	const next = rows.map((r) => [...r] as [string, string]);
	for (const [k, v] of Object.entries(pasted)) {
		if (v !== null && typeof v === "object") continue;
		const row = next.find(([key]) => sameKey(key, k));
		if (row) row[1] = String(v);
		else next.push([k, String(v)]);
	}
	return next.filter(([k, v]) => k || v);
}
