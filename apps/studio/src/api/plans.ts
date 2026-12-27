import { queryOptions, useMutation, useQueryClient } from "@tanstack/react-query";
import { ApiError, idPath, v1 } from "./client";

/** What can be brought into the project, or changed in it. Each is a plan first: nothing is written until it is applied. */
export type PlanAsk =
	| { do: "newNode"; node: string; runtime: string }
	| { do: "addNode"; node: string }
	| { do: "addConnector"; name: string }
	| { do: "addRecipe"; name: string; access?: string }
	| { do: "addBlock"; name: string; adapter?: string; with?: string[]; access?: string }
	| { do: "write"; files: Record<string, { text: string; base?: string } | null> };

export interface PlanFile {
	file: string;
	change: "added" | "changed" | "deleted";
	lines: { added: number; removed: number };
	from?: string | null;
	conflict?: boolean;
}

export interface Problem {
	code: string;
	severity: "error" | "warning";
	message: string;
	suggestion?: string | null;
	workflow?: string | null;
	file?: string | null;
	node?: string | null;
}

export interface Plan {
	id: string;
	state: string;
	files: PlanFile[];
	check?: { ok: boolean; problems: Problem[] } | null;
	said?: string;
	restart?: string[];
	resetDatabase?: boolean;
	installPackages?: boolean;
}

export interface Pack {
	name: string;
	title: string | null;
	description: string;
	version: string;
	/** The version the project has. */
	has: string | null;
	keywords?: string[];
}

export interface Shelf {
	catalog: "loading" | "ready" | "unreachable" | "off";
	blocks: (Pack & { adapters: string[]; with: { name: string; description: string }[] })[];
	connectors: Pack[];
	recipes: (Pack & { blocks: string[]; connectors: string[] })[];
}

export interface Language {
	runtimeId: string;
	displayName: string;
	ready: boolean;
	enabled: boolean;
	requirements: { binary: string; installInstruction?: string; docsUrl?: string; outcome: { status: string; version?: string } }[];
}

export interface Source {
	file: string;
	text: string;
	hash: string;
}

export const plans = {
	make: (ask: PlanAsk) => v1<Plan>("/plans", { method: "POST", body: ask }),
	file: (plan: string, file: string) => v1<{ diff: string | null; after: string | null }>(`/plans/${plan}/files/${idPath(file)}`),
	edit: (plan: string, file: string, text: string) => v1<Plan>(`/plans/${plan}/files/${idPath(file)}`, { method: "PUT", body: { text } }),
	apply: (plan: string) => v1<Plan>(`/plans/${plan}/apply`, { method: "POST" }),
	undo: (plan: string) => v1<Plan>(`/plans/${plan}/undo`, { method: "POST" }),
	/** An answer nobody waits for: the app forgets old plans by itself too. */
	drop: (plan: string) => v1(`/plans/${plan}`, { method: "DELETE" }).catch(() => undefined),
};

export const planQueries = {
	shelf: () =>
		queryOptions({
			queryKey: ["catalog"],
			queryFn: () => v1<Shelf>("/catalog"),
			staleTime: 60_000,
			refetchInterval: (query) => (query.state.data?.catalog === "loading" ? 1_000 : false),
		}),
	languages: () => queryOptions({ queryKey: ["languages"], queryFn: async () => (await v1<{ languages: Language[] }>("/languages")).languages, staleTime: 60_000 }),
	file: (plan: string, file: string) => queryOptions({ queryKey: ["plan", plan, file], queryFn: () => plans.file(plan, file), staleTime: Number.POSITIVE_INFINITY }),
	/** Nothing, when there is no such file yet. */
	source: (file: string | undefined) =>
		queryOptions({
			queryKey: ["source", file],
			queryFn: () =>
				v1<Source>(`/source/${idPath(file ?? "")}`).catch((error) => {
					if (error instanceof ApiError && error.status === 404) return null;
					throw error;
				}),
			enabled: !!file,
			staleTime: 5_000,
		}),
};

/** The app loads what was written a moment later: what the screens know is read again then too. */
function useFresh() {
	const cache = useQueryClient();
	return async () => {
		await cache.invalidateQueries();
		setTimeout(() => cache.invalidateQueries(), 1_500);
	};
}

/** The first thing the project would not load with, in the check of a plan. */
export const refusal = (plan: Plan) => plan.check?.problems.find((one) => one.severity === "error");

export function useApply() {
	const fresh = useFresh();
	return useMutation({ mutationFn: plans.apply, onSuccess: fresh });
}

export function useUndo() {
	const fresh = useFresh();
	return useMutation({ mutationFn: plans.undo, onSuccess: fresh });
}

/**
 * Writes files of the project, all or none. A result the app would not load with is not written, unless it was
 * already broken in the same way or `force` says so.
 */
export function useWrite() {
	const fresh = useFresh();
	return useMutation({
		mutationFn: async ({ files, force }: { files: Record<string, { text: string; base?: string } | null>; force?: boolean }) => {
			const plan = await plans.make({ do: "write", files });
			const wrong = refusal(plan);
			if (wrong && !force) {
				await plans.drop(plan.id);
				throw new ApiError(422, wrong.code, wrong.message, { suggestion: wrong.suggestion });
			}
			return plans.apply(plan.id);
		},
		onSuccess: fresh,
	});
}
