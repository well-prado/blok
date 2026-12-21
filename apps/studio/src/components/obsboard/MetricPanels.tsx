import { formatValue, gaugeRange, seriesColor, thresholdColor } from "@/lib/dashboard/format";
import { type Series, lastValues, toRows, toTable } from "@/lib/dashboard/promSeries";
import type { DashboardPanel } from "@/lib/dashboard/types";
import { CartesianGrid, Legend, Line, LineChart, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";

const axisTick = { fill: "var(--color-ink-muted)", fontSize: 10 };

function timeLabel(seconds: number, spanSeconds: number): string {
	const d = new Date(seconds * 1000);
	if (spanSeconds > 2 * 86400) return d.toLocaleDateString(undefined, { month: "short", day: "numeric" });
	return d.toLocaleTimeString(undefined, { hour: "2-digit", minute: "2-digit" });
}

export function NoValue({ panel }: { panel: DashboardPanel }) {
	return (
		<div className="flex h-full items-center justify-center text-2xl font-semibold text-ink">
			{panel.noValue ?? <span className="text-sm font-normal text-ink-muted">No data</span>}
		</div>
	);
}

export function TimeseriesBody({
	panel,
	series,
	start,
	end,
}: { panel: DashboardPanel; series: Series[]; start: number; end: number }) {
	if (series.every((s) => s.points.length === 0)) return <NoValue panel={panel} />;
	const { rows, keys } = toRows(series);
	const fmt = (v: number) => formatValue(v, panel.unit, panel.decimals);
	return (
		<ResponsiveContainer width="100%" height="100%">
			<LineChart data={rows} margin={{ top: 4, right: 8, left: 0, bottom: 0 }}>
				<CartesianGrid strokeDasharray="3 3" stroke="var(--color-line)" vertical={false} />
				<XAxis
					dataKey="t"
					type="number"
					domain={[start, end]}
					scale="time"
					tickFormatter={(t: number) => timeLabel(t, end - start)}
					tick={axisTick}
					tickLine={false}
					axisLine={{ stroke: "var(--color-line-strong)" }}
					minTickGap={40}
				/>
				<YAxis tickFormatter={fmt} tick={axisTick} tickLine={false} axisLine={false} width={64} />
				<Tooltip
					contentStyle={{
						backgroundColor: "var(--color-overlay)",
						border: "1px solid var(--color-line-strong)",
						borderRadius: "6px",
						fontSize: "12px",
					}}
					labelStyle={{ color: "var(--color-ink-dimmed)" }}
					itemStyle={{ color: "var(--color-ink)" }}
					labelFormatter={(t: number) => new Date(t * 1000).toLocaleString()}
					formatter={(v: number) => fmt(v)}
				/>
				{series.length > 1 && (
					<Legend wrapperStyle={{ fontSize: "11px", color: "var(--color-ink-muted)" }} iconType="plainline" />
				)}
				{keys.map((key, i) => (
					<Line
						key={key}
						dataKey={key}
						name={series[i]?.name ?? key}
						stroke={seriesColor(i)}
						strokeWidth={2}
						dot={false}
						isAnimationActive={false}
						connectNulls={false}
					/>
				))}
			</LineChart>
		</ResponsiveContainer>
	);
}

export function StatBody({ panel, series }: { panel: DashboardPanel; series: Series[] }) {
	const values = lastValues(series);
	if (values.length === 0) return <NoValue panel={panel} />;
	return (
		<div className="flex h-full flex-wrap items-center justify-center gap-x-6 gap-y-2">
			{values.map((v, i) => {
				const color = thresholdColor(v.value, panel.thresholds);
				return (
					<div key={i} className="flex items-center gap-2" title={v.name}>
						{color && <span aria-hidden="true" className="h-8 w-1 rounded-full" style={{ backgroundColor: color }} />}
						<div className="flex flex-col">
							<span className="text-2xl font-semibold tabular-nums text-ink-strong">
								{v.value === null && panel.noValue ? panel.noValue : formatValue(v.value, panel.unit, panel.decimals)}
							</span>
							{values.length > 1 && <span className="max-w-40 truncate text-xs text-ink-muted">{v.name}</span>}
						</div>
					</div>
				);
			})}
		</div>
	);
}

/** A semicircle: track, then the value's arc in its threshold color. */
export function GaugeBody({ panel, series }: { panel: DashboardPanel; series: Series[] }) {
	const values = lastValues(series);
	if (values.length === 0) return <NoValue panel={panel} />;
	return (
		<div className="flex h-full items-center justify-around gap-2">
			{values.slice(0, 4).map((v, i) => {
				const [min, max] = gaugeRange(v.value, panel);
				const frac = v.value === null ? 0 : Math.min(Math.max((v.value - min) / (max - min || 1), 0), 1);
				const angle = Math.PI * (1 - frac);
				const x = 50 + 40 * Math.cos(angle);
				const y = 50 - 40 * Math.sin(angle);
				const color = thresholdColor(v.value, panel.thresholds) ?? seriesColor(0);
				return (
					<figure key={i} className="flex h-full min-w-0 flex-1 flex-col items-center justify-center">
						<svg viewBox="0 0 100 58" className="h-full max-h-32 w-full" role="img" aria-label={`${v.name}: ${formatValue(v.value, panel.unit, panel.decimals)}`}>
							<path d="M 10 50 A 40 40 0 0 1 90 50" fill="none" stroke="var(--color-control)" strokeWidth="8" strokeLinecap="round" />
							{frac > 0 && (
								<path d={`M 10 50 A 40 40 0 0 1 ${x.toFixed(2)} ${y.toFixed(2)}`} fill="none" stroke={color} strokeWidth="8" strokeLinecap="round" />
							)}
							<text x="50" y="48" textAnchor="middle" fontSize="12" fill="var(--color-ink-strong)" fontWeight="600">
								{formatValue(v.value, panel.unit, panel.decimals)}
							</text>
						</svg>
						{values.length > 1 && <figcaption className="max-w-full truncate text-xs text-ink-muted">{v.name}</figcaption>}
					</figure>
				);
			})}
		</div>
	);
}

/** Horizontal bars, one per series, scaled to the largest (or the panel's max). */
export function BarBody({ panel, series }: { panel: DashboardPanel; series: Series[] }) {
	const values = lastValues(series);
	if (values.length === 0) return <NoValue panel={panel} />;
	const top = panel.max ?? Math.max(...values.map((v) => v.value ?? 0), 0);
	return (
		<ul className="flex h-full flex-col justify-center gap-1.5 overflow-y-auto">
			{values.map((v, i) => {
				const frac = top > 0 && v.value !== null ? Math.min(Math.max(v.value / top, 0), 1) : 0;
				const color = thresholdColor(v.value, panel.thresholds) ?? seriesColor(0);
				return (
					<li key={i} className="grid grid-cols-[minmax(0,10rem)_1fr_auto] items-center gap-2 text-xs">
						<span className="truncate text-ink-dimmed" title={v.name}>
							{v.name}
						</span>
						<span className="h-3 rounded-sm bg-control">
							<span className="block h-3 rounded-sm" style={{ width: `${frac * 100}%`, backgroundColor: color }} />
						</span>
						<span className="tabular-nums text-ink">{formatValue(v.value, panel.unit, panel.decimals)}</span>
					</li>
				);
			})}
		</ul>
	);
}

export function TableBody({ panel, series }: { panel: DashboardPanel; series: Series[] }) {
	if (series.length === 0) return <NoValue panel={panel} />;
	const { columns, rows } = toTable(series);
	return (
		<div className="h-full overflow-auto">
			<table className="w-full text-left text-xs">
				<thead className="sticky top-0 bg-raised text-ink-muted">
					<tr>
						{columns.map((c) => (
							<th key={c} className="px-2 py-1 font-medium">
								{c}
							</th>
						))}
					</tr>
				</thead>
				<tbody>
					{rows.map((row, i) => (
						<tr key={i} className="border-t border-line text-ink">
							{columns.map((c) => (
								<td key={c} className="px-2 py-1 tabular-nums">
									{c === "Value"
										? formatValue(row[c] as number | null, panel.unit, panel.decimals)
										: String(row[c] ?? "")}
								</td>
							))}
						</tr>
					))}
				</tbody>
			</table>
		</div>
	);
}
