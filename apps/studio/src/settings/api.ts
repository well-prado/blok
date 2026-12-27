import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type ApiError, app, v1 } from "@/api/client";
import { applyPlan, makePlan, undoPlan, useProjectChange } from "@/api/plans";
import { t } from "@/lib/lang";

export interface Setting {
	key: string;
	value: unknown;
	/** `blok.json`, `default` or the variable that sets it. */
	from: string;
	editable: boolean;
	counts: "now" | "published" | "restart";
}

export interface Settings {
	app: { name: string; version?: string };
	blok: { running: string; project: string | null; newest: string | null };
	database: "sqlite" | "postgres" | "memory";
	workers: boolean;
	journalSealed: boolean;
	alwaysHidden: string[];
	restart: string[];
	settings: Setting[];
}

export const useSettings = () => useQuery({ queryKey: ["settings"], queryFn: () => v1<Settings>("/settings") });

export const useSet = () =>
	useProjectChange(async (set: Record<string, unknown>) => {
		const { id } = await makePlan({ do: "settings", set });
		return applyPlan(id);
	});
export const useUnset = () => useProjectChange((id: string) => undoPlan(id));

export interface Language {
	runtimeId: string;
	displayName: string;
	enabled: boolean;
	ready: boolean;
	requirements: { binary: string; docsUrl?: string; installInstruction: string; outcome: { status: string; version?: string } }[];
}

export const useLanguages = () =>
	useQuery({ queryKey: ["languages"], queryFn: async () => (await v1<{ languages: Language[] }>("/languages")).languages, refetchInterval: 10_000 });

export interface Edge {
	enabled: boolean;
	routes?: { hosts: string[]; upstreams: { address: string; reachable?: boolean; resting?: boolean }[]; static: string | null }[];
	certificates?: { file: string; hosts: string[]; daysLeft: number | null; expiresSoon: boolean }[];
	uncoveredHosts?: string[];
	acme?: { running: boolean; message: string | null; certificates: { hosts?: string[]; host?: string; daysLeft?: number | null }[] } | null;
	lastError?: { at: string; message: string } | null;
}

export const useEdge = () => useQuery({ queryKey: ["edge"], queryFn: () => app<Edge>("/edge"), refetchInterval: 15_000 });

interface Counted {
	wouldDelete: number;
	open: number;
}

/** Every run that started until now. One that starts meanwhile stays. */
const until = (at: number) => ({ untilMs: at });

export const useDeletable = (at: number) =>
	useQuery({ queryKey: ["runs", "deletable", at], queryFn: () => v1<Counted>("/runs/delete", { method: "POST", body: { filter: until(at), dryRun: true } }) });

export function useDeleteRuns(at: number) {
	const cache = useQueryClient();
	return useMutation<{ deleted: number; kept: Record<string, number> }, ApiError, void>({
		mutationFn: async () => {
			let deleted = 0;
			let kept: Record<string, number> = {};
			// The API deletes a page of them and says whether there are more.
			for (;;) {
				const answer = await v1<{ deleted: number; more?: boolean; kept?: Record<string, number> }>("/runs/delete", { method: "POST", body: { filter: until(at), reason: t("Studio: apagar todas") } });
				deleted += answer.deleted;
				kept = answer.kept ?? {};
				if (!answer.more || !answer.deleted) return { deleted, kept };
			}
		},
		onSettled: () => cache.invalidateQueries(),
	});
}
