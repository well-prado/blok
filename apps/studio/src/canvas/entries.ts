import type { Definition, EntryView, WorkflowInfo } from "@/api/types";

type Written = Record<string, unknown>;
const list = (value: unknown) => (Array.isArray(value) ? (value as Written[]) : []);
const text = (value: unknown) => (typeof value === "string" ? value : undefined);

/**
 * The blocks of a version that is no longer loaded, from the definition its run kept. They carry the same
 * step paths as the engine's; the lines of the file are not known any more.
 */
export function entriesOf(definition: Pick<Definition, "steps">): EntryView[] {
	const all = (entries: Written[], at: string, prefix: string): EntryView[] => entries.map((entry, index) => one(entry, index, `${at}/${index}`, prefix));
	const one = (entry: Written, index: number, at: string, prefix: string): EntryView => {
		const inside = (kind: string) => `${prefix}${kind}${index}:`;
		if ("conditions" in entry) {
			return {
				at,
				kind: "conditions",
				branches: list(entry.conditions).map((branch, number) => {
					const here = `${at}/conditions/${number}`;
					const key = "else" in branch ? "else" : "steps";
					return { at: here, if: text(branch.if), entries: all(list(branch[key]), `${here}/${key}`, inside("c")) };
				}),
			};
		}
		if ("parallel" in entry) return { at, kind: "parallel", entries: list(entry.parallel).map((branch, number) => one(branch, number, `${at}/parallel/${number}`, inside("p"))) };
		if ("transaction" in entry) return { at, kind: "transaction", entries: all(list(entry.steps), `${at}/steps`, inside("t")) };
		if ("wait" in entry) return { at, kind: "wait", path: prefix + (text(entry.name) ?? `__wait:${index}`) };
		if ("fail" in entry) return { at, kind: "fail" };
		const name = text(entry.name) ?? "";
		return {
			at,
			kind: "step",
			path: prefix + name,
			node: text(entry.node),
			calls: text(entry.node)?.startsWith("workflows/") ? text(entry.node) : undefined,
			off: entry.off === true,
			onError: all(list(entry.onError), `${at}/onError`, prefix),
			undo: all(list(entry.undo), `${at}/undo`, `undo:${name}:`),
		};
	};
	return all(list(definition.steps), "/steps", "");
}

/** What a list would say of a workflow that is no longer loaded. */
export function infoOf(id: string, definition: Definition): WorkflowInfo {
	const triggers = Object.entries(definition.trigger ?? {}).map(([kind, trigger]) => {
		const one = (trigger ?? {}) as Written;
		const of = kind === "http" ? `${one.method} ${one.path}` : (one.schedule ?? one.name ?? one.on ?? one.tool ?? "");
		return { kind, of };
	});
	return { id, name: definition.name, description: null, version: null, triggers };
}
