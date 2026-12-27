import { t } from "@/lib/lang";
import type { RunLook } from "./data";

/**
 * A workflow as a word, one letter for each block: how it starts (`h` a request, `c` a clock,
 * `q` a queue), then `b` a step, `d` a decision, `t` a transaction, `w` a wait and `s` a step
 * that repeats or branches out.
 */
export type Shape = string;

export type Fill = "idle" | "start" | "done" | "live" | "fail" | "undone";

const WIDTH: Record<string, number> = { h: 22, c: 20, q: 20, b: 26, d: 20, t: 26, w: 20, s: 28 };

const COLOR: Record<Fill, string> = {
	idle: "var(--mb)",
	start: "var(--green)",
	done: "color-mix(in srgb, var(--green) 55%, var(--mb))",
	live: "var(--green)",
	fail: "var(--red)",
	undone: "var(--amber)",
};

/** The fills of a run that stands at block `at`. */
export function fillsAt(shape: Shape, state: RunLook | undefined, at: number): Fill[] {
	return [...shape].map((_, index) => {
		if (index === 0) return "start";
		if (!state || index > at) return "idle";
		if (index < at) return "done";
		if (state === "run" || state === "wait") return "live";
		return state === "ok" ? "done" : state === "off" ? "idle" : "fail";
	});
}

const GAP = 8;

/** How wide it is drawn at scale 1. */
export const silhouetteWidth = (shape: Shape) => Math.max(1, [...shape].reduce((sum, letter) => sum + (WIDTH[letter] ?? 26) + GAP, -GAP));

function Letter({ letter, x, color }: { letter: string; x: number; color: string }) {
	const fill = { fill: color };
	const line = { fill: "none", stroke: color };
	switch (letter) {
		case "h":
			return (
				<path
					style={fill}
					d={`M${x + 9.5} 4.5a3 3 0 0 1 3 0l7.5 4.3a3 3 0 0 1 1.5 2.6v9.2a3 3 0 0 1-1.5 2.600l-7.5 4.300a3 3 0 0 1-3 0l-7.5-4.300a3 3 0 0 1-1.5-2.600v-9.200a3 3 0 0 1 1.5-2.600z`}
				/>
			);
		case "c":
			return (
				<g style={line}>
					<circle cx={x + 10} cy={16} r={8.5} strokeWidth={3} />
					<path d={`M${x + 10} 12v4l2.5 1.5`} strokeWidth={2} strokeLinecap="round" />
				</g>
			);
		case "q":
			return [6, 13.5, 21].map((y) => <rect key={y} x={x} y={y} width={20} height={5} rx={2} style={fill} />);
		case "d":
			return <rect x={x + 3} y={9} width={14} height={14} rx={3} transform={`rotate(45 ${x + 10} 16)`} style={fill} />;
		case "t":
			return (
				<>
					<rect x={x} y={1} width={26} height={30} rx={6} style={{ fill: "var(--tr)" }} />
					<rect x={x + 3} y={4} width={20} height={11} rx={3} style={fill} />
					<rect x={x + 3} y={17} width={20} height={11} rx={3} style={fill} />
				</>
			);
		case "w":
			return <circle cx={x + 10} cy={16} r={7} strokeWidth={4.5} style={line} />;
		case "s":
			return (
				<>
					<rect x={x + 4} y={3} width={24} height={19} rx={5} opacity={0.5} style={{ fill: "var(--mb)" }} />
					<rect x={x} y={8} width={24} height={18} rx={5} style={fill} />
				</>
			);
		default:
			return <rect x={x} y={6} width={26} height={20} rx={5} style={fill} />;
	}
}

export function Silhouette(p: { shape: Shape; fills?: Fill[]; state?: RunLook; at?: number; scale?: number; label?: string }) {
	const fills = p.fills ?? fillsAt(p.shape, p.state, p.at ?? p.shape.length);
	const scale = p.scale ?? 1;
	let x = 0;
	const blocks = [...p.shape].map((letter, index) => {
		const at = x;
		x += (WIDTH[letter] ?? 26) + GAP;
		return { letter, at, index, fill: fills[index] ?? "idle" };
	});
	const width = silhouetteWidth(p.shape);
	return (
		<svg
			role="img"
			aria-label={p.label ?? t("Caminho do workflow")}
			width={width * scale}
			height={32 * scale}
			viewBox={`0 0 ${width} 32`}
			style={{ flex: "none", maxWidth: "100%", display: "block" }}
		>
			{blocks.map(({ letter, at, index, fill }) => (
				<g key={index} style={{ animationDelay: `${index * 140}ms` }}>
					{index > 0 && <path d={`M${at - 8} 16h8`} strokeWidth={2} stroke={fill === "idle" ? "var(--wire)" : "var(--green)"} />}
					<Letter letter={letter} x={at} color={COLOR[fill]} />
				</g>
			))}
		</svg>
	);
}
