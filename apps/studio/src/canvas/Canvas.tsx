import { type ReactNode, type PointerEvent as ReactPointer, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { duration } from "@/lib/format";
import { isStill } from "@/lib/looks";
import { BlockView, type Face, waitFace } from "./BlockView";
import type { Block, Graph } from "./graph";
import { type Box, bounds, cut, drawn, layout, pointsOf } from "./layout";
import { type Place, beside, samePlace } from "@/edit/change";
import { Icon, cx } from "@/ds";
import { t } from "@/lib/lang";
import { type Play, lookAt, wireAt } from "./play";
import { lineOf, previewOf } from "./preview";
import { type Opened, heightOf, openSize, widthOf } from "./sizes";

export interface Insets {
	top: number;
	right: number;
	bottom: number;
	left: number;
}

interface Camera {
	x: number;
	y: number;
	z: number;
}

const FAR = 0.3;
const NEAR = 2.4;
/** Below this a block cannot be read: a longer workflow shows its start, not all of itself. */
const READABLE = 0.42;

const clamp = (value: number, low: number, high: number) => Math.max(low, Math.min(high, value));

export interface CanvasHandle {
	zoom: (by: number) => void;
	fit: () => void;
}

export interface Sign {
	/** `ghost`: a block somebody still has to take. */
	color: "red" | "amber" | "data" | "ghost";
	text?: string;
	/** The whole message. */
	title?: string;
}

/** What a person may do to the blocks. Without it the canvas only shows. */
export interface Tools {
	onPlace: (place: Place) => void;
	onMove: (id: string, place: Place) => void;
	onMenu: (id: string, at: { x: number; y: number }) => void;
	signs: Map<string, Sign>;
}

interface Spot {
	place: Place;
	x: number;
	y: number;
	end?: boolean;
}

/** How far from a place a block may be let go, on the canvas. */
const CLOSE = 110;

export interface CanvasProps {
	tools?: Tools;
	/** What the blocks say where nobody changes them. */
	signs?: Map<string, Sign>;
	graph: Graph;
	/** A run on the blocks. Without `at` they show its results at rest. */
	play: Play | null;
	at: number | null;
	now: number;
	insets: Insets;
	openId: string | null;
	opened: (block: Block) => Opened;
	onOpen: (id: string | null) => void;
	hovered?: string | null;
	onHover?: (id: string | null) => void;
	onZoom?: (zoom: number) => void;
	handle?: { current: CanvasHandle | null };
	children?: ReactNode;
}

function useSize(element: { current: HTMLElement | null }) {
	const [size, setSize] = useState({ w: 0, h: 0 });
	useLayoutEffect(() => {
		const box = element.current;
		if (!box) return;
		const read = () => setSize({ w: box.clientWidth, h: box.clientHeight });
		read();
		const watch = new ResizeObserver(read);
		watch.observe(box);
		return () => watch.disconnect();
	}, [element]);
	return size;
}

export function Canvas(p: CanvasProps) {
	const { graph, play, at, openId, insets, now } = p;
	const root = useRef<HTMLDivElement>(null);
	const world = useRef<HTMLDivElement>(null);
	const dots = useRef<HTMLDivElement>(null);
	const size = useSize(root);
	const [shownFact, setShownFact] = useState<number | undefined>();
	// biome-ignore lint/correctness/useExhaustiveDependencies: another block starts closed
	useEffect(() => setShownFact(undefined), [openId]);

	const looks = useMemo(() => {
		const line = (step: Block) => lineOf(play?.records.get(step.id));
		return new Map(
			[...graph.blocks.values()].map((block) => {
				const preview = previewOf(block, play?.records.get(block.id));
				return [block.id, { preview, w: widthOf(block, preview), h: heightOf(block, preview, line) }];
			}),
		);
	}, [graph, play]);

	const open = openId ? graph.blocks.get(openId) : undefined;
	const inside = useMemo(() => new Map([...graph.blocks.values()].flatMap((block) => (block.steps ?? []).map((step) => [step.id, block.id] as const))), [graph]);
	/** The block that makes room: a step of a transaction opens in the transaction's place. */
	const placeId = openId && (inside.get(openId) ?? openId);
	const facts = open ? { ...p.opened(open), shown: shownFact } : undefined;
	const openBox = open && facts ? openSize(open, looks.get(open.id)?.preview ?? null, facts) : undefined;
	const rim = placeId === openId ? 0 : 20;
	const [openW, openH] = [openBox && openBox.w + rim, openBox && openBox.h + rim];
	const target = useMemo(
		() =>
			layout(graph, (block) => {
				if (block.id === placeId && openW && openH) return { w: openW, h: openH };
				return looks.get(block.id) ?? { w: 196, h: 64 };
			}),
		[graph, looks, placeId, openW, openH],
	);

	// The boxes and the camera go to their places together, so the wires stay on the blocks.
	const [boxes, setBoxes] = useState(target.boxes);
	const live = useRef({ boxes: target.boxes, camera: null as Camera | null, held: null as Camera | null, frame: 0, last: 0 });
	const { onZoom } = p;

	const aim = useCallback((): Camera => {
		const { w, h } = size;
		const [wide, high] = [w - insets.left - insets.right, h - insets.top - insets.bottom];
		const focus = placeId ? target.boxes.get(placeId) : undefined;
		const middle = insets.top + high / 2;
		if (focus) {
			const z = clamp(Math.min(1.1, wide / (focus.w + 120), high / (focus.h + 40)), FAR, 1.1);
			return { z, x: insets.left + wide / 2 - (focus.x + focus.w / 2) * z, y: middle - (focus.y + focus.h / 2) * z };
		}
		const all = bounds(target.boxes.values());
		// Room for captions above and the path under the start.
		const z = clamp(Math.min(wide / all.w, high / (all.h + 56)), FAR, 1.15);
		const y = middle - (all.y + all.h / 2) * z;
		if (z < READABLE) return { z: READABLE, x: insets.left - all.x * READABLE, y: middle - (all.y + all.h / 2) * READABLE };
		return { z, x: insets.left + wide / 2 - (all.x + all.w / 2) * z, y };
	}, [size, insets.left, insets.right, insets.top, insets.bottom, placeId, target]);

	const paint = useCallback(
		(camera: Camera) => {
			if (world.current) world.current.style.transform = `translate(${camera.x}px, ${camera.y}px) scale(${camera.z})`;
			if (dots.current) {
				dots.current.style.backgroundSize = `${26 * camera.z}px ${26 * camera.z}px`;
				dots.current.style.backgroundPosition = `${camera.x}px ${camera.y}px`;
			}
			onZoom?.(Math.round(camera.z * 100));
		},
		[onZoom],
	);

	const move = useCallback(() => {
		const state = live.current;
		cancelAnimationFrame(state.frame);
		if (!size.w) return;
		const step = (time: number) => {
			const pass = Math.min(0.05, (time - state.last) / 1000);
			state.last = time;
			const share = isStill() || !state.camera ? 1 : 1 - Math.exp(-pass * 10);
			let moving = false;
			const go = (from: number, to: number, near: number) => {
				if (Math.abs(to - from) <= near || share === 1) return to;
				moving = true;
				return from + (to - from) * share;
			};
			const to = state.held ?? aim();
			const from = state.camera ?? to;
			state.camera = { x: go(from.x, to.x, 0.3), y: go(from.y, to.y, 0.3), z: go(from.z, to.z, 0.001) };
			let changed = state.boxes.size !== target.boxes.size;
			const next = new Map<string, Box>();
			for (const [id, box] of target.boxes) {
				const old = state.boxes.get(id) ?? box;
				const one = { x: go(old.x, box.x, 0.3), y: go(old.y, box.y, 0.3), w: go(old.w, box.w, 0.3), h: go(old.h, box.h, 0.3) };
				changed ||= one.x !== old.x || one.y !== old.y || one.w !== old.w || one.h !== old.h || !state.boxes.has(id);
				next.set(id, one);
			}
			if (changed) {
				state.boxes = next;
				setBoxes(next);
			}
			paint(state.camera);
			if (moving) state.frame = requestAnimationFrame(step);
		};
		state.last = performance.now() - 16;
		state.frame = requestAnimationFrame(step);
	}, [aim, paint, size.w, target]);

	// Another block, another size: the camera goes back to choosing by itself.
	// biome-ignore lint/correctness/useExhaustiveDependencies: these are what frees the camera
	useEffect(() => {
		live.current.held = null;
	}, [openId, graph]);
	const first = useRef(true);
	useEffect(() => {
		// A window of another size is not something to watch happen.
		if (first.current && size.w) {
			live.current.camera = null;
			first.current = false;
		}
		move();
		const state = live.current;
		return () => cancelAnimationFrame(state.frame);
	}, [move, size.w]);

	const hold = useCallback(
		(camera: Camera, at_once?: boolean) => {
			live.current.held = camera;
			if (at_once) live.current.camera = camera;
			move();
		},
		[move],
	);
	const zoomAt = useCallback(
		(by: number, x: number, y: number, at_once?: boolean) => {
			const camera = live.current.held ?? live.current.camera;
			if (!camera) return;
			const z = clamp(camera.z * by, FAR, NEAR);
			const share = z / camera.z;
			hold({ z, x: x - (x - camera.x) * share, y: y - (y - camera.y) * share }, at_once);
		},
		[hold],
	);

	useEffect(() => {
		if (!p.handle) return;
		p.handle.current = {
			zoom: (by) => zoomAt(by, size.w / 2, size.h / 2),
			fit: () => {
				live.current.held = null;
				move();
			},
		};
	}, [p.handle, zoomAt, move, size]);

	useEffect(() => {
		const box = root.current;
		if (!box) return;
		const wheel = (event: WheelEvent) => {
			const inside = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-scroll], .scr") : null;
			if (inside && !event.ctrlKey && !event.metaKey && (inside.scrollHeight > inside.clientHeight || inside.scrollWidth > inside.clientWidth)) return;
			event.preventDefault();
			const { left, top } = box.getBoundingClientRect();
			const camera = live.current.camera;
			if (event.ctrlKey || event.metaKey) zoomAt(Math.exp(-event.deltaY * 0.01), event.clientX - left, event.clientY - top, true);
			else if (camera) hold({ ...camera, x: camera.x - event.deltaX, y: camera.y - event.deltaY }, true);
		};
		// React's own wheel listener cannot stop the page from scrolling.
		box.addEventListener("wheel", wheel, { passive: false });
		return () => box.removeEventListener("wheel", wheel);
	}, [hold, zoomAt]);

	const drag = useRef<{ x: number; y: number; camera: Camera; on: boolean; block?: string } | null>(null);
	const [carried, setCarried] = useState<{ id: string; x: number; y: number } | null>(null);
	const pointAt = (event: { clientX: number; clientY: number }, camera: Camera) => {
		const box = root.current?.getBoundingClientRect();
		return { x: (event.clientX - (box?.left ?? 0) - camera.x) / camera.z, y: (event.clientY - (box?.top ?? 0) - camera.y) / camera.z };
	};
	const press = (event: ReactPointer) => {
		if (event.button || !live.current.camera) return;
		const block = p.tools && event.target instanceof Element ? event.target.closest<HTMLElement>("[data-block]")?.dataset.block : undefined;
		drag.current = { x: event.clientX, y: event.clientY, camera: live.current.camera, on: false, block };
	};
	const pull = (event: ReactPointer) => {
		const held = drag.current;
		if (!held) return;
		const [dx, dy] = [event.clientX - held.x, event.clientY - held.y];
		if (!held.on && Math.abs(dx) + Math.abs(dy) <= 4) return;
		if (!held.on) root.current?.setPointerCapture(event.pointerId);
		held.on = true;
		if (held.block) {
			setCarried({ id: held.block, ...pointAt(event, held.camera) });
			return;
		}
		hold({ ...held.camera, x: held.camera.x + dx, y: held.camera.y + dy }, true);
	};
	const drop = (event: ReactPointer) => {
		const held = drag.current;
		drag.current = null;
		if (held?.on && held.block) {
			if (nearest) p.tools?.onMove(held.block, nearest.place);
			setCarried(null);
			return;
		}
		const onCanvas = event.target instanceof Element && !event.target.closest(".node");
		if (held && !held.on && onCanvas && openId) p.onOpen(null);
	};

	const wires = useMemo(() => target.wires.map((wire) => ({ wire, points: pointsOf(wire, boxes, openId) })), [target, boxes, openId]);
	const paths = { base: "", hot: "", back: "", tail: "", backTail: "" };
	const heads: { x: number; y: number; color: string }[] = [];
	for (const { wire, points } of wires) {
		paths.base += drawn(points);
		const { there, back } = wireAt(play, wire, at);
		if (there > 0) paths.hot += drawn(cut(points, 0, there));
		if (there > 0 && there < 1) {
			paths.tail += drawn(cut(points, Math.max(0, there - 0.5), there));
			const [x, y] = cut(points, 0, there).at(-1) ?? [0, 0];
			heads.push({ x, y, color: "var(--green)" });
		}
		if (back > 0) paths.back += drawn(cut(points, 1 - back, 1));
		if (back > 0 && back < 1) {
			paths.backTail += drawn(cut(points, 1 - back, Math.min(1, 1.5 - back)));
			const [x, y] = cut(points, 1 - back, 1)[0] ?? [0, 0];
			heads.push({ x, y, color: "var(--amber)" });
		}
	}

	const spots: Spot[] = [];
	if (p.tools && ![...graph.blocks.values()].some((block) => block.kind === "new")) {
		const add = (spot: Spot) => {
			if (!spots.some((one) => samePlace(one.place, spot.place))) spots.push(spot);
		};
		for (const { wire, points } of wires) {
			const last = points.at(-1);
			if (!wire.place || !last) continue;
			const own = wire.way === "along" ? { x: (points[0]?.[0] ?? 0) + 60, y: wire.y ?? last[1] } : middleOf(points);
			add({ place: wire.place, ...own });
			const { list, index } = beside(wire.to, "before");
			// Past the branches, before what comes after all of them.
			if (list !== wire.place.list) add({ place: { list, index }, x: last[0] - 12, y: last[1] });
		}
		for (const end of target.ends) {
			const from = boxes.get(end.from);
			if (!from || !end.place) continue;
			if (end.way === "flow" && end.label === undefined) add({ place: end.place, x: from.x + from.w + 34, y: from.y + from.h / 2, end: true });
			else add({ place: end.place, x: from.x + from.w / 2, y: from.y + from.h + 34, end: true });
		}
	}
	const nearest = carried ? spots.map((spot) => ({ ...spot, far: Math.hypot(spot.x - carried.x, spot.y - carried.y) })).sort((a, b) => a.far - b.far).find((spot) => spot.far < CLOSE) : undefined;

	const sources = open?.reads ?? [];
	const arcs = open
		? sources.flatMap((id, index) => {
				const from = boxes.get(inside.get(id) ?? id);
				const to = boxes.get(placeId ?? open.id);
				if (!from || !to || from === to) return [];
				const [sx, sy] = [from.x + from.w / 2 + index * 10, from.y - 2];
				const [tx, ty] = [to.x + to.w - 180 + index * 60, to.y - 2];
				const top = Math.min(sy, ty) - 70 - index * 26;
				return [{ id, path: `M${sx} ${sy}C${sx} ${top} ${tx} ${top} ${tx} ${ty}`, ends: [[sx, sy] as const, [tx, ty] as const] }];
			})
		: [];

	const goesOut = useMemo(() => new Set(target.wires.map((wire) => wire.from)), [target]);
	const { onOpen, onHover } = p;
	const hover = useCallback((id: string | null) => onHover?.(id), [onHover]);
	const toggle = useCallback((id: string | null) => onOpen(id), [onOpen]);
	const pressFact = useCallback((index: number) => setShownFact((shown) => (shown === index ? undefined : index)), []);

	const faceOf = (block: Block): Face => {
		const { look, part } = lookAt(play, block.id, at);
		return { block, look, part, preview: looks.get(block.id)?.preview ?? null, note: noteOf(look, play?.records.get(block.id), block) };
	};

	return (
		<div
			ref={root}
			className={carried ? "canvas carrying" : "canvas"}
			onPointerDown={press}
			onPointerMove={pull}
			onPointerUp={drop}
			onPointerCancel={() => {
				drag.current = null;
				setCarried(null);
			}}
			onContextMenu={(event) => {
				const id = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-block]")?.dataset.block : undefined;
				if (!p.tools || !id) return;
				event.preventDefault();
				p.tools.onMenu(id, { x: event.clientX, y: event.clientY });
			}}
		>
			<div ref={dots} aria-hidden="true" className="canvas-dots" />
			<div ref={world} className="world" style={{ visibility: size.w ? "visible" : "hidden" }}>
				<svg className="wires" aria-hidden="true" width={1} height={1}>
					<path d={paths.base} stroke="var(--wire)" strokeWidth={3} />
					<path d={paths.hot} stroke="color-mix(in srgb, var(--green) 70%, var(--wire))" strokeWidth={3} />
					<path d={paths.back} stroke="color-mix(in srgb, var(--amber) 80%, var(--wire))" strokeWidth={3} />
					<path d={paths.tail} stroke="var(--green)" strokeWidth={5} />
					<path d={paths.backTail} stroke="var(--amber)" strokeWidth={5} />
				</svg>
				{wires.map(({ wire, points }) => {
					if (!wire.label || wire.way === "flow" || wire.from === openId) return null;
					const lane = wire.way === "along" ? (wire.y ?? 0) : (points.at(-1)?.[1] ?? 0);
					const from = boxes.get(wire.from);
					return (
						from && (
							<div key={`${wire.from}>${wire.to}:${wire.label}`} className="m cap lane" style={{ left: from.x + from.w / 2 + 12, top: lane - 24 }}>
								{wire.label === t("senão") || wire.label === t("sim") ? wire.label : <span title={wire.label}>{wire.label.slice(0, 24)}</span>}
							</div>
						)
					);
				})}
				{[...graph.blocks.values()].map((block) => {
					const box = boxes.get(block.id);
					if (!box) return null;
					const { look, part } = lookAt(play, block.id, at);
					const record = play?.records.get(block.id);
					const waits = block.kind === "wait" ? waitFace(record?.steps[0]?.untilMs, record?.startMs, now) : undefined;
					const sign = (p.tools?.signs ?? p.signs)?.get(block.id);
					return (
						<div
							key={block.id}
							data-block={p.tools && block.kind !== "start" && block.kind !== "new" && block.id !== placeId ? block.id : undefined}
							className={sign ? `node sign-${sign.color}` : "node"}
							style={{ opacity: carried?.id === block.id ? 0.4 : undefined, transform: `translate(${box.x}px, ${box.y}px)`, width: box.w, height: box.h, zIndex: block.id === placeId ? 5 : 1 }}
						>
							<BlockView
								block={block}
								preview={looks.get(block.id)?.preview ?? null}
								look={look}
								part={part}
								note={noteOf(look, record, block)}
								source={sources.includes(block.id) || (block.steps ?? []).some((step) => sources.includes(step.id))}
								hovered={p.hovered === block.id}
								lines={block.steps?.map((step) => ({ block: step, look: lookAt(play, step.id, at).look, text: lineOf(play?.records.get(step.id)) }))}
								wait={waits}
								opened={block.id === placeId ? facts : undefined}
								inner={block.id === placeId && open && open !== block ? faceOf(open) : undefined}
								hasNext={goesOut.has(block.id)}
								editing={!!p.tools}
								onToggle={toggle}
								onFact={pressFact}
								onHover={hover}
							/>
							{sign?.text && (
								<div className={cx("sign", block.kind === "start" && "sign-low")} title={sign.title}>
									<span className="cut">{sign.text}</span>
								</div>
							)}
						</div>
					);
				})}
				{spots.map((spot) => (
					<button
						key={`${spot.place.list} ${spot.place.index}`}
						type="button"
						className={cx("spot", spot.end && "end", nearest && samePlace(nearest.place, spot.place) && "on")}
						style={{ left: spot.x, top: spot.y }}
						aria-label={t("Pôr um bloco aqui")}
						title={t("Pôr um bloco aqui")}
						onPointerDown={(event) => event.stopPropagation()}
						onClick={() => p.tools?.onPlace(spot.place)}
					>
						<span>
							<Icon name="plus" size={16} />
						</span>
					</button>
				))}
				{carried && (
					<div className="carried pan" aria-hidden="true" style={{ left: carried.x, top: carried.y }}>
						<Icon name={graph.blocks.get(carried.id)?.icon ?? "cube"} />
						{graph.blocks.get(carried.id)?.name}
					</div>
				)}
				<svg className="wires" aria-hidden="true" width={1} height={1} style={{ zIndex: 6 }}>
					{arcs.map((arc) => (
						<path key={arc.id} d={arc.path} stroke="var(--data)" strokeWidth={2} strokeDasharray="1 7" />
					))}
				</svg>
				{arcs.flatMap((arc) => arc.ends.map(([x, y], index) => <span key={`${arc.id}${index}`} className="arc-end" style={{ left: x, top: y }} />))}
				{heads.map((head, index) => (
					// biome-ignore lint/suspicious/noArrayIndexKey: a head is drawn anew each frame
					<span key={index} className="head" style={{ left: head.x, top: head.y, background: head.color }} />
				))}
			</div>
			{p.children}
		</div>
	);
}

function middleOf(points: [x: number, y: number][]) {
	const [x, y] = cut(points, 0, 0.5).at(-1) ?? [0, 0];
	return { x, y };
}

/** A corner has room for one unit: `17 min`. */
const short = (ms: number) => duration(ms).replace(/^(\d+ \S+) \d.*$/, "$1");

function noteOf(look: string, record: { startMs: number; endMs: number; steps: { attempts: number; error?: string }[] } | undefined, block: Block): string | undefined {
	if (!record || block.kind === "transaction") return undefined;
	const tries = Math.max(1, ...record.steps.map((step) => step.attempts));
	if (look === "undone") return t("desfeito");
	if (look === "undo") return t("desfazendo");
	if (look === "fail") return record.steps.some((step) => step.error) ? t("falhou") : t("não desfez");
	if (look === "run") return tries > 1 ? t("tentativa {tries}", { tries }) : undefined;
	return look === "done" || look === "idle" ? short(record.endMs - record.startMs) : undefined;
}
