import { useQueries, useQuery } from "@tanstack/react-query";
import { type ReactNode, useMemo } from "react";
import { queries } from "@/api/hooks";
import { type Series, type Span, isOff, observe, rangeOf } from "@/api/observe";
import { LOOK, WORD } from "@/canvas/silhouette";
import { Button, Choice, Empty, Gauge, Lines, Mono, Panel, Rank, Stat, Status, Table } from "@/ds";
import { gridStyle, resolveOverlaps } from "@/lib/dashboard/layout";
import { durationSeconds, promDuration, refreshMs, stepFor } from "@/lib/dashboard/timeRange";
import type { BlokDashboard, DashboardPanel, DashboardVariable } from "@/lib/dashboard/types";
import { ALL_VALUE, initialValue, interpolate, variableQuery } from "@/lib/dashboard/variables";
import { ago, duration } from "@/lib/format";
import { t } from "@/lib/lang";
import { split } from "@/lib/names";
import { LogLines } from "./LogLines";
import { Since } from "./parts";
import { levelColor, nameOf, paint, ranked, unitText } from "./series";

type Fill = (expr: string) => string;

interface Tile {
	panel: DashboardPanel;
	span: Span;
	fill: Fill;
	every: number | false;
}

interface Drawing {
	name: string;
	labels: Record<string, string>;
	points: Series["points"];
}

interface BoardProps {
	board: BlokDashboard;
	minutes: number;
	pick: Record<string, string>;
	onPick?: (pick: Record<string, string>) => void;
	/** Only the tiles, with nothing to choose. */
	bare?: boolean;
	/** What can be done with a tile, while the panel is being made. */
	tools?: (tile: DashboardPanel, index: number) => ReactNode;
}

export function Board({ board, minutes, pick, onPick, bare, tools }: BoardProps) {
	const seconds = minutes * 60;
	const span = { seconds, step: stepFor(0, seconds, 120) };
	const every = board.refresh === undefined ? 15_000 : refreshMs(board.refresh);
	const variables = board.variables ?? [];
	const options = useQueries({
		queries: variables.map((one) => {
			const ask = one.type === "query" ? variableQuery(one) : null;
			return { ...observe.value(ask?.expr ?? "vector(0)", false), enabled: !!ask, select: (series: Series[]) => [...new Set(series.map(({ labels }) => (ask?.label ? labels[ask.label] : Object.values(labels)[0])).filter((value) => value !== undefined))].sort() };
		}),
	});
	const chosen = variables.map((one, index) => pick[one.name] ?? initialValue(one)[0] ?? options[index]?.data?.[0] ?? "");
	const values = Object.fromEntries(variables.map((one, index) => [one.name, [chosen[index] ?? ""]]));
	const fill: Fill = (expr) => interpolate(expr, values, { step: promDuration(span.step), rateInterval: promDuration(Math.max(60, span.step * 4)), range: promDuration(seconds) });
	const places = useMemo(() => resolveOverlaps(board.panels.map((panel) => panel.grid)), [board.panels]);
	const seen = variables.map((one, index) => ({ one, index })).filter(({ one }) => one.type !== "constant");

	if (!board.panels.length && !tools) {
		return (
			<div className="page-mid">
				<Empty title={t("Nada para mostrar ainda")} />
			</div>
		);
	}
	return (
		<>
			{!bare && seen.length > 0 && (
				<div className="bar">
					{seen.map(({ one, index }) => (
						<Choice key={one.name} label={one.label ?? one.name} value={chosen[index] ?? ""} options={choices(one, options[index]?.data ?? [])} onChange={(value) => onPick?.({ ...pick, [one.name]: value })} />
					))}
				</div>
			)}
			<div className="board">
				{board.panels.map((panel, index) => {
					const place = places[index] ?? panel.grid;
					return (
						<div key={panel.id} className="board-tile" style={{ ...gridStyle(place), order: place.y * 24 + place.x }}>
							<Panel title={panel.title} right={tools?.(panel, index)}>
								<div className="board-in" title={panel.description}>
									<Inside panel={panel} span={span} fill={fill} every={every} />
								</div>
							</Panel>
						</div>
					);
				})}
			</div>
		</>
	);
}

function choices(one: DashboardVariable, found: string[]) {
	const all = one.includeAll ? [{ value: ALL_VALUE, text: t("{label}: todos", { label: one.label ?? one.name }) }] : [];
	return [...all, ...[...(one.options ?? []), ...found].map((value) => ({ value, text: value.startsWith("workflows/") ? split(value).name : value }))];
}

function Inside(tile: Tile) {
	const { type, content } = tile.panel;
	if (type === "text") return <p className="board-text">{content}</p>;
	if (type === "logs") return <LogTile {...tile} />;
	if (type === "runs") return <RunTile {...tile} />;
	return tile.panel.options?.source === "logs" ? <LogNumbers {...tile} /> : <Numbers {...tile} />;
}

const Quiet = ({ children }: { children: ReactNode }) => <div className="board-quiet">{children}</div>;

function Failed({ error, off, retry }: { error: unknown; off: string; retry: () => void }) {
	return (
		<Quiet>
			{isOff(error) ? (
				off
			) : (
				<>
					<span title={error instanceof Error ? error.message : undefined}>{t("Não deu para ler")}</span>
					<Button compact variant="secondary" icon="refresh" onClick={retry}>
						{t("Tentar de novo")}
					</Button>
				</>
			)}
		</Quiet>
	);
}

function Numbers(tile: Tile) {
	const { panel, span, fill, every } = tile;
	const asks = panel.queries ?? [];
	const reads = useQueries({ queries: asks.map(({ expr }) => (panel.type === "timeseries" ? observe.line(fill(expr), span, every) : observe.value(fill(expr), every))) });
	const broken = reads.find((read) => read.isError && !read.data);
	if (broken) return <Failed error={broken.error} off={t("O app não guarda números")} retry={broken.refetch} />;
	if (reads.some((read) => read.isPending)) return <Quiet>…</Quiet>;
	const since = reads.flatMap((read) => read.data ?? []).find((one) => one.since)?.since;
	return (
		<>
			<Draw {...tile} series={reads.flatMap((read, index) => (read.data ?? []).map((one) => ({ ...one, name: nameOf(one.labels, asks[index]?.legend) })))} />
			{since && (
				<p style={{ flex: "none", padding: "0 16px 10px" }}>
					<Since at={since} />
				</p>
			)}
		</>
	);
}

/** The same drawings, out of what the log lines say. */
function LogNumbers(tile: Tile) {
	const { panel, fill, every } = tile;
	const { by, sum, every: each, level, app, limit } = panel.options ?? {};
	const span = { seconds: tile.span.seconds, step: durationSeconds(each ?? "") ?? tile.span.step };
	const asks = panel.queries?.length ? panel.queries : [{ expr: "", legend: undefined }];
	const reads = useQueries({ queries: asks.map(({ expr }) => observe.logCount({ q: fill(expr) || undefined, by, sum, level, app, limit }, span, panel.type !== "timeseries", every)) });
	const broken = reads.find((read) => read.isError && !read.data);
	if (broken) return <Failed error={broken.error} off={t("O app não guarda logs")} retry={broken.refetch} />;
	if (reads.some((read) => read.isPending)) return <Quiet>…</Quiet>;
	return <Draw {...tile} span={span} series={reads.flatMap((read, index) => (read.data ?? []).map((one) => ({ ...one, name: nameOf(one.labels, asks[index]?.legend) })))} />;
}

function Draw({ panel, span, series }: Tile & { series: Drawing[] }) {
	const say = (value: number) => unitText(value, panel.unit, panel.decimals);
	const drawn = series.filter((one) => one.points.length > 0);
	if (!drawn.length && panel.noValue && panel.type === "stat") {
		return (
			<div className="board-stats">
				<Stat value={panel.noValue} />
			</div>
		);
	}
	if (!drawn.length) return <Quiet>{panel.noValue ?? t("Sem valor")}</Quiet>;
	const last = (one: Drawing) => one.points.at(-1)?.[1] ?? Number.NaN;
	switch (panel.type) {
		case "timeseries": {
			const { start, end } = rangeOf(span);
			return <Lines label={panel.title} lines={paint(drawn)} start={start} end={end} step={span.step} height={Math.max(90, panel.grid.h * 38 - 150)} format={say} />;
		}
		case "stat":
			return (
				<div className="board-stats">
					{drawn.map((one, index) => (
						// biome-ignore lint/suspicious/noArrayIndexKey: two queries may give the same name
						<Stat key={index} name={drawn.length > 1 && one.name} value={say(last(one))} color={levelColor(last(one), panel.thresholds)} />
					))}
				</div>
			);
		case "gauge": {
			const low = panel.min ?? 0;
			const high = panel.max ?? (panel.unit === "percentunit" ? 1 : 100);
			return (
				<div className="board-stats">
					{drawn.map((one, index) => (
						// biome-ignore lint/suspicious/noArrayIndexKey: two queries may give the same name
						<div key={index} className="stat">
							<Gauge label={drawn.length > 1 ? one.name : panel.title} part={(last(one) - low) / (high - low || 1)} text={say(last(one))} color={levelColor(last(one), panel.thresholds)?.replace("txt", "").replace("--g)", "--green)").replace("--a)", "--amber)").replace("--r)", "--red)")} />
							{drawn.length > 1 && <span className="stat-note cut">{one.name}</span>}
						</div>
					))}
				</div>
			);
		}
		case "bar":
			return (
				<div className="board-scroll scr">
					<Rank rows={drawn.map((one, index) => ({ key: String(index), name: one.name, title: one.name, value: last(one), text: say(last(one)) })).sort((a, b) => b.value - a.value)} />
				</div>
			);
		default: {
			const names = [...new Set(drawn.flatMap((one) => Object.keys(one.labels)))].filter((name) => name !== "__name__");
			return (
				<div className="board-scroll scr">
					<Table
						label={panel.title}
						minWidth={names.length * 110 + 100}
						columns={[...names.map((name) => ({ name, width: "minmax(0, 1fr)" })), { name: t("Valor"), width: "100px", align: "right" as const }]}
						rows={ranked(drawn).map(({ labels, value }, index) => ({
							key: String(index),
							cells: [
								...names.map((name) => (
									<span key={name} title={labels[name]}>
										{labels[name]?.startsWith("workflows/") ? split(labels[name]).name : labels[name]}
									</span>
								)),
								<Mono key="value">{say(value)}</Mono>,
							],
						}))}
					/>
				</div>
			);
		}
	}
}

function LogTile({ panel, span, fill, every }: Tile) {
	const { level, app, limit = 50 } = panel.options ?? {};
	const lines = useQuery(observe.logs({ q: fill(panel.queries?.[0]?.expr ?? "") || undefined, level, app }, span.seconds, limit, every));
	if (lines.isError && !lines.data) return <Failed error={lines.error} off={t("O app não guarda logs")} retry={lines.refetch} />;
	if (!lines.data?.length) return <Quiet>{lines.isPending ? "…" : t("Nenhuma linha")}</Quiet>;
	return (
		<div className="board-scroll scr">
			<LogLines label={panel.title} lines={lines.data} days={span.seconds > 86_400} />
		</div>
	);
}

function RunTile({ panel, every }: Tile) {
	const { workflow, status, limit = 20 } = panel.options ?? {};
	const runs = useQuery(queries.runs({ workflow, status, limit }, every || 60_000));
	if (runs.isError && !runs.data) return <Failed error={runs.error} off={t("O app não respondeu")} retry={runs.refetch} />;
	if (!runs.data?.runs.length) return <Quiet>{runs.isPending ? "…" : t("Nenhuma execução")}</Quiet>;
	return (
		<div className="board-scroll scr">
			<Table
				label={panel.title}
				columns={[
					{ name: t("Estado"), width: "120px" },
					{ name: "Workflow", width: "minmax(0, 1fr)" },
					{ name: t("Durou"), width: "80px", align: "right" },
					{ name: t("Quando"), width: "70px", align: "right" },
				]}
				rows={runs.data.runs.map((run) => ({
					key: run.id,
					link: { to: "/runs/$id", params: { id: run.id } },
					cells: [
						<Status key="state" look={LOOK[run.status]}>
							{WORD[run.status]}
						</Status>,
						split(run.workflow).name,
						<Mono key="time">{run.durationMs == null ? "" : duration(run.durationMs)}</Mono>,
						<Mono key="when" color="t3">
							{ago(run.startedAtMs)}
						</Mono>,
					],
				}))}
			/>
		</div>
	);
}
