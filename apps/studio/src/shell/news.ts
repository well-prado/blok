import type { RunRow } from "@/api/types";
import { isOpen } from "@/canvas/silhouette";

export type News = "failed" | "stuck" | "running";

/** What the last run of each workflow says of it. */
export function newsOf(recent: RunRow[], stuck: RunRow[]): Map<string, News> {
	const news = new Map<string, News>();
	const seen = new Set<string>();
	for (const run of recent) {
		if (run.status === "running") news.set(run.workflow, "running");
		if (seen.has(run.workflow) || isOpen(run.status)) continue;
		seen.add(run.workflow);
		if (run.status === "failed" && !news.has(run.workflow)) news.set(run.workflow, "failed");
	}
	for (const run of stuck) news.set(run.workflow, "stuck");
	return news;
}
