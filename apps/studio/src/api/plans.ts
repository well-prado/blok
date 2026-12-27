import { queryOptions, useMutation, useQueryClient } from "@tanstack/react-query";
import { ApiError, idPath, v1 } from "./client";
import type { WorkflowInfo } from "./types";

/** What a plan is asked to do (docs/guides/studio-api.md, "Bringing something new into the project"). */
export type PlanAsk =
	| { do: "newNode"; node: string; runtime: string }
	| { do: "addNode"; node: string }
	| { do: "addConnector"; name: string }
	| { do: "addRecipe"; name: string; access?: string }
	| { do: "addBlock"; name: string; adapter?: string; with?: string[]; access?: string }
	| { do: "write"; files: Record<string, { text: string; base?: string } | null> }
	| { do: "settings"; set: Record<string, unknown> }
	| { do: "upgrade"; to?: string }
	| { do: "addAccount"; name: string; connector: string; client?: string };

export interface Problem {
	code: string;
	severity: "error" | "warning";
	message: string;
	suggestion?: string | null;
	workflow?: string | null;
	file?: string | null;
	node?: string | null;
}

export interface PlanFile {
	file: string;
	change: "added" | "changed" | "removed";
	/** The person and the release changed the same lines. */
	conflict: boolean;
	lines: { added: number; removed: number };
}

export interface Plan {
	id: string;
	state: string;
	files: PlanFile[];
	said: string;
	release?: string | null;
	check?: { ok: boolean; problems: Problem[] } | null;
}

export interface Applied extends Plan {
	/** What counts only once `blokctl dev` starts again. */
	restart?: string[];
	resetDatabase?: boolean;
	blokctl?: { installed: boolean; why?: string };
}

export interface PlanText {
	before: string | null;
	after: string | null;
	diff: string;
	conflict: { mine: string; theirs: string } | null;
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
	/** `titles`: by language. `workflows`: what each brings, to draw. An older app says neither. */
	recipes: (Pack & { blocks: string[]; connectors: string[]; titles?: Record<string, string> | null; workflows?: WorkflowInfo[] | null })[];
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

const at = (id: string) => `/plans/${encodeURIComponent(id)}`;

export const makePlan = (ask: PlanAsk) => v1<Plan>("/plans", { method: "POST", body: ask });
export const applyPlan = (id: string) => v1<Applied>(`${at(id)}/apply`, { method: "POST" });
export const undoPlan = (id: string) => v1<Applied>(`${at(id)}/undo`, { method: "POST" });
/** An answer nobody waits for: the app forgets old plans by itself too. */
export const dropPlan = (id: string) => v1(at(id), { method: "DELETE" }).catch(() => undefined);
export const planText = (id: string, file: string) => v1<PlanText>(`${at(id)}/files/${idPath(file)}`);
export const writePlanFile = (id: string, file: string, text: string) => v1<Plan>(`${at(id)}/files/${idPath(file)}`, { method: "PUT", body: { text } });

export const planQueries = {
	shelf: () =>
		queryOptions({
			queryKey: ["catalog"],
			queryFn: () => v1<Shelf>("/catalog"),
			staleTime: 60_000,
			refetchInterval: (query) => (query.state.data?.catalog === "loading" ? 1_000 : false),
		}),
	languages: () => queryOptions({ queryKey: ["languages"], queryFn: async () => (await v1<{ languages: Language[] }>("/languages")).languages, staleTime: 60_000 }),
	file: (plan: string, file: string) => queryOptions({ queryKey: ["plan", plan, file], queryFn: () => planText(plan, file), staleTime: Number.POSITIVE_INFINITY }),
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

/** One change of the project's files; every screen then reads the project again. */
export function useProjectChange<Given, Answer>(change: (given: Given) => Promise<Answer>) {
	return useMutation<Answer, ApiError, Given>({ mutationFn: change, onSuccess: useFresh() });
}

/** The first thing the project would not load with, in the check of a plan. */
export const refusal = (plan: Plan) => plan.check?.problems.find((one) => one.severity === "error");

export function useApply() {
	const fresh = useFresh();
	return useMutation({ mutationFn: applyPlan, onSuccess: fresh });
}

export function useUndo() {
	const fresh = useFresh();
	return useMutation({ mutationFn: undoPlan, onSuccess: fresh });
}

/**
 * Writes files of the project, all or none. A result the app would not load with is not written, unless it was
 * already broken in the same way or `force` says so.
 */
export function useWrite() {
	const fresh = useFresh();
	return useMutation({
		mutationFn: async ({ files, force }: { files: Record<string, { text: string; base?: string } | null>; force?: boolean }) => {
			const plan = await makePlan({ do: "write", files });
			const wrong = refusal(plan);
			if (wrong && !force) {
				await dropPlan(plan.id);
				throw new ApiError(422, wrong.code, wrong.message, { suggestion: wrong.suggestion });
			}
			return applyPlan(plan.id);
		},
		onSuccess: fresh,
	});
}
