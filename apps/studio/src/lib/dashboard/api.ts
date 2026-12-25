/**
 * The endpoints dashboards read. The contract is in docs/guides/studio-dashboards.md:
 * - `GET /__blok/api/dashboards` and `/__blok/api/dashboards/:name` (blok-server, read-only);
 * - `GET /__blok/api/metrics/query` and `/query_range` (Prometheus HTTP API; 422
 *   `unsupported_query`; 404/503 when no metrics backend runs);
 * - `GET /__blok/api/logs/search` (`{ lines }`) and `/logs/count` (the shapes of the metrics
 *   queries); 404/503 when no logs backend runs.
 */

import type { PromData, PromResponse } from "./promSeries";
import type { BlokDashboard, DashboardSummary } from "./types";

const BASE = "/__blok/api";

export type BackendResult<T> =
	| { kind: "ok"; data: T; warnings?: string[] }
	| { kind: "unsupported"; message: string }
	| { kind: "disabled"; status: number }
	| { kind: "error"; message: string };

async function readJson(res: Response): Promise<Record<string, unknown>> {
	try {
		return (await res.json()) as Record<string, unknown>;
	} catch {
		return {};
	}
}

/** Classifies an answer the way every panel shows it. */
export function classify<T>(status: number, body: Record<string, unknown>, pick: (b: Record<string, unknown>) => T): BackendResult<T> {
	if (status === 404 || status === 503) return { kind: "disabled", status };
	if (status === 422 || body.errorType === "unsupported_query") {
		return { kind: "unsupported", message: String(body.error ?? body.message ?? "Unsupported query") };
	}
	if (status < 200 || status >= 300 || body.status === "error") {
		return { kind: "error", message: String(body.error ?? body.message ?? `HTTP ${status}`) };
	}
	const warnings = Array.isArray(body.warnings) ? body.warnings.map(String) : undefined;
	return { kind: "ok", data: pick(body), warnings };
}

async function getBackend<T>(path: string, pick: (b: Record<string, unknown>) => T, signal?: AbortSignal): Promise<BackendResult<T>> {
	let res: Response;
	try {
		res = await fetch(`${BASE}${path}`, { headers: { Accept: "application/json" }, signal });
	} catch (e) {
		if (signal?.aborted) throw e;
		return { kind: "error", message: e instanceof Error ? e.message : String(e) };
	}
	return classify(res.status, await readJson(res), pick);
}

const promData = (b: Record<string, unknown>) => (b as unknown as PromResponse).data as PromData;

export function queryInstant(query: string, time: number, signal?: AbortSignal): Promise<BackendResult<PromData>> {
	const qs = new URLSearchParams({ query, time: String(time) });
	return getBackend(`/metrics/query?${qs}`, promData, signal);
}

export function queryRange(
	query: string,
	start: number,
	end: number,
	step: number,
	signal?: AbortSignal,
): Promise<BackendResult<PromData>> {
	const qs = new URLSearchParams({ query, start: String(start), end: String(end), step: String(step) });
	return getBackend(`/metrics/query_range?${qs}`, promData, signal);
}

export interface LogLine {
	time: string | number;
	level: string;
	app: string;
	message: string;
	trace_id?: string;
	run_id?: string;
	labels?: Record<string, string>;
}

export interface LogSearch {
	q?: string;
	level?: string;
	app?: string;
	trace_id?: string;
	run_id?: string;
	start?: number;
	end?: number;
	limit?: number;
}

function searchParams(params: LogSearch | LogCount): URLSearchParams {
	const qs = new URLSearchParams();
	for (const [k, v] of Object.entries(params)) {
		if (v !== undefined && v !== "") qs.set(k, String(v));
	}
	return qs;
}

export function searchLogs(params: LogSearch, signal?: AbortSignal): Promise<BackendResult<LogLine[]>> {
	return getBackend(`/logs/search?${searchParams(params)}`, (b) => (Array.isArray(b.lines) ? (b.lines as LogLine[]) : []), signal);
}

/** A search counted: per value of `by`, per `step` seconds; `limit` is the number of values. */
export interface LogCount extends LogSearch {
	by?: string;
	sum?: string;
	step?: number;
}

export function countLogs(params: LogCount, signal?: AbortSignal): Promise<BackendResult<PromData>> {
	return getBackend(`/logs/count?${searchParams(params)}`, promData, signal);
}

export async function fetchDashboardList(): Promise<DashboardSummary[]> {
	const res = await fetch(`${BASE}/dashboards`, { headers: { Accept: "application/json" } });
	if (!res.ok) throw new Error(`Dashboards: HTTP ${res.status}`);
	const body = (await res.json()) as { dashboards?: DashboardSummary[] };
	return body.dashboards ?? [];
}

export async function fetchDashboard(name: string): Promise<BlokDashboard> {
	const res = await fetch(`${BASE}/dashboards/${encodeURIComponent(name)}`, { headers: { Accept: "application/json" } });
	const body = await readJson(res);
	if (!res.ok) throw new Error(String(body.message ?? body.error ?? `HTTP ${res.status}`));
	return body as unknown as BlokDashboard;
}
