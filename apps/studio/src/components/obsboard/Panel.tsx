import { fetchRuns } from "@/lib/api";
import { type BackendResult, countLogs, queryInstant, queryRange, searchLogs } from "@/lib/dashboard/api";
import { logCount, nameByValue } from "@/lib/dashboard/logSeries";
import { type Series, toSeries } from "@/lib/dashboard/promSeries";
import type { DashboardPanel } from "@/lib/dashboard/types";
import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { AlertTriangle, Loader2 } from "lucide-react";
import type { ReactNode } from "react";
import { BarBody, GaugeBody, StatBody, TableBody, TimeseriesBody } from "./MetricPanels";

export interface PanelRange {
	start: number;
	end: number;
	step: number;
	/** Queries with the dashboard's variables filled in. */
	interpolate: (expr: string) => string;
}

function Notice({ tone, children }: { tone: "error" | "muted"; children: ReactNode }) {
	return (
		<div
			role={tone === "error" ? "alert" : undefined}
			className={
				tone === "error"
					? "flex h-full items-start gap-2 overflow-auto rounded-md bg-status-failed/10 p-2 text-xs text-status-failed-ink"
					: "flex h-full items-center justify-center p-2 text-center text-xs text-ink-muted"
			}
		>
			{tone === "error" && <AlertTriangle aria-hidden="true" className="mt-0.5 h-3.5 w-3.5 shrink-0" />}
			<div className="min-w-0 break-words">{children}</div>
		</div>
	);
}

/** Every query's series, or the first answer that is not one (unsupported, off, failed). */
async function runMetricQueries(panel: DashboardPanel, range: PanelRange, signal: AbortSignal) {
	const queries = panel.queries ?? [];
	const fromLogs = panel.options?.source === "logs";
	const results = await Promise.all(
		queries.map((q) => {
			const expr = range.interpolate(q.expr);
			if (fromLogs) return countLogs(logCount(panel, expr, range), signal);
			return panel.type === "timeseries"
				? queryRange(expr, range.start, range.end, range.step, signal)
				: queryInstant(expr, range.end, signal);
		}),
	);
	const series: Series[] = [];
	for (const [i, r] of results.entries()) {
		if (r.kind !== "ok") return { failure: r, series };
		const found = toSeries(r.data, queries[i]?.legend);
		series.push(...(fromLogs && !queries[i]?.legend ? nameByValue(found, panel.options?.by) : found));
	}
	return { failure: null as BackendResult<unknown> | null, series };
}

function MetricPanel({ panel, range }: { panel: DashboardPanel; range: PanelRange }) {
	const exprs = (panel.queries ?? []).map((q) => range.interpolate(q.expr));
	const query = useQuery({
		queryKey: ["dashboard-panel", panel.type, panel.options, exprs, range.start, range.end, range.step],
		queryFn: ({ signal }) => runMetricQueries(panel, range, signal),
		placeholderData: keepPreviousData,
		enabled: exprs.length > 0,
	});
	if (exprs.length === 0) return <Notice tone="muted">This panel has no query.</Notice>;
	if (query.isPending) return <PanelSpinner />;
	if (query.isError) return <Notice tone="error">{String(query.error)}</Notice>;
	const { failure, series } = query.data;
	if (failure?.kind === "unsupported") {
		return (
			<Notice tone="error">
				<strong className="font-semibold">Unsupported query.</strong> {failure.message}
			</Notice>
		);
	}
	if (failure?.kind === "disabled") {
		return <Notice tone="muted">No {panel.options?.source === "logs" ? "logs" : "metrics"} backend on this server.</Notice>;
	}
	if (failure?.kind === "error") return <Notice tone="error">{failure.message}</Notice>;
	switch (panel.type) {
		case "timeseries":
			return <TimeseriesBody panel={panel} series={series} start={range.start} end={range.end} />;
		case "gauge":
			return <GaugeBody panel={panel} series={series} />;
		case "bar":
			return <BarBody panel={panel} series={series} />;
		case "table":
			return <TableBody panel={panel} series={series} />;
		default:
			return <StatBody panel={panel} series={series} />;
	}
}

function PanelSpinner() {
	return (
		<div className="flex h-full items-center justify-center">
			<Loader2 aria-label="Loading" className="h-4 w-4 animate-spin text-ink-muted" />
		</div>
	);
}

const LEVEL_TONE: Record<string, string> = {
	error: "text-status-failed-ink",
	warn: "text-status-paused",
	warning: "text-status-paused",
};

function LogsPanel({ panel, range }: { panel: DashboardPanel; range: PanelRange }) {
	const q = range.interpolate(panel.queries?.[0]?.expr ?? "");
	const opts = panel.options ?? {};
	const query = useQuery({
		queryKey: ["dashboard-logs", q, opts, range.start, range.end],
		queryFn: ({ signal }) =>
			searchLogs({ q, level: opts.level, app: opts.app, start: range.start, end: range.end, limit: opts.limit ?? 50 }, signal),
		placeholderData: keepPreviousData,
	});
	if (query.isPending) return <PanelSpinner />;
	if (query.isError) return <Notice tone="error">{String(query.error)}</Notice>;
	const r = query.data;
	if (r.kind === "disabled") return <Notice tone="muted">No logs backend on this server.</Notice>;
	if (r.kind !== "ok") return <Notice tone="error">{r.message}</Notice>;
	if (r.data.length === 0) return <Notice tone="muted">No log lines in this range.</Notice>;
	return (
		<ol className="h-full overflow-auto font-mono text-[11px] leading-5">
			{r.data.map((line, i) => (
				<li key={i} className="flex gap-2 border-b border-line/50 px-1 text-ink">
					<time className="shrink-0 text-ink-muted">{new Date(line.time).toLocaleTimeString()}</time>
					<span className={`w-10 shrink-0 uppercase ${LEVEL_TONE[line.level] ?? "text-ink-dimmed"}`}>{line.level}</span>
					<span className="min-w-0 flex-1 break-words">{line.message}</span>
					{line.run_id && (
						<Link to="/runs/$runId" params={{ runId: line.run_id }} className="shrink-0 text-accent hover:underline">
							run
						</Link>
					)}
				</li>
			))}
		</ol>
	);
}

function RunsPanel({ panel, range }: { panel: DashboardPanel; range: PanelRange }) {
	const opts = panel.options ?? {};
	const query = useQuery({
		queryKey: ["dashboard-runs", opts, range.end],
		queryFn: () => fetchRuns({ workflow: opts.workflow, status: opts.status, limit: opts.limit ?? 50 }),
		placeholderData: keepPreviousData,
	});
	if (query.isPending) return <PanelSpinner />;
	if (query.isError) return <Notice tone="error">{String(query.error)}</Notice>;
	const runs = query.data.runs.filter((r) => r.startedAt / 1000 >= range.start);
	if (runs.length === 0) return <Notice tone="muted">No runs in this range.</Notice>;
	return (
		<div className="h-full overflow-auto">
			<table className="w-full text-left text-xs">
				<thead className="sticky top-0 bg-raised text-ink-muted">
					<tr>
						<th className="px-2 py-1 font-medium">Workflow</th>
						<th className="px-2 py-1 font-medium">Status</th>
						<th className="px-2 py-1 font-medium">Started</th>
						<th className="px-2 py-1 font-medium">Duration</th>
					</tr>
				</thead>
				<tbody>
					{runs.map((run) => (
						<tr key={run.id} className="border-t border-line text-ink">
							<td className="px-2 py-1">
								<Link to="/runs/$runId" params={{ runId: run.id }} className="hover:underline">
									{run.workflowName}
								</Link>
							</td>
							<td className={`px-2 py-1 ${run.status === "failed" ? "text-status-failed-ink" : ""}`}>{run.status}</td>
							<td className="px-2 py-1 tabular-nums">{new Date(run.startedAt).toLocaleTimeString()}</td>
							<td className="px-2 py-1 tabular-nums">{run.durationMs === undefined ? "—" : `${Math.round(run.durationMs)} ms`}</td>
						</tr>
					))}
				</tbody>
			</table>
		</div>
	);
}

/** One panel's frame (title, description) and body. */
export function Panel({ panel, range }: { panel: DashboardPanel; range: PanelRange }) {
	let body: ReactNode;
	if (panel.type === "text") {
		body = <div className="h-full overflow-auto whitespace-pre-wrap text-sm text-ink-dimmed">{panel.content ?? ""}</div>;
	} else if (panel.type === "logs") {
		body = <LogsPanel panel={panel} range={range} />;
	} else if (panel.type === "runs") {
		body = <RunsPanel panel={panel} range={range} />;
	} else {
		body = <MetricPanel panel={panel} range={range} />;
	}
	return (
		<section aria-label={panel.title || `Panel ${panel.id}`} className="flex h-full min-h-0 flex-col rounded-md border border-line bg-raised p-2">
			{panel.title && (
				<h2 className="mb-1 truncate text-xs font-medium text-ink-dimmed" title={panel.description ?? panel.title}>
					{panel.title}
				</h2>
			)}
			<div className="min-h-0 flex-1">{body}</div>
		</section>
	);
}
