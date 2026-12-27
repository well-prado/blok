import type { CodeLine } from "@/ds";

/** The lines each value takes in `JSON.stringify(value, null, 2)`, by its JSON pointer. */
export function linesOf(value: unknown): Map<string, { first: number; last: number }> {
	const found = new Map<string, { first: number; last: number }>();
	const go = (one: unknown, at: string, first: number): number => {
		let line = first;
		if (typeof one === "object" && one !== null) {
			const inside = Object.entries(one).filter(([, value]) => value !== undefined);
			for (const [key, value] of inside) line = go(value, `${at}/${key.replaceAll("~", "~0").replaceAll("/", "~1")}`, line + 1);
			if (inside.length) line++;
		}
		found.set(at, { first, last: line });
		return line;
	};
	go(value, "", 1);
	return found;
}

const MOST = 1500;

/** What changed between two texts, with a few equal lines around it. */
export function diff(old: string, now: string, around = 2): CodeLine[] {
	const [a, b] = [old.split("\n"), now.split("\n")];
	let start = 0;
	while (start < a.length && start < b.length && a[start] === b[start]) start++;
	let end = 0;
	while (end < a.length - start && end < b.length - start && a[a.length - 1 - end] === b[b.length - 1 - end]) end++;
	const [left, right] = [a.slice(start, a.length - end), b.slice(start, b.length - end)];
	const middle: CodeLine[] = [];
	if (left.length * right.length > MOST * MOST) {
		middle.push(...left.map((text) => ({ text, change: "-" as const })), ...right.map((text) => ({ text, change: "+" as const })));
	} else {
		// The longest run of lines both have, the usual way.
		const table = Array.from({ length: left.length + 1 }, () => new Uint16Array(right.length + 1));
		for (let i = left.length - 1; i >= 0; i--) {
			for (let j = right.length - 1; j >= 0; j--) {
				const row = table[i] as Uint16Array;
				const next = table[i + 1] as Uint16Array;
				row[j] = left[i] === right[j] ? (next[j + 1] ?? 0) + 1 : Math.max(next[j] ?? 0, row[j + 1] ?? 0);
			}
		}
		let [i, j] = [0, 0];
		while (i < left.length || j < right.length) {
			if (i < left.length && j < right.length && left[i] === right[j]) {
				middle.push({ text: left[i] ?? "" });
				i++;
				j++;
			} else if (i < left.length && (j >= right.length || (table[i + 1]?.[j] ?? 0) >= (table[i]?.[j + 1] ?? 0))) middle.push({ text: left[i++] ?? "", change: "-" });
			else middle.push({ text: right[j++] ?? "", change: "+" });
		}
	}
	const all: CodeLine[] = [...a.slice(0, start).map((text) => ({ text })), ...middle, ...a.slice(a.length - end).map((text) => ({ text }))];
	return all.filter((_, index) => all.slice(Math.max(0, index - around), index + around + 1).some((line) => line.change));
}
