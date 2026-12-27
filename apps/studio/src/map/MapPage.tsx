import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { queries } from "@/api/hooks";
import { type Known, useKnown } from "@/api/known";
import type { RunRow, WorkflowInfo } from "@/api/types";
import { drawRun, isOpen, shapeOf } from "@/canvas/silhouette";
import { Button, Empty, type Fill, Mark, Panel, type Shape, Silhouette, Skeleton, cx, silhouetteWidth } from "@/ds";
import { title } from "@/lib/format";
import { split } from "@/lib/names";
import { lookOf } from "@/lib/triggers";
import { newsOf } from "@/shell/news";
import { Header, Page, Trouble } from "@/shell/Page";
import { usePhone } from "@/shell/phone";
import { arrange, ties } from "./arrange";

const SCALE = 1.6;
/** A longer workflow is drawn smaller, not cut. */
const WIDEST = 620;
/** With this many workflows the longest ones leave room for more columns. */
const MANY = 60;
const NARROW = 260;
const TOP = 76;
const SIDE = 48;
const NONE: RunRow[] = [];

interface Drawn {
	shape: Shape;
	fills?: Fill[];
	scale: number;
	/** The run that just went by, to be watched once. */
	passed?: string;
	news?: string;
}

/** What each workflow does now: the run it has open, or the one that went wrong last. */
function shownOf(id: string, runs: RunRow[], stuck: RunRow[], news: ReturnType<typeof newsOf>) {
	const own = runs.filter((run) => run.workflow === id);
	const last = own.find((run) => !isOpen(run.status));
	const held = stuck.find((run) => run.workflow === id);
	const bad = held ?? (news.get(id) === "failed" ? last : undefined);
	return { shown: own.find((run) => isOpen(run.status)) ?? bad, last, held, bad };
}

/** The workflows whose blocks the map must read: the ones with a run drawn over them. The others are drawn from the list, so an app of hundreds asks for a few (BLOK-593). */
export function toRead(workflows: WorkflowInfo[], runs: RunRow[], stuck: RunRow[]): string[] {
	const news = newsOf(runs, stuck);
	return workflows.filter((one) => one.shape === undefined || shownOf(one.id, runs, stuck, news).shown?.path).map((one) => one.id);
}

export function drawAll(workflows: WorkflowInfo[], known: Map<string, Known>, runs: RunRow[], stuck: RunRow[], since: number): Map<string, Drawn> {
	const news = newsOf(runs, stuck);
	return new Map(
		workflows.map((info) => {
			const { shown, last, held, bad } = shownOf(info.id, runs, stuck, news);
			const entries = known.get(info.id)?.entries;
			const drawn = shown?.path ? drawRun(info, entries, shown.status, shown.path) : { shape: shapeOf(info, entries), fills: undefined };
			return [
				info.id,
				{
					...drawn,
					scale: Math.min(SCALE, (workflows.length > MANY ? NARROW : WIDEST) / silhouetteWidth(drawn.shape)),
					passed: !shown && last && last.startedAtMs > since ? last.id : undefined,
					news: held ? "presa" : bad ? "falhou" : undefined,
				},
			];
		}),
	);
}

export function MapPage() {
	const map = useQuery(queries.map());
	const stuck = useQuery(queries.runs({ status: "stuck", limit: 100, include: "path" }, 15_000)).data?.runs;
	const runs = useQuery(queries.runs({ limit: 100, include: "path" }, 3_000)).data?.runs;
	const phone = usePhone();
	const workflows = map.data?.workflows;
	const wanted = useMemo(() => toRead(workflows ?? [], runs ?? NONE, stuck ?? NONE), [workflows, runs, stuck]);
	const known = useKnown(wanted);
	const ready = !!workflows?.every((one) => one.shape !== undefined || known.get(one.id)?.entries);
	// A workflow whose blocks do not come holds nobody back for long.
	const [late, setLate] = useState(false);
	useEffect(() => {
		const due = setTimeout(() => setLate(true), 1500);
		return () => clearTimeout(due);
	}, []);
	return (
		<Page label="Mapa">
			{map.isError && !workflows ? (
				<>
					<Header title="Mapa" />
					<Trouble error={map.error} retry={map.refetch} />
				</>
			) : !workflows || !(ready || late) ? (
				<>
					<Header title="Mapa" />
					<Loading />
				</>
			) : workflows.length ? (
				<>
					{phone ? <Groups workflows={workflows} known={known} runs={runs ?? NONE} stuck={stuck ?? NONE} /> : <Board workflows={workflows} links={map.data?.links ?? []} known={known} runs={runs ?? NONE} stuck={stuck ?? NONE} />}
					<Header title="Mapa" />
				</>
			) : (
				<>
					<Header title="Mapa" />
					<div className="page-mid">
						<Empty shape="hbbt" title="Nenhum workflow ainda" />
					</div>
				</>
			)}
		</Page>
	);
}

function Board({ workflows, links, known, runs, stuck }: { workflows: WorkflowInfo[]; links: Parameters<typeof ties>[0]; known: Map<string, Known>; runs: RunRow[]; stuck: RunRow[] }) {
	const box = useRef<HTMLDivElement>(null);
	const [size, setSize] = useState({ w: 0, h: 0 });
	const [since] = useState(() => Date.now());
	const [near, setNear] = useState<string | null>(null);
	const go = useNavigate();
	useLayoutEffect(() => {
		const pane = box.current;
		if (!pane) return;
		const read = () => setSize({ w: pane.clientWidth, h: pane.clientHeight });
		read();
		const watch = new ResizeObserver(read);
		watch.observe(pane);
		return () => watch.disconnect();
	}, []);

	const drawn = useMemo(() => drawAll(workflows, known, runs, stuck, since), [workflows, known, runs, stuck, since]);
	const failing = [...drawn.values()].filter((one) => one.news).length;
	// The notice of what fails sits at the bottom: the last row stays above it.
	const foot = failing ? 96 : 40;
	const widths = [...drawn].map(([id, one]) => `${id} ${Math.round(silhouetteWidth(one.shape) * one.scale)}`).join("\n");
	const placed = useMemo(() => {
		const width = new Map(widths.split("\n").map((line) => [line.slice(0, line.lastIndexOf(" ")), Number(line.slice(line.lastIndexOf(" ") + 1))]));
		return arrange(workflows, (id) => width.get(id) ?? 0, size.w - SIDE * 2, size.h - TOP - foot);
	}, [workflows, widths, size, foot]);
	const lines = useMemo(() => ties(links, placed.groups), [links, placed]);
	const { zoom } = placed;
	const [w, h] = [placed.w * zoom, placed.h * zoom];
	const left = Math.max(SIDE, (size.w - w) / 2);
	const top = TOP + Math.max(0, (size.h - TOP - foot - h) / 2);
	const lit = (from: string, to: string) => near === from || near === to;
	const beside = new Set([near, ...lines.filter((line) => lit(line.from, line.to)).flatMap((line) => [line.from, line.to])]);
	return (
		<>
			<div ref={box} className="map scr">
				{size.w > 0 && (
					<div style={{ position: "relative", width: left + w + SIDE, height: top + h + foot, boxSizing: "border-box" }}>
						<div className="world" style={{ transform: `translate(${left}px, ${top}px) scale(${zoom})` }}>
							{placed.groups.map((group) => (
								<section key={group.path} aria-label={group.name} className="gp map-group" style={{ left: group.x, top: group.y, width: group.w, height: group.h }}>
									<h2 className="cut">{group.name}</h2>
								</section>
							))}
							<svg className="wires" aria-hidden="true" width={1} height={1}>
								{lines.map((line) => {
									const on = lit(line.from, line.to);
									return <path key={`${line.from}>${line.to}`} d={line.path} stroke={on ? "var(--green)" : "var(--port)"} strokeWidth={on ? 3 : 2} strokeDasharray={on ? undefined : "1 7"} />;
								})}
							</svg>
							{placed.groups.flatMap((group) =>
								group.rows.map((row) => {
									const one = drawn.get(row.id);
									const info = known.get(row.id)?.info ?? workflows.find((workflow) => workflow.id === row.id);
									if (!one || !info) return null;
									return (
										<div key={row.id} className={cx("mr", near && !beside.has(row.id) && "fr")}>
											<Link
												to="/w/$"
												params={{ _splat: row.id }}
												className="hit map-row"
												aria-label={row.name}
												title={info.description ?? undefined}
												onPointerEnter={() => setNear(row.id)}
												onPointerLeave={() => setNear(null)}
												onFocus={() => setNear(row.id)}
												onBlur={() => setNear(null)}
												style={{ left: group.x + 12, top: row.y - 38, width: group.w - 24 }}
											/>
											<div className="map-name" style={{ left: group.x + 24, top: row.y - 20 }}>
												<div className="cut">{row.name}</div>
												<div className="m cut" style={{ color: `var(--${one.news ? "rtxt" : "t3"})` }}>
													{one.news ?? (info.paused ? "pausado" : lookOf(info.triggers[0]).short)}
												</div>
											</div>
											<div key={one.passed} className={cx("map-shape", one.passed && "pass")} style={{ left: row.x0, top: row.y - 16 * one.scale }}>
												<Silhouette shape={one.shape} fills={one.fills} scale={one.scale} label={`Caminho de ${row.name}`} />
											</div>
										</div>
									);
								}),
							)}
							{lines.flatMap((line) =>
								line.ports.map(([x, y], index) => (
									<span key={`${line.from}>${line.to}${index}`} className="map-port" style={{ left: x, top: y, background: `var(--${lit(line.from, line.to) ? "green" : "port"})` }} />
								)),
							)}
						</div>
					</div>
				)}
			</div>
			{failing > 0 && (
				<div className="toast-at" style={{ bottom: 24 }}>
					<div className="pan toast" role="status" style={{ padding: "0 8px 0 18px" }}>
						<Mark color="red" />
						{failing === 1 ? "1 workflow falhando" : `${failing} workflows falhando`}
						<Button variant="secondary" compact icon="right" onClick={() => go({ to: "/runs", search: { tab: "failed" } })}>
							Ver
						</Button>
					</div>
				</div>
			)}
		</>
	);
}

/** The map of a phone: a list for each folder. */
function Groups({ workflows, known, runs, stuck }: { workflows: WorkflowInfo[]; known: Map<string, Known>; runs: RunRow[]; stuck: RunRow[] }) {
	const [since] = useState(() => Date.now());
	const drawn = drawAll(workflows, known, runs, stuck, since);
	const groups = new Map<string, WorkflowInfo[]>();
	for (const one of workflows) {
		const folder = split(one.id).folders.map(title).join(" / ");
		groups.set(folder, [...(groups.get(folder) ?? []), one]);
	}
	return (
		<div className="page-body scr">
			{[...groups].map(([folder, list]) => (
				<Panel key={folder} title={folder || "Sem pasta"}>
					{list.map((one) => {
						const { name } = split(one.id);
						const look = drawn.get(one.id);
						return (
							<Link key={one.id} to="/w/$" params={{ _splat: one.id }} className="tr phone-row">
								<span className="cut" style={{ color: look?.news && "var(--rtxt)" }}>
									{name}
								</span>
								{look && <Silhouette shape={look.shape} fills={look.fills} scale={Math.min(0.62, 190 / silhouetteWidth(look.shape))} label={look.news ? `${name}, ${look.news}` : name} />}
							</Link>
						);
					})}
				</Panel>
			))}
		</div>
	);
}

function Loading() {
	return (
		<div className="map-wait" aria-busy="true">
			{[4, 3, 3, 4].map((rows, group) => (
				// biome-ignore lint/suspicious/noArrayIndexKey: these never move
				<section key={group} className="gp" style={{ borderRadius: 26, padding: 24, display: "flex", flexDirection: "column", gap: 34 }}>
					<Skeleton width={110} height={14} />
					{Array.from({ length: rows }, (_, row) => (
						<div key={`${group}${row}`} style={{ display: "flex", alignItems: "center", gap: 60 }}>
							<Skeleton width={110} />
							<Skeleton width={260 - ((row * 70) % 160)} height={26} radius={8} />
						</div>
					))}
				</section>
			))}
		</div>
	);
}
