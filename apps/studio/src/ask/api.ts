import { queryOptions, useMutation, useQueryClient } from "@tanstack/react-query";
import { type ApiError, v1 } from "@/api/client";
import type { Definition } from "@/api/types";
import type { Problem } from "@/edit/api";

/** The account of the person's own AI model, without its key (docs/guides/studio-api.md, "Asking for a workflow in words"). */
export type Account = { set: false } | { set: true; provider: Provider; model: string; apiBase: string | null };
export type Provider = "anthropic" | "openai";

export interface NewAccount {
	provider: Provider;
	apiKey?: string;
	model?: string;
	apiBase?: string;
}

export interface Proposal {
	definition: Definition;
	problems: Problem[];
	needs?: undefined;
}

/** What the project has to bring before the workflow can be written. */
export interface Needs {
	needs: { kind: "connector" | "node"; name: string };
}

export const accountQuery = () => queryOptions({ queryKey: ["ai", "key"], queryFn: () => v1<Account>("/ai/key"), staleTime: 60_000, retry: false });

/** Saves the account, or forgets it with `null`. What the person may do changes with it. */
export function useKeepAccount() {
	const cache = useQueryClient();
	return useMutation<Account, ApiError, NewAccount | null>({
		mutationFn: (account) => (account ? v1("/ai/key", { method: "PUT", body: account }) : v1("/ai/key", { method: "DELETE" })),
		onSuccess: (account) => {
			cache.setQueryData(accountQuery().queryKey, account);
			return cache.invalidateQueries({ queryKey: ["about"] });
		},
	});
}

export const askFor = (body: { file: string; text: string; words: string }, signal: AbortSignal) => v1<Proposal | Needs>("/ask", { method: "POST", body, signal });
