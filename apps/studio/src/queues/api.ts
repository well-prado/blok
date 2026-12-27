import { queryOptions, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type ApiError, v1 } from "@/api/client";
import type { RunPage } from "@/api/types";

export interface Queue {
	queue: string;
	ready: number;
	delayed: number;
	running: number;
	dead: number;
	consumers: string[];
	/** Whether a job that fails for good is kept. */
	deadLetter: boolean;
	maxAttempts: number | null;
	/** Null when nobody takes from it, or the app keeps no runs. */
	rate: { processed: number; failed: number; perMinute: number } | null;
}

export interface DeadLetter {
	id: string;
	queue: string;
	runId: string;
	error: { code?: string; message?: string } | null;
	attempts: number;
	payload: unknown;
	deadAtMs: number;
}

export interface GroupPart {
	partition: number;
	nextOffset: number;
	head: number;
	lag: number;
	worker: string | null;
	attempts: number;
	error: { code?: string; message?: string } | null;
	runId: string | null;
}

export interface StreamGroup {
	group: string;
	workflow: string | null;
	lag: number;
	partitions: GroupPart[];
}

export interface Stream {
	stream: string;
	partitions: number;
	records: number;
	bytes: number;
	groups: StreamGroup[];
}

export interface Schedule {
	workflow: string;
	schedule: string;
	timezone: string;
	next: { at: string; unixMs: number }[];
	started: boolean;
	late: { at: string; unixMs: number } | null;
	lastRun: { id: string; status: string; startedAtMs: number } | null;
}

export interface MoveTo {
	to: "earliest" | "latest" | { offset: number } | { time: string };
	/** An offset is of one partition. */
	partition?: number;
}

export interface Moved {
	moved: boolean;
	/** Records that run once more, and records the group never runs. */
	again: number;
	skips: number;
}

const queues = () => queryOptions({ queryKey: ["queues"], queryFn: async () => (await v1<{ queues: Queue[] }>("/queues")).queues, refetchInterval: 3_000 });
export const useQueues = () => useQuery(queues());
/** Every dead letter there is, for the sidebar. */
export const useDead = () => (useQuery({ ...queues(), refetchInterval: 15_000, retry: false }).data ?? []).reduce((sum, one) => sum + one.dead, 0);

/** The most the API lists at once. */
export const DEAD_MOST = 500;

export const useDeadLetters = (queue: string) =>
	useQuery({
		queryKey: ["queues", queue, "dead"],
		queryFn: async () => (await v1<{ dead: DeadLetter[] }>(`/queues/${encodeURIComponent(queue)}/dead`, { query: { limit: DEAD_MOST } })).dead,
		refetchInterval: 5_000,
	});

export function useRetry(queue: string) {
	const cache = useQueryClient();
	return useMutation<unknown, ApiError, { ids: string[] } | { all: true }>({
		mutationFn: (which) => v1(`/queues/${encodeURIComponent(queue)}/retry`, { method: "POST", body: which }),
		onSettled: () => cache.invalidateQueries({ queryKey: ["queues"] }),
	});
}

export const useStreams = () => useQuery({ queryKey: ["streams"], queryFn: async () => (await v1<{ streams: Stream[] }>("/streams")).streams, refetchInterval: 3_000 });

const groupPath = (stream: string, group: string) => `/streams/${encodeURIComponent(stream)}/groups/${encodeURIComponent(group)}/move`;

/** What a move would do. It moves nothing. */
export const useMovePlan = (stream: string, group: string, to: MoveTo | null) =>
	useQuery<Moved, ApiError>({
		queryKey: ["streams", stream, group, "plan", to],
		queryFn: () => v1(groupPath(stream, group), { method: "POST", body: { ...to, dryRun: true } }),
		enabled: to != null,
		staleTime: 0,
		retry: false,
	});

export function useMove(stream: string, group: string) {
	const cache = useQueryClient();
	return useMutation<Moved, ApiError, MoveTo>({
		mutationFn: (to) => v1(groupPath(stream, group), { method: "POST", body: to }),
		onSettled: () => cache.invalidateQueries({ queryKey: ["streams"] }),
	});
}

/** How many times ahead are asked: a clock of every half an hour fills a day with 48. */
const AHEAD = 50;

export const useSchedules = () =>
	useQuery({ queryKey: ["schedules"], queryFn: async () => (await v1<{ schedules: Schedule[] }>("/schedules", { query: { next: AHEAD } })).schedules, refetchInterval: 10_000 });

/** What a clock started since midnight. */
export const clockRuns = (workflow: string, sinceMs: number, only?: string) =>
	queryOptions({
		queryKey: ["runs", "clock", workflow, sinceMs, only],
		queryFn: async () => (await v1<RunPage>("/runs", { query: { workflow, sinceMs, status: only, startedBy: "cron", limit: 100 } })).runs,
		refetchInterval: 15_000,
	});
