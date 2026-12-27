import { keepPreviousData, queryOptions, useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type Query, app, idPath, v1 } from "./client";
import type { About, Compared, RunDetail, RunPage, ScheduleRuns, WorkflowDetail, WorkflowInfo, WorkflowMap } from "./types";

export const queries = {
	about: () => queryOptions({ queryKey: ["about"], queryFn: () => v1<About>(""), staleTime: Number.POSITIVE_INFINITY }),
	workflows: () =>
		queryOptions({
			queryKey: ["workflows"],
			queryFn: async () => (await v1<{ workflows: WorkflowInfo[] }>("/workflows")).workflows,
			refetchInterval: 15_000,
		}),
	workflow: (id: string) =>
		queryOptions({
			queryKey: ["workflow", id],
			queryFn: () => v1<WorkflowDetail>(`/workflows/${idPath(id)}`),
			staleTime: 5_000,
		}),
	map: () => queryOptions({ queryKey: ["map"], queryFn: () => v1<WorkflowMap>("/map"), refetchInterval: 30_000 }),
	run: (id: string) => queryOptions({ queryKey: ["run", id], queryFn: () => v1<RunDetail>(`/runs/${encodeURIComponent(id)}`) }),
	scheduleRuns: (dayMs: number) =>
		queryOptions({ queryKey: ["runs", "schedules", dayMs], queryFn: async () => (await v1<{ schedules: ScheduleRuns[] }>("/runs/schedules", { query: { dayMs } })).schedules, refetchInterval: 10_000 }),
	runs: (filter: Query, every = 5_000) =>
		queryOptions({
			queryKey: ["runs", filter],
			queryFn: () => v1<RunPage>("/runs", { query: filter }),
			refetchInterval: every,
			placeholderData: keepPreviousData,
		}),
	count: (filter: Query) =>
		queryOptions({
			queryKey: ["runs", "count", filter],
			queryFn: () => v1<{ total: number; byStatus: Record<string, number> }>("/runs/count", { query: filter }),
			refetchInterval: 15_000,
		}),
	compare: (a: string, b: string) => queryOptions({ queryKey: ["compare", a, b], queryFn: () => v1<Compared>("/runs/compare", { query: { a, b } }) }),
};

export const useAbout = () => useQuery(queries.about());

/** What this person may do here. Before the app answers, only to look. */
export function useCan() {
	const about = useAbout().data;
	return { see: true, operate: false, edit: false, keys: false, ask: false, ...about?.can };
}

/** The runs a filter finds, page after page. The first page is read again while it is the only one. */
export function useRunList(filter: Query) {
	return useInfiniteQuery({
		queryKey: ["runs", "list", filter],
		queryFn: ({ pageParam }) => v1<RunPage>("/runs", { query: { ...filter, include: "path", limit: 50, after: pageParam } }),
		initialPageParam: undefined as string | undefined,
		getNextPageParam: (page) => page.next ?? undefined,
		placeholderData: keepPreviousData,
		refetchInterval: (query) => ((query.state.data?.pages.length ?? 0) > 1 ? false : 5_000),
	});
}

export type RunAction =
	| { do: "cancel"; reason: string }
	| { do: "abandon"; reason: string }
	| { do: "resume" }
	| { do: "signal"; name: string; payload: unknown }
	| { do: "rerun"; fill?: Record<string, unknown>; key: string };

export interface Rerun {
	runId: string;
	retryOf: string;
}

const PATH = {
	cancel: () => "cancel",
	abandon: () => "abandon",
	resume: () => "resume",
	rerun: () => "rerun",
	signal: (action: RunAction) => (action.do === "signal" ? `signals/${encodeURIComponent(action.name)}` : ""),
};

/** Acts on one run, then reads it and the lists again. */
export function useRunAction(id: string) {
	const cache = useQueryClient();
	return useMutation({
		mutationFn: async (action: RunAction) => {
			const path = `/runs/${encodeURIComponent(id)}/${PATH[action.do](action)}`;
			if (action.do === "signal") {
				const answer = await app<Rerun>(path, { method: "POST", body: action.payload });
				// `blokctl dev` has no worker to take the run on: without this it waits for its time limit.
				app(`/runs/${encodeURIComponent(id)}/resume`, { method: "POST" })
					.catch(() => {})
					.finally(() => cache.invalidateQueries({ queryKey: ["run", id] }));
				return answer;
			}
			if (action.do === "rerun") {
				// The same key is the same new run, however often the button is pressed.
				return app<Rerun>(path, { method: "POST", body: { fill: action.fill }, headers: { "idempotency-key": action.key } });
			}
			return app<Rerun>(path, { method: "POST", body: "reason" in action ? { reason: action.reason } : undefined });
		},
		onSettled: () => {
			cache.invalidateQueries({ queryKey: ["run", id] });
			cache.invalidateQueries({ queryKey: ["runs"] });
		},
	});
}
