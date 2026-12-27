import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { v1 } from "@/api/client";
import type { RunRow, TriggerView } from "@/api/types";

interface Hits<T> {
	hits: T[];
	total: number;
}

/** What the app has with the words typed. A kind this app does not answer is left out. */
export interface Found {
	workflows?: Hits<{ id: string; triggers?: TriggerView[] }>;
	blocks?: Hits<{ workflow: string; at: string; name: string; node: string | null }>;
	runs?: Hits<RunRow>;
	nodes?: Hits<{ id: string; title: string }>;
	connections?: Hits<{ name: string; provider: string | null }>;
	actions?: Hits<{ id: string }>;
	failed?: { in: string }[];
}

export const useFound = (q: string) =>
	useQuery({
		queryKey: ["search", q],
		queryFn: ({ signal }) => v1<Found>("/search", { query: { q, in: "workflows,blocks,runs,nodes,connections", limit: 5 }, signal }),
		enabled: !!q,
		placeholderData: keepPreviousData,
	});

/** What this server lets the person do, whatever was typed. */
export const useActions = () =>
	useQuery({
		queryKey: ["search", "actions"],
		queryFn: async () => (await v1<Found>("/search", { query: { in: "actions", limit: 50 } })).actions?.hits.map((one) => one.id) ?? [],
		staleTime: 60_000,
	});
