import { queryOptions, useMutation, useQueryClient } from "@tanstack/react-query";
import { ApiError, v1 } from "@/api/client";
import type { Definition } from "@/api/types";
import type { Problem } from "@/edit/api";

/** The account of the person's own AI model, without its key (docs/guides/studio-api.md, "Asking for a workflow in words"). */
export type Account = ({ set: false } | { set: true; provider: Provider; model: string; apiBase: string | null }) & {
	/** Of a published app, sealed in this browser; the server keeps none. */
	keptIn?: "computer" | "browser";
};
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

/** A long answer starts before it is known how it ends, so an error may come with status 200. */
export function askFor(body: { file: string; text: string; words: string }, signal: AbortSignal) {
	return v1<Proposal | Needs | Failed>("/ask", { method: "POST", body, signal }).then(settled);
}

interface Failed {
	error: string;
	message: string;
}

export function settled<T extends object>(answer: T | Failed): T {
	if ("error" in answer) throw new ApiError(200, answer.error, answer.message);
	return answer;
}
