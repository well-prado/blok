import { GRID_COLUMNS, clampGrid, collides, resolveOverlaps } from "@/lib/dashboard/layout";
import type { BlokDashboard, DashboardPanel, GridPos } from "@/lib/dashboard/types";
import { flat } from "@/blocks/words";

type Tiles = DashboardPanel[];

/** The tiles where they are drawn, in the order they are read. */
export function read(tiles: Tiles): Tiles {
	const places = resolveOverlaps(tiles.map((tile) => tile.grid));
	return tiles.map((tile, index) => ({ ...tile, grid: places[index] ?? clampGrid(tile.grid) })).sort((a, b) => a.grid.y - b.grid.y || a.grid.x - b.grid.x);
}

/** One after the other, as words on a line. */
export function flow(tiles: Tiles): Tiles {
	let x = 0;
	let y = 0;
	let low = 0;
	return tiles.map((tile) => {
		const { w, h } = clampGrid(tile.grid);
		if (x + w > GRID_COLUMNS) {
			x = 0;
			y = low;
		}
		const grid = { x, y, w, h };
		x += w;
		low = Math.max(low, y + h);
		return { ...tile, grid };
	});
}

export function move(tiles: Tiles, index: number, by: -1 | 1): Tiles {
	const next = [...tiles];
	const [one] = next.splice(index, 1);
	if (one) next.splice(index + by, 0, one);
	return flow(next);
}

/** Without one of them: what was under it goes up. */
export function remove(tiles: Tiles, id: number): Tiles {
	const placed: GridPos[] = [];
	return tiles
		.filter((tile) => tile.id !== id)
		.map((tile) => {
			const grid = { ...tile.grid };
			while (grid.y > 0 && !placed.some((one) => collides({ ...grid, y: grid.y - 1 }, one))) grid.y -= 1;
			placed.push(grid);
			return { ...tile, grid };
		});
}

/** Puts a tile back in its place, or a new one beside the last, or under all of them. */
export function put(tiles: Tiles, tile: DashboardPanel): Tiles {
	const old = tiles.find((one) => one.id === tile.id);
	if (old) {
		const next = tiles.map((one) => (one.id === tile.id ? tile : one));
		return old.grid.w === tile.grid.w ? next : flow(next);
	}
	const last = tiles.at(-1)?.grid;
	const beside = last && { ...tile.grid, x: last.x + last.w, y: last.y };
	const fits = beside && beside.x + beside.w <= GRID_COLUMNS && !tiles.some((one) => collides(one.grid, beside));
	return [...tiles, { ...tile, grid: fits ? beside : { ...tile.grid, x: 0, y: Math.max(0, ...tiles.map(({ grid }) => grid.y + grid.h)) } }];
}

export const nextId = (board: BlokDashboard) => Math.max(0, ...board.panels.map(({ id }) => id)) + 1;

/** The file of a panel somebody named: `Vendas do dia` is `vendas-do-dia`. */
export const fileName = (title: string) =>
	flat(title)
		.replace(/[^a-z0-9]+/g, "-")
		.replace(/^-|-$/g, "");
