import type { Definition } from "@/api/types";
import type { Sign } from "@/canvas/Canvas";
import type { Graph } from "@/canvas/graph";
import type { Problem } from "@/edit/api";
import { type Difference, type Written, differences } from "@/edit/change";
import { say } from "@/edit/words";
import { t } from "@/lib/lang";

/** How a person writes an entry, from the top. */
const ORDER = ["$schema", "name", "description", "version", "transaction", "node", "if", "each", "connect", "tags", "input", "trigger", "fail", "message", "inputs", "undo", "steps", "else", "result", "response"];
const rank = (key: string) => (ORDER.indexOf(key) + 1 || ORDER.length + 1);

const isRecord = (value: unknown): value is Written => typeof value === "object" && value !== null && !Array.isArray(value);

/** The proposal with its fields in the order the workflow has them, so only what changed looks changed. */
export function settle<T>(old: unknown, now: T): T {
	if (Array.isArray(now)) {
		const before = Array.isArray(old) ? old : [];
		const named = (name: unknown) => before.find((one) => isRecord(one) && one.name === name);
		return now.map((one, index) => settle(isRecord(one) && typeof one.name === "string" ? named(one.name) : before[index], one)) as T;
	}
	if (!isRecord(now)) return now;
	const before = isRecord(old) ? Object.keys(old).filter((key) => key in now) : [];
	const added = Object.keys(now).filter((key) => !before.includes(key));
	added.sort((a, b) => rank(a) - rank(b));
	return Object.fromEntries([...before, ...added].map((key) => [key, settle(isRecord(old) ? old[key] : undefined, now[key])])) as T;
}

export interface Compared {
	all: Difference[];
	/** How many blocks come in, when nothing else changes. */
	adds: number | null;
	gone: string[];
}

/** The status of an error comes with the block that raises it: it is no change of its own. */
function withErrorsOf(old: Definition, now: Definition): Definition {
	const [was, is] = [old.trigger.http, now.trigger.http];
	if (!isRecord(was) || !isRecord(is)) return now;
	const { errors: _, ...rest } = is;
	return { ...now, trigger: { ...now.trigger, http: settle(was, was.errors === undefined ? rest : { ...rest, errors: was.errors }) } };
}

export function compare(old: Definition, now: Definition): Compared {
	const isBlank = !Object.keys(old.trigger).length && !old.steps.length;
	// What starts a workflow that had nothing is part of what comes in.
	const all = differences(old, now).filter((one) => !(isBlank && one.at === "start:0"));
	const adds = all.filter((one) => one.how === "new").length;
	const others = differences(old, withErrorsOf(old, now)).filter((one) => one.how !== "new" && !(isBlank && one.at === "start:0"));
	return { all, adds: adds && !others.length ? adds : null, gone: all.filter((one) => one.how === "gone").map((one) => one.name) };
}

const short = (text: string) => (text.length > 24 ? `${text.slice(0, 23)}…` : text);

/** What each block of the drawing says of the proposal: new ones are ghosts, and what is wrong wins. */
export function signsOf(graph: Graph, { all }: Compared, problems: Problem[]): Map<string, Sign> {
	const signs = new Map<string, Sign>();
	/** The step inside a transaction is drawn by it. */
	const drawnBy = new Map([...graph.blocks.values()].flatMap((block) => (block.steps ?? []).map((step) => [step.id, block.id] as const)));
	const put = (at: string, sign: Sign) => {
		const holder = drawnBy.get(at);
		if (holder && sign.color === "ghost") {
			// A transaction that is new too is a ghost already.
			if (!signs.has(holder)) signs.set(holder, { color: "data", text: t("entra {name}", { name: graph.blocks.get(at)?.name ?? "" }) });
			return;
		}
		for (const id of [holder ?? at, `${at}/if`]) if (graph.blocks.has(id)) signs.set(id, sign);
	};
	for (const { at, how, from, to } of all) {
		if (!at || how === "gone") continue;
		if (how === "new") put(at, { color: "ghost" });
		else put(at, { color: "data", text: from !== undefined && to !== undefined && !/^[[{]/.test(to) ? `${short(from)} → ${short(to)}` : t("muda"), title: from !== undefined ? `${from} → ${to}` : undefined });
	}
	for (const problem of problems) {
		if (problem.severity !== "error") continue;
		let at = problem.at ?? "start:0";
		while (at.includes("/") && !graph.blocks.has(at)) at = at.slice(0, at.lastIndexOf("/"));
		put(at || "start:0", { color: "red", text: say(problem), title: problem.message });
	}
	return signs;
}
