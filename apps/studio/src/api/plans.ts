import { useMutation, useQueryClient } from "@tanstack/react-query";
import { type ApiError, idPath, v1 } from "./client";

/** What a plan is asked to do (docs/guides/studio-api.md, "Bringing something new into the project"). */
export type PlanAsk = { do: "settings"; set: Record<string, unknown> } | { do: "upgrade"; to?: string } | { do: "addAccount"; name: string; connector: string; client?: string };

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
	check?: { ok: boolean; problems: { severity: string; message: string }[] } | null;
}

export interface Applied extends Plan {
	/** What counts only once `blokctl dev` starts again. */
	restart?: string[];
	blokctl?: { installed: boolean; why?: string };
}

export interface PlanText {
	before: string | null;
	after: string | null;
	diff: string;
	conflict: { mine: string; theirs: string } | null;
}

const at = (id: string) => `/plans/${encodeURIComponent(id)}`;

export const makePlan = (ask: PlanAsk) => v1<Plan>("/plans", { method: "POST", body: ask });
export const applyPlan = (id: string) => v1<Applied>(`${at(id)}/apply`, { method: "POST" });
export const undoPlan = (id: string) => v1<Applied>(`${at(id)}/undo`, { method: "POST" });
export const dropPlan = (id: string) => v1(at(id), { method: "DELETE" });
export const planText = (id: string, file: string) => v1<PlanText>(`${at(id)}/files/${idPath(file)}`);
export const writePlanFile = (id: string, file: string, text: string) => v1<Plan>(`${at(id)}/files/${idPath(file)}`, { method: "PUT", body: { text } });

/** One change of the project's files; every screen then reads the project again. */
export function useProjectChange<Given, Answer>(change: (given: Given) => Promise<Answer>) {
	const cache = useQueryClient();
	return useMutation<Answer, ApiError, Given>({ mutationFn: change, onSuccess: () => cache.invalidateQueries() });
}
