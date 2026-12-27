import type { EntryView, RunStatus, StepState, WorkflowInfo } from "@/api/types";
import type { Fill, RunLook, Shape } from "@/ds";
import { t } from "@/lib/lang";
import { letterOf, lookOf } from "@/lib/triggers";

export const LOOK: Record<RunStatus, RunLook> = {
	running: "run",
	queued: "wait",
	waiting: "wait",
	retrying: "retry",
	unwinding: "undone",
	stuck: "stuck",
	completed: "ok",
	failed: "fail",
	compensated: "undone",
	cancelled: "off",
	abandoned: "off",
	stopped: "off",
};

/** The words of a state; the ones the look already says stay out. */
export const WORD: Partial<Record<RunStatus, string>> = {
	queued: t("Na fila"),
	unwinding: t("Desfazendo"),
	cancelled: t("Cancelada"),
	abandoned: t("Abandonada"),
	stopped: t("Parada"),
};

const OPEN: RunStatus[] = ["running", "queued", "waiting", "retrying", "unwinding"];
/** Whether more may still happen in it by itself. */
export const isOpen = (status: RunStatus) => OPEN.includes(status);

interface Letter {
	letter: string;
	/** The paths of the steps it stands for. */
	paths: string[];
}

export type PathState = Pick<{ path: string; state: StepState }, "path" | "state">;

const bare = (path: string) => path.replace(/\[\d+\]/g, "");

function pathsOf(entry: EntryView): string[] {
	const inside = [...(entry.entries ?? []), ...(entry.branches ?? []).flatMap((branch) => branch.entries)];
	return [...(entry.path ? [entry.path] : []), ...inside.flatMap(pathsOf)];
}

/** The way through the blocks: of a decision, the branch the run took, or the first one. */
function letters(entries: EntryView[], ran: Set<string> | null): Letter[] {
	return entries.flatMap((entry): Letter[] => {
		switch (entry.kind) {
			case "wait":
				return [{ letter: "w", paths: pathsOf(entry) }];
			case "transaction":
				return [{ letter: "t", paths: pathsOf(entry) }];
			case "parallel":
				return [{ letter: "s", paths: pathsOf(entry) }];
			case "fail":
				return [];
			case "conditions": {
				const taken = ran && entry.branches?.find((branch) => branch.entries.some((one) => pathsOf(one).some((path) => ran.has(path))));
				const inside = letters((taken ?? entry.branches?.[0])?.entries ?? [], ran);
				return [{ letter: "d", paths: inside.flatMap((one) => one.paths) }, ...inside];
			}
			default:
				return [{ letter: entry.calls ? "s" : "b", paths: pathsOf(entry) }];
		}
	});
}

const startLetter = (workflow: Pick<WorkflowInfo, "triggers"> | undefined) => letterOf(lookOf(workflow?.triggers[0]).shape);

export function shapeOf(workflow: WorkflowInfo, entries: EntryView[] | undefined): Shape {
	return startLetter(workflow) + (workflow.shape ?? (entries ? letters(entries, null).map((one) => one.letter).join("") : ""));
}

/** A run drawn small: its workflow's blocks, each with the state its steps had. */
export function drawRun(
	workflow: Pick<WorkflowInfo, "triggers"> | undefined,
	entries: EntryView[] | undefined,
	status: RunStatus,
	path: PathState[],
): { shape: Shape; fills: Fill[] } {
	const states = new Map<string, StepState>();
	for (const step of path) {
		const key = bare(step.path);
		// Of a step that ran for each item, the one that did not go well is the news.
		if (!states.has(key) || step.state !== "succeeded") states.set(key, step.state);
	}
	const known: Letter[] = entries
		? letters(entries, new Set(states.keys()))
		: path.map((step) => ({ letter: step.state === "waiting" ? "w" : "b", paths: [bare(step.path)] }));
	const undone = status === "compensated" || status === "unwinding" || status === "stuck";
	const failedAt = known.findIndex((one) => one.letter !== "d" && one.paths.some((key) => states.get(key) === "failed"));
	const ranAt = known.findLastIndex((one) => one.paths.some((key) => (states.get(key) ?? "not_run") !== "not_run"));
	const fills = known.map(({ letter, paths }, index): Fill => {
		const own = paths.map((key) => states.get(key)).filter((state) => state && state !== "not_run");
		// A decision only chooses: what goes wrong after it is not its own.
		if (letter === "d") return own.length ? "done" : "idle";
		if (own.includes("failed")) return "fail";
		if (own.includes("interrupted")) return status === "cancelled" ? "idle" : "fail";
		if (own.includes("running") || own.includes("waiting")) return status === "retrying" ? "fail" : "live";
		// The list has no news of a wait that ended: what came after it says so.
		if (!own.length) return letter === "w" && index < ranAt ? "done" : "idle";
		// The API's list does not say which steps were undone: the ones that can be are drawn so.
		if (undone && letter === "t" && (failedAt < 0 || index < failedAt)) return "undone";
		return "done";
	});
	return { shape: startLetter(workflow) + known.map((one) => one.letter).join(""), fills: ["start", ...fills] };
}
