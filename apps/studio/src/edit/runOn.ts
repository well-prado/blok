import type { RunDetail } from "@/api/types";
import type { Graph } from "@/canvas/graph";
import { stepName } from "@/lib/names";

/**
 * A run on the blocks as they are now. A block that moved has another path, `c2:pix` becomes `c3:pix`,
 * and its name still says which one it is.
 */
export function runOn(run: RunDetail, graph: Graph): RunDetail {
	const paths = new Map<string, string>();
	const known = new Set<string>();
	for (const block of graph.blocks.values()) {
		if (!block.path) continue;
		paths.set(stepName(block.path), block.path);
		known.add(block.path);
	}
	const steps = run.steps.flatMap((step) => {
		const [, own = step.path, item = ""] = /^(.*?)(\[\d+\])?$/.exec(step.path) ?? [];
		if (known.has(own) || step.kind === "undo") return [step];
		const path = paths.get(stepName(own));
		return path ? [{ ...step, path: path + item }] : [];
	});
	return { ...run, steps };
}
