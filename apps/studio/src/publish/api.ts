import { queryOptions, useQuery } from "@tanstack/react-query";
import { type ApiError, idPath, v1 } from "@/api/client";
import { useCan } from "@/api/hooks";
import type { WorkflowInfo } from "@/api/types";
import { type Problem, fileOf, idOf } from "@/edit/api";
import { nameOf } from "@/edit/names";

export interface WaitingFile {
	file: string;
	action: "create" | "edit" | "delete" | "move";
	from: string | null;
	added: number;
	removed: number;
	/** It is in the repository, and not in the project's folder of it. */
	outside: boolean;
}

export interface Pull {
	number: number;
	url: string;
	title: string;
}

export type Way = "pull_request" | "merge";

/** What was saved in the project's repository and is not deployed yet. */
export interface Waiting {
	repository: string;
	/** Studio's branch, and the one that is deployed. */
	branch: string;
	into: string;
	protected: boolean;
	ways: Way[];
	/** The way this project publishes. */
	how: Way;
	/** Null when nothing waits. */
	head: string | null;
	files: WaitingFile[];
	pull: Pull | null;
	tests: { state: "passed" | "failed" | "running" | "none" | "unknown"; list: { name: string; state: "passed" | "failed" | "running"; url: string | null }[] };
	/** Null while the server does not know. */
	conflict: boolean | null;
	problems: Problem[];
}

export const publishing = {
	waiting: (every = 60_000) => queryOptions<Waiting, ApiError>({ queryKey: ["publish"], queryFn: () => v1<Waiting>("/publish"), refetchInterval: every }),
	file: (file: string, head: string) =>
		queryOptions({ queryKey: ["publish", "file", file, head], queryFn: () => v1<{ diff: string }>(`/publish/files/${idPath(file)}`), staleTime: Number.POSITIVE_INFINITY }),
};

export type Published = { how: "pull_request"; made: boolean; pull: Pull } | { how: "merge"; commit: string | null; url?: string };

export const publish = (body: { head: string; how: Way; message?: string; anyway?: boolean }) => v1<Published>("/publish", { method: "POST", body });
export const discard = (head: string) => v1<{ discarded: string }>("/publish", { method: "DELETE", query: { head } });

/** What waits, where this Studio publishes; nothing anywhere else. */
export function useWaiting(): Waiting | undefined {
	const { publish: may } = useCan();
	const { data } = useQuery({ ...publishing.waiting(), enabled: !!may });
	return may && data?.head ? data : undefined;
}

export const isWorkflow = (file: string) => /^workflows\/v\d+\/.+\.json$/.test(file) && !file.endsWith(".test.json");

/** The app's workflows with what waits said on each; one that was saved and is not deployed comes too. */
export function withWaiting(known: WorkflowInfo[], waiting: Waiting | undefined): WorkflowInfo[] {
	if (!waiting) return known;
	const files = waiting.files.filter((one) => !one.outside);
	const by = new Map<string, WorkflowInfo["waits"]>();
	for (const { file, action, from } of files) {
		if (from) by.set(from, "gone");
		by.set(file, action === "delete" ? "gone" : action === "edit" ? "changed" : "new");
	}
	const fileOfInfo = (one: WorkflowInfo) => one.file ?? fileOf(one.id);
	const there = new Set(known.map(fileOfInfo));
	const fresh = [...by].filter(([file, how]) => how !== "gone" && isWorkflow(file) && !there.has(file));
	return [
		...known.map((one) => ({ ...one, waits: by.get(fileOfInfo(one)) })),
		...fresh.map(([file, waits]) => ({ id: idOf(file), name: nameOf(idOf(file)), description: null, version: null, triggers: [], language: "json" as const, file, waits })),
	];
}

/** Whether a merge is refused, and by what: the server decides, this says it before the button is pressed. */
export function barred(waiting: Waiting): "problems" | "conflict" | "failed" | "running" | null {
	if (waiting.problems.some((one) => one.severity === "error")) return "problems";
	if (waiting.conflict) return "conflict";
	return waiting.tests.state === "failed" || waiting.tests.state === "running" ? waiting.tests.state : null;
}
