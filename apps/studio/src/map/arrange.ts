import type { WorkflowInfo, WorkflowLink } from "@/api/types";
import { title } from "@/lib/format";
import { split } from "@/lib/names";

export interface MapRow {
	id: string;
	name: string;
	/** The middle of its line, from the top of the map. */
	y: number;
	/** Where its drawing starts and ends. */
	x0: number;
	x1: number;
}

export interface Group {
	path: string;
	name: string;
	x: number;
	y: number;
	w: number;
	h: number;
	column: number;
	rows: MapRow[];
}

export interface Arranged {
	groups: Group[];
	w: number;
	h: number;
	zoom: number;
}

const NAME = 236;
const EDGE = 60;
const ROW = 90;
const GAP = 60;
const MOST_ZOOM = 1.15;
/** Smaller than this the names cannot be read: the map scrolls instead. */
const LEAST_ZOOM = 0.62;

const pathOf = (id: string) => split(id).folders.join("/");

/** The folders in as many columns as show them biggest in a window of `wide` by `high`. */
export function arrange(workflows: WorkflowInfo[], widthOf: (id: string) => number, wide: number, high: number, loose = "Workflows"): Arranged {
	const folders = Map.groupBy(
		workflows.toSorted((a, b) => a.id.localeCompare(b.id)),
		(one) => pathOf(one.id),
	);
	const all = [...folders].sort(([a], [b]) => a.localeCompare(b));
	const options = all.map((_, index) => inColumns(all, index + 1, widthOf, loose));
	const fits = options.map((one) => ({ ...one, zoom: Math.min(MOST_ZOOM, wide / one.w, high / one.h) }));
	const best = fits.reduce<Arranged | null>((top, one) => (!top || one.zoom > top.zoom ? one : top), null);
	if (!best) return { groups: [], w: 0, h: 0, zoom: 1 };
	if (best.zoom >= LEAST_ZOOM) return best;
	const across = options.map((one) => ({ ...one, zoom: Math.min(MOST_ZOOM, wide / one.w) }));
	return across.findLast((one) => one.zoom >= LEAST_ZOOM) ?? { ...(across[0] as Arranged), zoom: LEAST_ZOOM };
}

function inColumns(folders: [string, WorkflowInfo[]][], columns: number, widthOf: (id: string) => number, loose: string): Arranged {
	const heights = Array.from({ length: columns }, () => 0);
	const placed = folders.map(([path, list]) => {
		const column = heights.indexOf(Math.min(...heights));
		const y = heights[column] ?? 0;
		const h = list.length * ROW + 60;
		heights[column] = y + h + GAP;
		return { path, list, column, y, h, w: Math.max(460, ...list.map((one) => NAME + widthOf(one.id) + EDGE)) };
	});
	const widths = heights.map((_, column) => Math.max(0, ...placed.filter((one) => one.column === column).map((one) => one.w)));
	const left = widths.map((_, column) => widths.slice(0, column).reduce((sum, w) => sum + w + GAP, 0));
	const groups = placed.map(({ path, list, column, y, h }): Group => {
		const [x, w] = [left[column] ?? 0, widths[column] ?? 0];
		const rows = list.map((one, index) => ({ id: one.id, name: split(one.id).name, y: y + 100 + index * ROW, x0: x + NAME, x1: x + NAME + widthOf(one.id) }));
		return { path, name: path.split("/").map(title).join(" / ") || loose, x, y, w, h, column, rows };
	});
	return { groups, w: widths.reduce((sum, w) => sum + w + GAP, -GAP), h: Math.max(...heights) - GAP, zoom: 1 };
}

export interface Tie {
	from: string;
	to: string;
	path: string;
	ports: [x: number, y: number][];
}

/** The lines between workflows: out of the first one's panel, into the other's. */
export function ties(links: WorkflowLink[], groups: Group[]): Tie[] {
	const at = new Map(groups.flatMap((group) => group.rows.map((row) => [row.id, { row, group }] as const)));
	const seen = new Set<string>();
	return links.flatMap((link): Tie[] => {
		const [a, b] = [at.get(link.from), at.get(link.to ?? "")];
		const key = `${link.from}>${link.to}`;
		if (!a || !b || a === b || seen.has(key)) return [];
		seen.add(key);
		const [y0, y1] = [a.row.y, b.row.y];
		const right = (group: Group) => group.x + group.w;
		const own = { from: link.from, to: link.to ?? "" };
		if (a.group.column === b.group.column) {
			const x = right(a.group);
			return [{ ...own, path: `M${a.row.x1 + 8} ${y0}L${x} ${y0}C${x + 46} ${y0} ${x + 46} ${y1} ${x} ${y1}L${b.row.x1 + 10} ${y1}`, ports: [[x, y0], [x, y1]] }];
		}
		if (a.group.column < b.group.column) {
			const [x0, x1] = [right(a.group), b.group.x];
			return [{ ...own, path: `M${a.row.x1 + 8} ${y0}L${x0} ${y0}C${x0 + 34} ${y0} ${x1 - 34} ${y1} ${x1} ${y1}`, ports: [[x0, y0], [x1, y1]] }];
		}
		const [x0, x1] = [a.group.x, right(b.group)];
		return [{ ...own, path: `M${x0} ${y0}C${x0 - 34} ${y0} ${x1 + 34} ${y1} ${x1} ${y1}L${b.row.x1 + 10} ${y1}`, ports: [[x0, y0], [x1, y1]] }];
	});
}
