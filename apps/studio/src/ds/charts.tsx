import { LOCALE, t } from "@/lib/lang";
import { type KeyboardEvent, type PointerEvent, type ReactNode, type RefObject, useId, useLayoutEffect, useRef, useState } from "react";

/** A line of a chart: points are `[unix seconds, value]`. */
export interface ChartLine {
	name: string;
	color: string;
	points: [at: number, value: number][];
}

const HOUR = new Intl.DateTimeFormat(LOCALE, { hour: "2-digit", minute: "2-digit" });
const DAY = new Intl.DateTimeFormat(LOCALE, { day: "numeric", month: "short" });
const FULL = new Intl.DateTimeFormat(LOCALE, { day: "numeric", month: "short", hour: "2-digit", minute: "2-digit" });

const clean = (text: string) => text.replaceAll(" de ", " ").replaceAll(".", "");
export const chartTime = (at: number, wide: boolean) => clean((wide ? DAY : HOUR).format(at * 1000));
const chartMoment = (at: number) => clean(FULL.format(at * 1000));

function useWidth(): [RefObject<HTMLDivElement | null>, number] {
	const box = useRef<HTMLDivElement>(null);
	const [width, setWidth] = useState(0);
	useLayoutEffect(() => {
		const pane = box.current;
		if (!pane) return;
		const read = () => setWidth(pane.clientWidth);
		read();
		const watch = new ResizeObserver(read);
		watch.observe(pane);
		return () => watch.disconnect();
	}, []);
	return [box, width];
}

/** A round number at or above the highest value, so that the lines of the grid say something. */
export function roof(highest: number): number {
	if (!(highest > 0)) return 1;
	const power = 10 ** Math.floor(Math.log10(highest));
	return ([1, 1.5, 2, 3, 4, 5, 6, 8, 10].find((step) => step * power >= highest * 0.999) ?? 10) * power;
}

/** A smooth line through every point that never goes past one (monotone cubic). */
export function curve(points: [number, number][]): string {
	const [first, ...rest] = points;
	if (!first) return "";
	const slopes = rest.map(([x, y], index) => {
		const [x0, y0] = points[index] ?? first;
		return (y - y0) / (x - x0 || 1);
	});
	const lean = points.map((_, index) => {
		const before = slopes[index - 1] ?? slopes[index] ?? 0;
		const after = slopes[index] ?? before;
		return before * after <= 0 ? 0 : (2 * before * after) / (before + after);
	});
	let path = `M${first[0].toFixed(1)} ${first[1].toFixed(1)}`;
	rest.forEach(([x, y], index) => {
		const [x0, y0] = points[index] ?? first;
		const third = (x - x0) / 3;
		path += `C${(x0 + third).toFixed(1)} ${(y0 + (lean[index] ?? 0) * third).toFixed(1)} ${(x - third).toFixed(1)} ${(y - (lean[index + 1] ?? 0) * third).toFixed(1)} ${x.toFixed(1)} ${y.toFixed(1)}`;
	});
	return path;
}

/** The points as runs with no hole between them. */
function pieces(points: [number, number][], step: number): [number, number][][] {
	const all: [number, number][][] = [];
	for (const one of points) {
		const last = all.at(-1);
		if (last && one[0] - (last.at(-1)?.[0] ?? 0) <= step * 1.5) last.push(one);
		else all.push([one]);
	}
	return all;
}

function Tip({ x, width, children }: { x: number; width: number; children: ReactNode }) {
	const right = x > width / 2;
	return (
		<div className="pan chart-tip" style={right ? { right: width - x + 12 } : { left: x + 12 }}>
			{children}
		</div>
	);
}

/** Moves the place that is read, with the pointer or the arrows. */
function usePlaces(times: number[], toTime: (x: number) => number) {
	const [at, setAt] = useState<number | null>(null);
	const near = (time: number) => times.reduce((best, one, index) => (Math.abs(one - time) < Math.abs((times[best] ?? 0) - time) ? index : best), 0);
	return {
		at: at === null || at >= times.length ? null : at,
		handlers: {
			onPointerMove: (event: PointerEvent) => times.length && setAt(near(toTime(event.clientX - event.currentTarget.getBoundingClientRect().left))),
			onPointerLeave: () => setAt(null),
			onBlur: () => setAt(null),
			onKeyDown: (event: KeyboardEvent) => {
				if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
				event.preventDefault();
				const step = event.key === "ArrowRight" ? 1 : -1;
				setAt(Math.max(0, Math.min(times.length - 1, (at ?? (step > 0 ? -1 : times.length)) + step)));
			},
		},
	};
}

const PAD = 10;

/** Values over time. The pointer reads every line at the nearest point. */
export function Lines(p: { label: string; lines: ChartLine[]; start: number; end: number; step: number; height?: number; format?: (value: number) => string; limit?: number }) {
	const [box, width] = useWidth();
	const height = p.height ?? 240;
	const format = p.format ?? String;
	const top = roof(Math.max(0, p.limit ?? 0, ...p.lines.flatMap((line) => line.points.map(([, value]) => value))));
	const x = (at: number) => ((at - p.start) / (p.end - p.start || 1)) * width;
	const y = (value: number) => height - 2 - (Math.max(0, value) / top) * (height - PAD - 2);
	const times = [...new Set(p.lines.flatMap((line) => line.points.map(([at]) => at)))].sort((a, b) => a - b);
	const { at, handlers } = usePlaces(times, (px) => p.start + (px / (width || 1)) * (p.end - p.start));
	const time = at === null ? undefined : times[at];
	const wide = p.end - p.start > 2 * 86_400;
	const marks = width < 480 ? 3 : 5;
	return (
		<div className="chart">
			<div ref={box} className="chart-box" style={{ height }} role="img" aria-label={p.label} tabIndex={0} {...handlers}>
				{width > 0 && (
					<svg aria-hidden="true" width={width} height={height}>
						{[1, 0.5].map((part) => (
							<g key={part}>
								<path className="chart-grid" d={`M0 ${y(top * part)}H${width}`} />
								<text className="chart-say" x={0} y={y(top * part) + 14}>
									{format(top * part)}
								</text>
							</g>
						))}
						<path className="chart-grid" d={`M0 ${y(0)}H${width}`} />
						{p.limit !== undefined && <path className="chart-limit" d={`M0 ${y(p.limit)}H${width}`} />}
						{p.lines.map((line) => pieces(line.points, p.step).map((piece) => {
							const [first] = piece;
							const drawn = piece.map(([when, value]): [number, number] => [x(when), y(value)]);
							return first && (
								<g key={`${line.name}:${first[0]}`} style={{ stroke: line.color, fill: line.color }}>
									{piece.length === 1 ? <circle cx={x(first[0])} cy={y(first[1])} r={2.5} stroke="none" /> : <path className="chart-line" d={curve(drawn)} />}
								</g>
							);
						}))}
						{time !== undefined && (
							<>
								<path className="chart-hair" d={`M${x(time)} 0V${height}`} />
								{p.lines.map((line) => {
									const value = line.points.find(([when]) => when === time)?.[1];
									return value !== undefined && <circle key={line.name} className="chart-dot" cx={x(time)} cy={y(value)} r={5} style={{ fill: line.color }} />;
								})}
							</>
						)}
					</svg>
				)}
				{time !== undefined && (
					<Tip x={x(time)} width={width}>
						<span className="chart-when">{chartMoment(time)}</span>
						{p.lines
							.flatMap((line) => {
								const value = line.points.find(([when]) => when === time)?.[1];
								return value === undefined ? [] : [{ ...line, value }];
							})
							.sort((a, b) => b.value - a.value)
							.slice(0, 8)
							.map((line) => (
								<span key={line.name} className="chart-row">
									<i style={{ background: line.color }} />
									<b className="m">{format(line.value)}</b>
									{p.lines.length > 1 && <span className="cut">{line.name}</span>}
								</span>
							))}
					</Tip>
				)}
			</div>
			<div className="chart-axis m" aria-hidden="true">
				{Array.from({ length: marks }, (_, index) => (
					<span key={index}>{index === marks - 1 ? t("agora") : chartTime(p.start + ((p.end - p.start) * index) / (marks - 1), wide)}</span>
				))}
			</div>
			{p.lines.length > 1 && <Legend lines={p.lines} />}
		</div>
	);
}

/** Names the lines with a colour of their own; the pointer names the rest. */
function Legend({ lines }: { lines: ChartLine[] }) {
	const named = lines.filter((line) => line.color !== "var(--port)");
	const rest = lines.length - named.length;
	return (
		<div className="chart-names">
			{named.map((line) => (
				<span key={line.name} className="chart-row">
					<i style={{ background: line.color }} />
					<span className="cut">{line.name}</span>
				</span>
			))}
			{rest > 0 && (
				<span className="chart-row">
					<i style={{ background: "var(--port)" }} />
					{named.length ? t("mais {rest}", { rest }) : t("{rest} linhas", { rest })}
				</span>
			)}
		</div>
	);
}

export interface Bar {
	at: number;
	value: number;
	/** How much of it went wrong. */
	bad?: number;
}

/** How many of something in each stretch of time. */
export function Columns(p: { label: string; bars: Bar[]; height?: number; say: (bar: Bar) => string; onPick?: (bar: Bar) => void }) {
	const [at, setAt] = useState<number | null>(null);
	const [box, width] = useWidth();
	const id = useId();
	const height = p.height ?? 52;
	const top = Math.max(1, ...p.bars.map((bar) => bar.value));
	const read = at === null ? undefined : p.bars[at];
	return (
		<div ref={box} className="chart-columns" role="group" aria-label={p.label} style={{ height }} onPointerLeave={() => setAt(null)}>
			{p.bars.map((bar, index) => {
				const tall = bar.value ? Math.max(4, (bar.value / top) * height) : 2;
				return (
					<button
						key={bar.at}
						type="button"
						aria-label={`${chartMoment(bar.at)}: ${p.say(bar)}`}
						aria-describedby={at === index ? id : undefined}
						className={bar.bad ? "bad" : undefined}
						onPointerEnter={() => setAt(index)}
						onFocus={() => setAt(index)}
						onBlur={() => setAt(null)}
						onClick={() => p.onPick?.(bar)}
						style={{ cursor: p.onPick ? "pointer" : "default" }}
					>
						<span style={{ height: tall }} />
					</button>
				);
			})}
			{read && at !== null && (
				<Tip x={((at + 0.5) / p.bars.length) * width} width={width}>
					<span id={id} className="chart-when">
						{chartMoment(read.at)}
					</span>
					<span>{p.say(read)}</span>
				</Tip>
			)}
		</div>
	);
}

export interface RankRow {
	key: string;
	name: ReactNode;
	value: number;
	text: string;
	title?: string;
}

/** The first of a list, each with a bar as long as its value. */
export function Rank({ rows }: { rows: RankRow[] }) {
	const top = Math.max(...rows.map((row) => row.value), 0) || 1;
	return (
		<div>
			{rows.map((row) => (
				<div key={row.key} className="tr rank" title={row.title}>
					<span className="cut">{row.name}</span>
					<span className="rank-bar">
						<span style={{ width: `${Math.max(1, (row.value / top) * 100)}%` }} />
					</span>
					<span className="m" style={{ textAlign: "right", fontSize: 13, color: "var(--t2)" }}>
						{row.text}
					</span>
				</div>
			))}
		</div>
	);
}

/** One number and, under it, what it is next to. */
export function Stat({ name, value, note, color }: { name?: ReactNode; value: ReactNode; note?: ReactNode; color?: string }) {
	return (
		<div className="stat">
			{name && <span className="stat-name">{name}</span>}
			<span className="m stat-value" style={{ color }}>
				{value}
			</span>
			{note && <span className="stat-note">{note}</span>}
		</div>
	);
}

/** Half a ring, filled up to the value. */
export function Gauge({ part, text, color, label }: { part: number; text: string; color?: string; label: string }) {
	const long = Math.PI * 70;
	return (
		<div className="gauge" role="img" aria-label={`${label}: ${text}`}>
			<svg aria-hidden="true" viewBox="0 0 160 86">
				<path d="M10 80a70 70 0 0 1 140 0" stroke="var(--card2)" />
				<path d="M10 80a70 70 0 0 1 140 0" stroke={color ?? "var(--green)"} strokeDasharray={`${Math.max(0, Math.min(1, part)) * long} ${long}`} />
			</svg>
			<span className="m">{text}</span>
		</div>
	);
}
