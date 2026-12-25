import { EmptyState } from "@/components/shared/EmptyState";
import { queryInstant } from "@/lib/dashboard/api";
import { GRID_COLUMNS, ROW_HEIGHT_PX, gridStyle, resolveOverlaps } from "@/lib/dashboard/layout";
import { legendName, toSeries } from "@/lib/dashboard/promSeries";
import { REFRESH_PRESETS, TIME_PRESETS, promDuration, refreshMs, resolveTime, stepFor } from "@/lib/dashboard/timeRange";
import type { BlokDashboard, DashboardVariable } from "@/lib/dashboard/types";
import { ALL_VALUE, initialValue, interpolate, variableQuery } from "@/lib/dashboard/variables";
import { useQuery } from "@tanstack/react-query";
import { Activity, RefreshCw } from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { Panel, type PanelRange } from "./Panel";

const selectCls =
	"focus-ring h-7 rounded-md border border-line bg-control px-2 text-xs text-ink hover:border-line-strong";

function VariableControl({
	variable,
	value,
	onChange,
}: { variable: DashboardVariable; value: string[]; onChange: (v: string[]) => void }) {
	const q = variable.type === "query" ? variableQuery(variable) : null;
	const loaded = useQuery({
		queryKey: ["dashboard-variable", q?.expr],
		enabled: q !== null,
		queryFn: async ({ signal }) => {
			if (!q) return [];
			const r = await queryInstant(q.expr, Math.floor(Date.now() / 1000), signal);
			if (r.kind !== "ok") return [];
			const names = toSeries(r.data).map((s) => (q.label ? (s.labels[q.label] ?? "") : legendName(s.labels)));
			return [...new Set(names.filter((n) => n !== ""))].sort();
		},
	});
	const options = variable.type === "query" ? (loaded.data ?? []) : (variable.options ?? []);
	const label = variable.label ?? variable.name;
	if (variable.type === "query" && q === null) {
		return (
			<label className="flex items-center gap-1.5 text-xs text-ink-muted">
				{label}
				<input className={selectCls} value={value[0] ?? ""} onChange={(e) => onChange([e.target.value])} />
			</label>
		);
	}
	return (
		<label className="flex items-center gap-1.5 text-xs text-ink-muted">
			{label}
			<select
				className={selectCls}
				multiple={variable.multi}
				value={variable.multi ? value : (value[0] ?? "")}
				onChange={(e) => onChange([...e.target.selectedOptions].map((o) => o.value))}
			>
				{variable.includeAll && <option value={ALL_VALUE}>All</option>}
				{options.map((o) => (
					<option key={o} value={o}>
						{o}
					</option>
				))}
			</select>
		</label>
	);
}

/** Whether a metrics backend answers: 404/503 mean none (a 422 still means one runs). */
function useMetricsBackend(enabled: boolean) {
	return useQuery({
		queryKey: ["dashboard-metrics-probe"],
		enabled,
		staleTime: 60_000,
		queryFn: async ({ signal }) => (await queryInstant("1", Math.floor(Date.now() / 1000), signal)).kind !== "disabled",
	});
}

export function DashboardView({ dashboard }: { dashboard: BlokDashboard }) {
	const [from, setFrom] = useState(dashboard.time?.from ?? "now-1h");
	const to = dashboard.time?.to ?? "now";
	const [refresh, setRefresh] = useState(dashboard.refresh ?? "off");
	const [now, setNow] = useState(() => Math.floor(Date.now() / 1000));
	const [values, setValues] = useState<Record<string, string[]>>(() =>
		Object.fromEntries((dashboard.variables ?? []).map((v) => [v.name, initialValue(v)])),
	);

	useEffect(() => {
		const ms = refreshMs(refresh);
		if (!ms) return;
		const id = window.setInterval(() => setNow(Math.floor(Date.now() / 1000)), ms);
		return () => window.clearInterval(id);
	}, [refresh]);

	const range: PanelRange = useMemo(() => {
		const start = Math.floor(resolveTime(from, now));
		const end = Math.floor(resolveTime(to, now));
		const step = stepFor(start, end);
		const builtins = { step: promDuration(step), rateInterval: promDuration(Math.max(step * 4, 60)), range: promDuration(Math.max(end - start, 1)) };
		return { start, end, step, interpolate: (expr: string) => interpolate(expr, values, builtins) };
	}, [from, to, now, values]);

	const grids = useMemo(() => resolveOverlaps(dashboard.panels.map((p) => p.grid)), [dashboard.panels]);
	const needsMetrics = dashboard.panels.some((p) => !["logs", "runs", "text"].includes(p.type) && p.options?.source !== "logs");
	const backend = useMetricsBackend(needsMetrics);
	const presets = TIME_PRESETS.some((p) => p.from === from) ? TIME_PRESETS : [{ from, label: from }, ...TIME_PRESETS];

	return (
		<div className="flex h-full flex-col">
			<div className="flex shrink-0 flex-wrap items-center gap-3 border-b border-line px-4 py-2">
				{(dashboard.variables ?? []).map((v) => (
					<VariableControl
						key={v.name}
						variable={v}
						value={values[v.name] ?? []}
						onChange={(next) => setValues((prev) => ({ ...prev, [v.name]: next }))}
					/>
				))}
				<div className="ml-auto flex items-center gap-2">
					<select aria-label="Time range" className={selectCls} value={from} onChange={(e) => setFrom(e.target.value)}>
						{presets.map((p) => (
							<option key={p.from} value={p.from}>
								{p.label}
							</option>
						))}
					</select>
					<select aria-label="Auto refresh" className={selectCls} value={refresh} onChange={(e) => setRefresh(e.target.value)}>
						{[...new Set([refresh, ...REFRESH_PRESETS])].map((r) => (
							<option key={r} value={r}>
								{r === "off" ? "Refresh off" : `Every ${r}`}
							</option>
						))}
					</select>
					<button
						type="button"
						aria-label="Refresh now"
						onClick={() => setNow(Math.floor(Date.now() / 1000))}
						className="focus-ring rounded-md p-1.5 text-ink-dimmed hover:bg-hover hover:text-ink-strong"
					>
						<RefreshCw className="h-3.5 w-3.5" />
					</button>
				</div>
			</div>
			<div className="flex-1 overflow-auto p-4">
				{backend.data === false && (
					<EmptyState
						icon={<Activity className="h-8 w-8" />}
						title="No metrics backend"
						description="This dashboard's panels query the app's metrics, and this server stores none yet."
						snippets={[{ lang: "bash", code: "blokctl obs add metrics --backend blok" }]}
						className="mb-4 py-6"
					/>
				)}
				<div
					className="grid min-w-[960px] gap-2"
					style={{ gridTemplateColumns: `repeat(${GRID_COLUMNS}, minmax(0, 1fr))`, gridAutoRows: `${ROW_HEIGHT_PX}px` }}
				>
					{dashboard.panels.map((panel, i) => (
						<div key={panel.id} style={gridStyle(grids[i] ?? panel.grid)} className="min-h-0 min-w-0">
							<Panel panel={panel} range={range} />
						</div>
					))}
				</div>
			</div>
		</div>
	);
}
