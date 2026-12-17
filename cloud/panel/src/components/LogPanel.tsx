import { type ReactNode, useEffect, useRef } from "react";
import { cn } from "@/lib/utils";

export interface LogRow {
	key: string;
	time?: string;
	text: string;
	color: string;
	level?: { label: string; color: string };
	source?: string;
	highlight?: boolean;
}

/** The dark log panel: a bar on top (tabs or status) and the lines, following the tail. */
export function LogPanel({
	bar,
	rows,
	cursor,
	empty,
	label,
	className,
}: {
	bar: ReactNode;
	rows: LogRow[];
	cursor?: boolean;
	empty?: ReactNode;
	label: string;
	className?: string;
}) {
	const box = useRef<HTMLDivElement>(null);
	const stick = useRef(true);
	useEffect(() => {
		const el = box.current;
		if (el && stick.current) el.scrollTop = el.scrollHeight;
	}, [rows.length]);

	return (
		<section aria-label={label} className={cn("overflow-hidden rounded-2xl bg-log", className)}>
			<div className="flex flex-wrap items-center gap-1.5 border-b border-[#262626] px-2.5 py-2 text-[13px] text-[#a3a3a3]">
				{bar}
			</div>
			<div
				ref={box}
				role="log"
				aria-live="polite"
				tabIndex={0}
				onScroll={(e) => {
					const el = e.currentTarget;
					stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
				}}
				className="max-h-[520px] overflow-auto py-3.5 font-mono text-[13px] leading-[1.8]"
			>
				{rows.map((r) => (
					<div
						key={r.key}
						className="flex gap-4 px-[18px] whitespace-pre"
						style={{ background: r.highlight ? "rgba(248,113,113,.08)" : undefined }}
					>
						{r.time && <span className="flex-none text-[#8a8a8a]">{r.time}</span>}
						{r.level && (
							<span className="w-11 flex-none" style={{ color: r.level.color }}>
								{r.level.label}
							</span>
						)}
						{r.source && <span className="w-11 flex-none text-[#a3a3a3]">{r.source}</span>}
						<span style={{ color: r.color }}>{r.text}</span>
					</div>
				))}
				{rows.length === 0 && empty && <div className="px-[18px] text-[#a3a3a3]">{empty}</div>}
				{cursor && (
					<div aria-hidden="true" className="px-[18px] text-[#7ee2a8]">
						<span className="cursor-blink">▍</span>
					</div>
				)}
			</div>
		</section>
	);
}

/** Colors a build line by what it says (the API sends plain text). */
export function buildColor(text: string) {
	if (text.startsWith("✓")) return "#7ee2a8";
	if (text.startsWith("✗") || /\berror\b/i.test(text)) return "#f87171";
	if (text.startsWith("[image]") || /^Step \d+\/\d+/.test(text)) return "#93c5fd";
	if (/^(Deploy #|Pushed|Uploading|Downloading|blokctl serve)/.test(text)) return "#a3a3a3";
	return "#e5e5e5";
}

export const LEVEL_COLOR: Record<string, string> = {
	error: "#f87171",
	warn: "#fbbf24",
	info: "#7ee2a8",
};
