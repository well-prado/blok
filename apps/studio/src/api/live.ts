import { useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { liveUrl } from "./client";
import { queries } from "./hooks";
import type { RunDetail, StepState } from "./types";

interface StepNews {
	runId: string;
	path: string;
	node?: string;
	state: StepState;
	atMs: number;
	durationMs?: number;
	error?: string;
}

/** The run after one step's news. Values do not travel with news: they come with the whole run. */
export function withNews(detail: RunDetail, news: StepNews): RunDetail {
	const index = detail.steps.findIndex((step) => step.path === news.path);
	const before = detail.steps[index];
	const startedAtMs = before?.startedAtMs ?? news.atMs - (news.durationMs ?? 0);
	const step = {
		...(before ?? { path: news.path, kind: "step" as const, node: news.node, attempts: 1, input: { kept: false }, output: { kept: false } }),
		state: news.state,
		startedAtMs,
		durationMs: news.durationMs,
		error: news.error,
	};
	const steps = index < 0 ? [...detail.steps, step] : detail.steps.with(index, step);
	return { ...detail, steps };
}

/** Follows an open run: its steps change in the cache as they happen. */
export function useLiveRun(id: string | undefined, open: boolean) {
	const cache = useQueryClient();
	useEffect(() => {
		if (!id || !open) return;
		const { queryKey } = queries.run(id);
		const stream = new EventSource(liveUrl({ run: id }));
		const read = (event: Event) => JSON.parse((event as MessageEvent<string>).data);
		stream.addEventListener("run", (event) => cache.setQueryData<RunDetail>(queryKey, (old) => ({ ...old, ...read(event) })));
		stream.addEventListener("step", (event) => {
			const news = read(event) as StepNews;
			cache.setQueryData<RunDetail>(queryKey, (old) => old && withNews(old, news));
			// What the step returned is read once it ended.
			if (news.state !== "running") cache.invalidateQueries({ queryKey });
		});
		stream.addEventListener("state", () => cache.invalidateQueries({ queryKey }));
		stream.addEventListener("reset", () => cache.invalidateQueries({ queryKey }));
		stream.addEventListener("end", () => {
			stream.close();
			cache.invalidateQueries({ queryKey });
			cache.invalidateQueries({ queryKey: ["runs"] });
		});
		return () => stream.close();
	}, [cache, id, open]);
}

/** Reads a workflow's runs again when one of them starts or ends. */
export function useLiveWorkflow(id: string | undefined) {
	const cache = useQueryClient();
	useEffect(() => {
		if (!id) return;
		const stream = new EventSource(liveUrl({ workflow: id }));
		let due: ReturnType<typeof setTimeout> | undefined;
		// Many runs at once make one read.
		const again = () => {
			due ??= setTimeout(() => {
				due = undefined;
				cache.invalidateQueries({ queryKey: ["runs"] });
			}, 400);
		};
		stream.addEventListener("state", again);
		stream.addEventListener("reset", again);
		return () => {
			clearTimeout(due);
			stream.close();
		};
	}, [cache, id]);
}
