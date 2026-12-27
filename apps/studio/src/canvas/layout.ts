import { type Place, beside } from "@/edit/change";
import type { Block, Graph, Item, Sequence } from "./graph";

export interface Box {
	x: number;
	y: number;
	w: number;
	h: number;
}

export interface Wire {
	from: string;
	to: string;
	/**
	 * `drop` leaves a decision from below. `along` too, and runs beside the branches down at `y` until
	 * `x`, since no block stands in that lane.
	 */
	way: "flow" | "drop" | "along";
	x?: number;
	y?: number;
	label?: string;
	/** Where a block dropped on this wire goes, by the block it leaves. */
	place?: Place;
}

export interface Layout {
	boxes: Map<string, Box>;
	wires: Wire[];
	/** What nothing comes after yet. */
	ends: Omit<Wire, "to">[];
}

export const GAP = 46;
const LANE_GAP = 56;

type Size = (block: Block) => { w: number; h: number };

interface Extent {
	w: number;
	/** How far it goes above and below the middle line. */
	up: number;
	down: number;
}

/** Room above a block for its caption. */
const caption = (block: Block) => (block.kind === "transaction" || block.kind === "decision" || block.when ? 28 : 0);

/** The end of something, where the next wire starts. */
type End = Omit<Wire, "to">;

/** Puts the blocks on the canvas, left to right, the middle of the first line at `y = 0`. */
export function layout(graph: Graph, size: Size): Layout {
	const boxes = new Map<string, Box>();
	const wires: Wire[] = [];
	const known = new Map<Item | Sequence, Extent>();

	const ofBlock = (block: Block): Extent => {
		const { w, h } = size(block);
		return { w, up: h / 2 + caption(block), down: h / 2 + (block.kind === "start" ? 30 : 0) };
	};

	const measure = (item: Item): Extent => {
		const before = known.get(item);
		if (before) return before;
		let extent: Extent;
		if (item.type === "block") extent = ofBlock(item.block);
		else {
			const lanes = item.lanes.map((lane) => measureAll(lane.items));
			const wide = Math.max(0, ...lanes.map((lane) => lane.w));
			if (item.block) {
				const own = ofBlock(item.block);
				const first = lanes[0] ?? { w: 0, up: 0, down: 0 };
				const rest = lanes.slice(1).reduce((sum, lane) => sum + LANE_GAP + lane.up + lane.down, 0);
				extent = { w: own.w + (wide ? GAP + wide : 0), up: Math.max(own.up, first.up), down: Math.max(own.down, first.down) + rest };
			} else {
				const high = lanes.reduce((sum, lane) => sum + lane.up + lane.down, 0) + LANE_GAP * Math.max(0, lanes.length - 1);
				extent = { w: wide, up: high / 2, down: high / 2 };
			}
		}
		known.set(item, extent);
		return extent;
	};

	const measureAll = (items: Sequence): Extent => {
		const before = known.get(items);
		if (before) return before;
		const all = items.map(measure);
		const extent = {
			w: all.reduce((sum, one) => sum + one.w, 0) + GAP * Math.max(0, all.length - 1),
			up: Math.max(0, ...all.map((one) => one.up)),
			down: Math.max(0, ...all.map((one) => one.down)),
		};
		known.set(items, extent);
		return extent;
	};

	const put = (block: Block, x: number, y: number) => {
		const { w, h } = size(block);
		boxes.set(block.id, { x, y: y - h / 2, w, h });
	};
	const join = (ends: End[], to: string) => {
		for (const end of ends) wires.push({ ...end, to });
	};

	const placeAll = (items: Sequence, x: number, y: number, ends: End[]): End[] => {
		for (const item of items) {
			ends = place(item, x, y, ends);
			x += measure(item).w + GAP;
		}
		return ends;
	};

	const place = (item: Item, x: number, y: number, ends: End[]): End[] => {
		const extent = measure(item);
		if (item.type === "block") {
			put(item.block, x, y);
			join(ends, item.block.id);
			return item.block.kind === "fail" ? [] : [{ from: item.block.id, way: "flow", place: beside(item.block.id, "after") }];
		}
		if (!item.block) {
			let top = y - extent.up;
			return item.lanes.flatMap((lane) => {
				const own = measureAll(lane.items);
				const middle = top + own.up;
				top = middle + own.down + LANE_GAP;
				return placeAll(lane.items, x + (extent.w - own.w) / 2, middle, ends);
			});
		}
		const { block, lanes } = item;
		const own = ofBlock(block);
		put(block, x, y);
		join(ends, block.id);
		const inside = x + own.w + GAP;
		const out: End[] = [];
		let bottom = y + Math.max(own.down, measureAll(lanes[0]?.items ?? []).down);
		lanes.forEach((lane, index) => {
			const place = lane.list === undefined ? beside(block.id, "after") : { list: lane.list, index: 0 };
			if (index === 0) {
				out.push(...placeAll(lane.items, inside, y, [{ from: block.id, way: "flow", label: lane.label, place }]));
				return;
			}
			const high = measureAll(lane.items);
			const middle = bottom + LANE_GAP + high.up;
			bottom = middle + high.down;
			if (lane.items.length) out.push(...placeAll(lane.items, inside, middle, [{ from: block.id, way: "drop", label: lane.label, place }]));
			else out.push({ from: block.id, way: "along", x: x + extent.w, y: middle, label: lane.label, place });
		});
		return out;
	};

	// What starts the workflow, one under the other.
	const sizes = graph.starts.map(ofBlock);
	const high = sizes.reduce((sum, one) => sum + one.up + one.down, 0) + 20 * (sizes.length - 1);
	let top = -high / 2 + (sizes.length === 1 ? 15 : 0);
	let wide = 0;
	const ends = graph.starts.map((block, index): End => {
		const one = sizes[index] as Extent;
		put(block, 0, top + one.up);
		top += one.up + one.down + 20;
		wide = Math.max(wide, one.w);
		return { from: block.id, way: "flow", place: { list: "/steps", index: 0 } };
	});
	return { boxes, wires, ends: placeAll(graph.items, wide + GAP, 0, ends) };
}

/** Everything the blocks take, for the camera. */
export function bounds(boxes: Iterable<Box>): Box {
	let [x0, y0, x1, y1] = [Number.POSITIVE_INFINITY, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, Number.NEGATIVE_INFINITY];
	for (const box of boxes) {
		x0 = Math.min(x0, box.x);
		y0 = Math.min(y0, box.y);
		x1 = Math.max(x1, box.x + box.w);
		y1 = Math.max(y1, box.y + box.h);
	}
	return Number.isFinite(x0) ? { x: x0, y: y0, w: x1 - x0, h: y1 - y0 } : { x: 0, y: 0, w: 1, h: 1 };
}

export type Point = [x: number, y: number];

const CURVE = 24;

function curve(x0: number, y0: number, x1: number, y1: number): Point[] {
	const pull = Math.max(22, Math.abs(x1 - x0) * 0.5);
	return Array.from({ length: CURVE + 1 }, (_, index): Point => {
		const t = index / CURVE;
		const u = 1 - t;
		return [
			u * u * u * x0 + 3 * u * u * t * (x0 + pull) + 3 * u * t * t * (x1 - pull) + t * t * t * x1,
			u * u * u * y0 + 3 * u * u * t * y0 + 3 * u * t * t * y1 + t * t * t * y1,
		];
	});
}

/** Down, a round corner, then to the right. */
function elbow(x: number, y: number, toX: number, toY: number): Point[] {
	const r = Math.min(22, Math.abs(toY - y), Math.abs(toX - x));
	const points: Point[] = [
		[x, y],
		[x, toY - r],
	];
	for (let index = 1; index <= 8; index++) {
		const angle = ((index / 8) * Math.PI) / 2;
		points.push([x + r - r * Math.cos(angle), toY - r + r * Math.sin(angle)]);
	}
	points.push([toX, toY]);
	return points;
}

/** The points of a wire. An open decision is a card, and its wires leave from the side. */
export function pointsOf(wire: Wire, boxes: Map<string, Box>, openId?: string | null): Point[] {
	const a = boxes.get(wire.from);
	const b = boxes.get(wire.to);
	if (!a || !b) return [];
	const [x1, y1] = [b.x, b.y + b.h / 2];
	const side = openId === wire.from;
	if (wire.way === "flow") return curve(a.x + a.w, a.y + a.h / 2, x1, y1);
	const down = (toX: number, toY: number) =>
		side ? curve(a.x + a.w, a.y + a.h / 2, toX, toY) : elbow(a.x + a.w / 2, a.y + a.h, toX, toY);
	if (wire.way === "drop") return down(x1, y1);
	const [laneX, laneY] = [wire.x ?? x1, wire.y ?? y1];
	const turn = side ? a.x + a.w + GAP : laneX;
	return [...down(turn, laneY), ...curve(laneX, laneY, x1, y1)];
}

/** The part of a line between two shares of its length. */
export function cut(points: Point[], from: number, to: number): Point[] {
	if (points.length < 2) return points;
	const lengths = [0];
	for (let index = 1; index < points.length; index++) {
		const [a, b] = [points[index - 1] as Point, points[index] as Point];
		lengths.push((lengths[index - 1] ?? 0) + Math.hypot(b[0] - a[0], b[1] - a[1]));
	}
	const whole = lengths.at(-1) || 1;
	const at = (share: number): Point => {
		const length = Math.max(0, Math.min(1, share)) * whole;
		let index = 1;
		while (index < lengths.length - 1 && (lengths[index] ?? 0) < length) index++;
		const [a, b] = [points[index - 1] as Point, points[index] as Point];
		const [la, lb] = [lengths[index - 1] ?? 0, lengths[index] ?? 0];
		const part = (length - la) / (lb - la || 1);
		return [a[0] + (b[0] - a[0]) * part, a[1] + (b[1] - a[1]) * part];
	};
	const inside = points.filter((_, index) => (lengths[index] ?? 0) > from * whole && (lengths[index] ?? 0) < to * whole);
	return [at(from), ...inside, at(to)];
}

export const drawn = (points: Point[]) => (points.length ? `M${points.map(([x, y]) => `${x.toFixed(1)} ${y.toFixed(1)}`).join("L")}` : "");
