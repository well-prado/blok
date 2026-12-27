import { keepPreviousData, queryOptions, useMutation, useQueryClient } from "@tanstack/react-query";
import type { BlokDashboard, DashboardSummary } from "@/lib/dashboard/types";
import { type Absent, isAway, noted } from "./absent";
import { ApiError, type Query, app } from "./client";

/** Points of a line: `[unix seconds, value]`. */
export type Point = [at: number, value: number];

export interface Series {
	labels: Record<string, string>;
	points: Point[];
	/** The range began before this moment, and the app only has numbers from it on. */
	since?: number;
}

interface Answer {
	missing?: Absent[];
	sinceMs?: number;
	data: {
		resultType: "matrix" | "vector" | "scalar";
		result: { metric: Record<string, string>; value?: [number, string]; values?: [number, string][] }[] | [number, string];
	};
}

const point = ([at, value]: [number, string]): Point => [at, Number(value)];

/** The answer of a metrics query as lines; a single value is a line of one point. */
export function toSeries({ data, sinceMs }: Answer): Series[] {
	if (data.resultType === "scalar") return [{ labels: {}, points: [point(data.result as [number, string])], since: sinceMs }];
	return (data.result as Exclude<Answer["data"]["result"], [number, string]>).map((one) => ({
		labels: one.metric,
		points: (one.values ?? (one.value ? [one.value] : [])).map(point).filter(([, value]) => !Number.isNaN(value)),
		since: sinceMs,
	}));
}

/** The app keeps no such thing: nobody turned it on, or its store is not open yet. */
export const isOff = (error: unknown) => error instanceof ApiError && !isAway(error) && (error.status === 404 || error.status === 503);

// A refusal stays one: only an app that failed is asked again.
const noRetry = (tries: number, error: Error) => !isOff(error) && !(error instanceof ApiError && error.status < 500) && tries < 2;

/** A range of time that ends now, in unix seconds, and how far apart its points are. */
export interface Span {
	seconds: number;
	step: number;
}

const now = () => Date.now() / 1000;

/** The end of the range on a whole step, so that the points stay where they were on the next read. */
export const rangeOf = ({ seconds, step }: Span) => {
	const end = Math.ceil(now() / step) * step;
	return { start: end - seconds, end, step };
};

export interface LogLine {
	time: number | string;
	level: string;
	app: string;
	message: string;
	run_id?: string;
	trace_id?: string;
	labels: Record<string, string>;
}

interface Lines {
	lines: LogLine[];
	missing?: Absent[];
}

export interface LogFilter {
	q?: string;
	level?: string;
	app?: string;
	run_id?: string;
}

export interface AlertView {
	/** `<group>/<alert>`. */
	rule: string;
	status: "pending" | "firing" | "silenced" | "resolved";
	labels: Record<string, string>;
	annotations: Record<string, string>;
	value: number | null;
	activeAt: number;
	firedAt?: number | null;
	resolvedAt?: number | null;
	silencedBy: string[];
}

export interface Silence {
	id: string;
	state: "active" | "pending" | "expired";
	matchers: { name: string; value: string; op?: string }[];
	endsAt: number;
	createdBy: string;
}

export const observe = {
	/** The value of each series, at the end of the range. */
	value: (expr: string, every: number | false = 15_000) =>
		queryOptions({
			queryKey: ["metrics", expr],
			queryFn: async () => toSeries(noted(await app<Answer>("/metrics/query", { query: { query: expr } }))),
			refetchInterval: every,
			placeholderData: keepPreviousData,
			retry: noRetry,
		}),
	line: (expr: string, span: Span, every: number | false = 15_000) =>
		queryOptions({
			queryKey: ["metrics", expr, span],
			queryFn: async () => toSeries(noted(await app<Answer>("/metrics/query_range", { query: { query: expr, ...rangeOf(span) } }))),
			refetchInterval: every,
			placeholderData: keepPreviousData,
			retry: noRetry,
		}),
	logs: (filter: LogFilter, seconds: number, limit: number, every: number | false) =>
		queryOptions({
			queryKey: ["logs", filter, seconds, limit],
			queryFn: async () => noted(await app<Lines>("/logs/search", { query: { ...filter, limit, start: now() - seconds } })).lines,
			refetchInterval: every,
			placeholderData: keepPreviousData,
			retry: noRetry,
		}),
	logCount: (filter: LogFilter & { by?: string; sum?: string; limit?: number }, span: Span, whole: boolean, every: number | false = 15_000) =>
		queryOptions({
			queryKey: ["logs", "count", filter, span, whole],
			queryFn: async () => {
				const { step, ...range } = rangeOf(span);
				const query: Query = { ...filter, ...range, step: whole ? undefined : step };
				return toSeries(noted(await app<Answer>("/logs/count", { query })));
			},
			refetchInterval: every,
			placeholderData: keepPreviousData,
			retry: noRetry,
		}),
	boards: () => queryOptions({ queryKey: ["boards"], queryFn: async () => (await app<{ dashboards: DashboardSummary[] }>("/dashboards")).dashboards }),
	board: (name: string) => queryOptions({ queryKey: ["boards", name], queryFn: () => app<BlokDashboard>(`/dashboards/${encodeURIComponent(name)}`) }),
	alerts: () => queryOptions({ queryKey: ["alerts"], queryFn: () => app<{ alerts: AlertView[]; now: number }>("/alerts"), refetchInterval: 10_000, retry: noRetry }),
	silences: () =>
		queryOptions({ queryKey: ["alerts", "silences"], queryFn: async () => (await app<{ silences: Silence[] }>("/alerts/silences")).silences, refetchInterval: 10_000, retry: noRetry }),
};

/** Quiet for a while, or heard again. */
export function useSilence() {
	const cache = useQueryClient();
	return useMutation({
		mutationFn: (ask: { labels: Record<string, string>; hours: number } | { end: string[] }) => {
			if ("end" in ask) return Promise.all(ask.end.map((id) => app(`/alerts/silences/${id}`, { method: "DELETE" })));
			const matchers = Object.entries(ask.labels).map(([name, value]) => ({ name, value }));
			return app("/alerts/silences", { method: "POST", body: { matchers, endsAt: Date.now() + ask.hours * 3_600_000 } });
		},
		onSettled: () => cache.invalidateQueries({ queryKey: ["alerts"] }),
	});
}
