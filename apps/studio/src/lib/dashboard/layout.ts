/**
 * The dashboard grid: 24 columns, rows of 30px (Grafana's `gridPos`). The same placement runs
 * in `blokctl obs import-grafana` (crates/blok-cli/src/commands/obs/grafana_import.rs): keep the
 * two in step.
 */

import type { GridPos } from "./types";

export const GRID_COLUMNS = 24;
export const ROW_HEIGHT_PX = 30;

/** A position clamped into the grid: width 1..24, x so the panel fits, height and y >= 0/1. */
export function clampGrid(pos: Partial<GridPos> | undefined): GridPos {
	const w = Math.min(Math.max(Math.trunc(pos?.w ?? 12), 1), GRID_COLUMNS);
	const x = Math.min(Math.max(Math.trunc(pos?.x ?? 0), 0), GRID_COLUMNS - w);
	const h = Math.max(Math.trunc(pos?.h ?? 8), 1);
	const y = Math.max(Math.trunc(pos?.y ?? 0), 0);
	return { x, y, w, h };
}

export function collides(a: GridPos, b: GridPos): boolean {
	return a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
}

/**
 * Clamps every position, then places them top to bottom (by y, then x, then input order),
 * pushing a panel that overlaps one already placed below it. Returns the positions in input
 * order.
 */
export function resolveOverlaps(items: Array<Partial<GridPos> | undefined>): GridPos[] {
	const clamped = items.map(clampGrid);
	const order = clamped
		.map((pos, index) => ({ pos, index }))
		.sort((a, b) => a.pos.y - b.pos.y || a.pos.x - b.pos.x || a.index - b.index);
	const placed: GridPos[] = [];
	const out: GridPos[] = new Array(clamped.length);
	for (const { pos, index } of order) {
		const p = { ...pos };
		for (;;) {
			const hits = placed.filter((q) => collides(p, q));
			if (hits.length === 0) break;
			p.y = Math.max(...hits.map((q) => q.y + q.h));
		}
		placed.push(p);
		out[index] = p;
	}
	return out;
}

/** CSS grid placement of a panel. */
export function gridStyle(pos: GridPos): { gridColumn: string; gridRow: string } {
	const g = clampGrid(pos);
	return { gridColumn: `${g.x + 1} / span ${g.w}`, gridRow: `${g.y + 1} / span ${g.h}` };
}

/** The panels in reading order (top to bottom, left to right), for a one-column layout. */
export function readingOrder<T extends { grid: GridPos }>(panels: T[]): T[] {
	return [...panels].sort((a, b) => a.grid.y - b.grid.y || a.grid.x - b.grid.x);
}
