import { t } from "@/lib/lang";
import { Link, type LinkProps } from "@tanstack/react-router";
import { Fragment, type ReactNode } from "react";
import { Mark, Mono, type Tone, cx, tone } from "./basics";
import { Silhouette, type Shape } from "./Silhouette";

export type RunLook = "ok" | "run" | "wait" | "retry" | "undone" | "fail" | "stuck" | "off";

const LOOK: Record<RunLook, [mark: Tone, text: Tone, word: string]> = {
	ok: ["green", "t1", t("Concluída")],
	run: ["green", "t1", t("Rodando")],
	wait: ["port", "t1", t("Esperando")],
	retry: ["red", "t1", t("Tentando")],
	undone: ["amber", "atxt", t("Desfeita")],
	fail: ["red", "rtxt", t("Falhou")],
	stuck: ["red", "rtxt", t("Presa")],
	off: ["port", "t3", t("Parada")],
};

export function Status({ look, children }: { look: RunLook; children?: ReactNode }) {
	const [mark, text, word] = LOOK[look];
	return (
		<span className="status" style={{ color: tone(text) }}>
			<Mark color={mark} live={look === "run" || look === "retry"} />
			{children ?? word}
		</span>
	);
}

export function Panel({ title, right, children }: { title?: ReactNode; right?: ReactNode; children?: ReactNode }) {
	return (
		<section className="gp" style={{ borderRadius: 20, overflow: "hidden" }}>
			{title && (
				<div className="panel-top">
					<h2>{title}</h2>
					<div style={{ display: "flex", alignItems: "center", gap: 8 }}>{right}</div>
				</div>
			)}
			{children}
		</section>
	);
}

export interface Column {
	name: ReactNode;
	/** A track of the grid: `140px`, `minmax(0, 1fr)`. */
	width: string;
	align?: "left" | "right";
	sort?: "ascending" | "descending";
}

export interface Row {
	key: string;
	cells: ReactNode[];
	selected?: boolean;
	onPick?: () => void;
	link?: Pick<LinkProps, "to" | "params" | "search">;
	/** What an open row shows, under it. */
	below?: ReactNode;
}

export function Table({ label, columns, rows, minWidth }: { label: string; columns: Column[]; rows: Row[]; minWidth?: number }) {
	const grid = { gridTemplateColumns: columns.map((column) => column.width).join(" ") };
	const line = (cells: ReactNode[], role: "cell" | "columnheader") =>
		cells.map((cell, index) => (
			// biome-ignore lint/suspicious/noArrayIndexKey: a cell is its column
			<span key={index} role={role} aria-sort={role === "columnheader" ? columns[index]?.sort : undefined} className="cut" style={{ textAlign: columns[index]?.align ?? "left" }}>
				{cell}
			</span>
		));
	return (
		<div className="scr" style={{ overflowX: "auto" }}>
			<div role="table" aria-label={label} style={{ minWidth }}>
				<div role="row" className="tr th" style={grid}>
					{line(
						columns.map((column) => column.name),
						"columnheader",
					)}
				</div>
				{rows.map((row) => {
					const shared = { role: "row", className: cx("tr", row.selected && "on"), style: grid };
					return row.link ? (
						<Link key={row.key} {...row.link} {...shared}>
							{line(row.cells, "cell")}
						</Link>
					) : (
						<Fragment key={row.key}>
							<div
								{...shared}
								className={cx(shared.className, row.onPick && "pick")}
								tabIndex={row.onPick ? 0 : undefined}
								aria-selected={row.onPick ? !!row.selected : undefined}
								onClick={row.onPick}
								onKeyDown={row.onPick && ((event) => event.key === "Enter" && event.target === event.currentTarget && row.onPick?.())}
							>
								{line(row.cells, "cell")}
							</div>
							{row.below}
						</Fragment>
					);
				})}
			</div>
		</div>
	);
}

export function KeyValue({ label, children }: { label: ReactNode; children?: ReactNode }) {
	return (
		<div className="tr" style={{ gridTemplateColumns: "minmax(0, 1fr) auto", minHeight: 52 }}>
			<span style={{ color: "var(--t2)" }}>{label}</span>
			<span style={{ display: "flex", alignItems: "center", gap: 10 }}>{children}</span>
		</div>
	);
}

export interface CodeLine {
	text: string;
	active?: boolean;
	/** The line with the error. */
	wrong?: boolean;
	change?: "+" | "-";
}

/** Text with its line numbers. A JSON key is quieter than its value. */
export function Code({ lines, first = 1 }: { lines: CodeLine[]; first?: number }) {
	return (
		<div className="m scr code-box" data-scroll>
			{lines.map((line, index) => {
				const [, key = "", value = line.text] = /^(\s*"(?:[^"\\]|\\.)*":\s?)(.*)$/.exec(line.text) ?? [];
				return (
					<div
						// biome-ignore lint/suspicious/noArrayIndexKey: a line is its number
						key={index}
						data-line={first + index}
						className={cx("ln", line.active && "on", line.wrong && "bad", line.change === "+" && "add", line.change === "-" && "del")}
					>
						<span className="ln-no">{line.change ?? first + index}</span>
						<span style={{ color: "var(--t2)" }}>{key}</span>
						<span>{value}</span>
					</div>
				);
			})}
		</div>
	);
}

export function Empty({ shape = "hbb", at, state, title, action, scale = 2 }: { shape?: Shape; at?: number; state?: RunLook; title: string; action?: ReactNode; scale?: number }) {
	return (
		<div className="empty-box">
			<Silhouette shape={shape} at={at} state={state} scale={scale} />
			<p style={scale < 2 ? { fontSize: 14, lineHeight: "20px", fontWeight: 400 } : undefined}>{title}</p>
			{action}
		</div>
	);
}

export interface Span {
	id: string;
	name: string;
	service: string;
	depth: number;
	color: Tone;
	/** In percent of the whole. */
	start: number;
	width: number;
	time: string;
}

export function Trace({ spans }: { spans: Span[] }) {
	return (
		<div>
			{spans.map((span) => (
				<div key={span.id} className="tr span-row">
					<span className="cut" style={{ display: "flex", alignItems: "center", gap: 10, paddingLeft: span.depth * 18 }}>
						<Mark color={span.color} />
						<span className="cut">{span.name}</span>
						<span style={{ color: "var(--t3)" }}>{span.service}</span>
					</span>
					<span style={{ position: "relative", height: 14 }}>
						<span className="span-bar" style={{ left: `${span.start}%`, width: `max(3px, ${span.width}%)`, background: tone(span.color) }} />
					</span>
					<span style={{ textAlign: "right" }}>
						<Mono color="t3">{span.time}</Mono>
					</span>
				</div>
			))}
		</div>
	);
}
