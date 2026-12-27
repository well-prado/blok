import { queryOptions, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { ApiError, idPath, v1 } from "./client";
import type { Checked, NodeDetail, NodePage, NodeRow, TestRun, TestsKnown } from "./types";

export type NodeKind = "project" | "builtin" | "block" | "catalog";

/** The most the API gives at once. */
const PAGE = 200;

interface Shelf {
	nodes: NodeRow[];
	catalog: NodePage["catalog"];
}

/** Every node of these sources. The catalog's come in a few pages, asked at the same time. */
async function readShelf(from: NodeKind[]): Promise<Shelf> {
	const ask = (skip: number) => v1<NodePage>("/nodes", { query: { from: from.join(","), limit: PAGE, skip } });
	const first = await ask(0);
	const pages = Math.max(0, Math.ceil(first.total / PAGE) - 1);
	const rest = await Promise.all(Array.from({ length: pages }, (_, index) => ask((index + 1) * PAGE)));
	return { nodes: [first, ...rest].flatMap((page) => page.nodes), catalog: first.catalog };
}

export const nodeQueries = {
	shelf: (from: NodeKind[]) =>
		queryOptions({
			queryKey: ["nodes", from],
			queryFn: () => readShelf(from),
			staleTime: from.includes("catalog") ? 600_000 : 10_000,
			// The app fetches its catalog the first time somebody asks.
			refetchInterval: (query) => (from.includes("catalog") && query.state.data?.catalog === "loading" ? 1_000 : false),
		}),
	node: (id: string) => queryOptions({ queryKey: ["node", id], queryFn: () => v1<NodeDetail>(`/nodes/${idPath(id)}`) }),
	tests: (on: boolean) => queryOptions({ queryKey: ["tests"], queryFn: () => v1<TestsKnown>("/tests"), enabled: on, staleTime: 10_000 }),
	testRun: (id: string | undefined) =>
		queryOptions({
			queryKey: ["tests", "run", id],
			queryFn: () => v1<TestRun>(`/tests/runs/${id}`),
			enabled: !!id,
			refetchInterval: (query) => (query.state.data && query.state.data.state !== "running" ? false : 500),
		}),
};

export type TestKind = "cases" | "properties" | "proofs";

const wait = (ms: number) => new Promise((done) => setTimeout(done, ms));

/** The app runs one set of tests at a time: a second waits for its turn for a while. */
async function start(kind: TestKind, only: string): Promise<TestRun> {
	for (let left = 20; ; left--) {
		try {
			return await v1<TestRun>("/tests", { method: "POST", body: { kind, only: [only] } });
		} catch (error) {
			if (!(error instanceof ApiError) || error.code !== "tests_running" || left === 0) throw error;
			await wait(500);
		}
	}
}

/** Runs a node's own tests as the terminal does, one kind after the other. */
export function useNodeTests(id: string) {
	const cache = useQueryClient();
	const [left, setLeft] = useState<TestKind[]>([]);
	const [run, setRun] = useState<string>();
	const [ended, setEnded] = useState<Partial<Record<TestKind, TestRun>>>({});
	const now = useQuery(nodeQueries.testRun(run)).data;
	const next = useMutation({
		mutationFn: (kind: TestKind) => start(kind, id),
		onSuccess: (started) => setRun(started.id),
		onError: () => setLeft([]),
	});
	const kind = left[0];
	const { mutate } = next;
	useEffect(() => {
		if (kind) mutate(kind);
	}, [kind, mutate]);
	useEffect(() => {
		if (!kind || !now || now.state === "running" || now.id !== run) return;
		setEnded((before) => ({ ...before, [kind]: now }));
		setRun(undefined);
		setLeft((before) => before.slice(1));
		cache.invalidateQueries({ queryKey: ["node", id] });
		cache.invalidateQueries({ queryKey: ["tests"], exact: true });
	}, [cache, id, kind, now, run]);
	return {
		start: (kinds: TestKind[]) => {
			setEnded({});
			setLeft(kinds);
		},
		running: kind,
		run: run ? now : undefined,
		ended,
		error: next.error,
	};
}

/** What the last tests said, as a list tells it. */
export const failing = (last: Checked | null | undefined) => !!last && !last.ok && !last.stale;
