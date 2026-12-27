import type { Definition } from "@/api/types";
import { t } from "@/lib/lang";

/** An entry of a workflow as its file writes it. */
export type Written = Record<string, unknown>;

/** Between two entries of a list: before the one at `index`. */
export interface Place {
	/**
	 * The JSON pointer of the list. `/steps/2/conditions/+else` is the "else" that nobody wrote yet, and
	 * `/steps/2/+beside` what runs at the same time as that entry.
	 */
	list: string;
	index: number;
}

export const isRecord = (value: unknown): value is Written => typeof value === "object" && value !== null && !Array.isArray(value);
const keysOf = (pointer: string) =>
	pointer
		.split("/")
		.slice(1)
		.map((key) => key.replaceAll("~1", "/").replaceAll("~0", "~"));

export function get(root: unknown, pointer: string): unknown {
	let value = root;
	for (const key of keysOf(pointer)) value = (value as Written | undefined)?.[key];
	return value;
}

export const entryAt = (definition: Definition, at: string): Written => {
	const entry = get(definition, at);
	return isRecord(entry) ? entry : {};
};

/** `/steps/2/if`, the decision drawn for a step's own rule, is of `/steps/2`. */
export const entryOf = (at: string) => at.replace(/(\/\d+)\/if$/, "$1");

const cutLast = (pointer: string): [string, string] => {
	const at = pointer.lastIndexOf("/");
	return [pointer.slice(0, at), pointer.slice(at + 1)];
};

/** The place before an entry, or after it. What runs at the same time has no order: its place is around the whole group. */
export function beside(at: string, side: "before" | "after"): Place {
	const [list, index] = cutLast(entryOf(at));
	if (list.endsWith("/parallel")) return beside(cutLast(list)[0], side);
	return { list, index: Number(index) + (side === "after" ? 1 : 0) };
}

export const samePlace = (a: Place, b: Place) => a.list === b.list && a.index === b.index;

type List = Written[];

/** The list of a place in a copy that may be changed. Makes the "else" that was not there. */
function listAt(root: Definition, pointer: string): List {
	if (pointer.endsWith("/+else")) {
		const branches = get(root, cutLast(pointer)[0]) as List;
		const last = branches.at(-1);
		if (last && Array.isArray(last.else)) return last.else as List;
		const made: List = [];
		branches.push({ else: made });
		return made;
	}
	if (pointer.endsWith("/+beside")) {
		const at = cutLast(pointer)[0];
		const [holder, index] = cutLast(at);
		const group = get(root, holder) as List;
		if (holder.endsWith("/parallel")) return group;
		const made: List = [group[Number(index)] as Written];
		group[Number(index)] = { parallel: made };
		return made;
	}
	const list = get(root, pointer);
	if (Array.isArray(list)) return list as List;
	const [parent, key] = cutLast(pointer);
	const made: List = [];
	(get(root, parent) as Written)[key] = made;
	return made;
}

const HOLDERS = ["conditions", "parallel", "transaction"];

/** Every entry, those inside others too, in the order they run. */
export function walk(entries: unknown, visit: (entry: Written, list: List) => void) {
	if (!Array.isArray(entries)) return;
	for (const entry of entries as List) {
		if (!isRecord(entry)) continue;
		visit(entry, entries as List);
		for (const branch of Array.isArray(entry.conditions) ? (entry.conditions as List) : []) {
			walk(branch.steps, visit);
			walk(branch.else, visit);
		}
		walk(entry.parallel, visit);
		if ("transaction" in entry) walk(entry.steps, visit);
	}
}

/** What is left with nothing inside goes too: a transaction, an "else", a group of one. */
function tidy(list: unknown) {
	if (!Array.isArray(list)) return;
	for (let index = list.length - 1; index >= 0; index--) {
		const entry = list[index] as Written;
		if (!isRecord(entry)) continue;
		if (Array.isArray(entry.conditions)) {
			for (const branch of entry.conditions as List) {
				tidy(branch.steps);
				tidy(branch.else);
			}
			entry.conditions = (entry.conditions as List).filter((branch) => !(Array.isArray(branch.else) && !branch.else.length));
		}
		if (Array.isArray(entry.parallel)) {
			tidy(entry.parallel);
			if (entry.parallel.length < 2) list.splice(index, 1, ...(entry.parallel as List));
		}
		if ("transaction" in entry) {
			tidy(entry.steps);
			if (!(entry.steps as List | undefined)?.length) list.splice(index, 1);
		}
	}
}

/** Changes a copy, never what it was given. */
export function change(definition: Definition, how: (copy: Definition) => void): Definition {
	const copy = structuredClone(definition);
	how(copy);
	return copy;
}

export function namesOf(definition: Definition): Set<string> {
	const names = new Set<string>();
	walk(definition.steps, (entry) => {
		if (typeof entry.name === "string") names.add(entry.name);
	});
	return names;
}

/** `pix`, or `pix2` when there is one. */
export function freeName(definition: Definition, wanted: string): string {
	const names = namesOf(definition);
	const base = wanted.replace(/[^\w-]+/g, "-").replace(/^-+|-+$/g, "") || t("passo");
	for (let count = 1; ; count++) {
		const name = count === 1 ? base : `${base}${count}`;
		if (!names.has(name)) return name;
	}
}

/** Where an object is in a definition. */
function pointerOf(root: unknown, wanted: unknown, at = ""): string | null {
	if (root === wanted) return at;
	if (typeof root !== "object" || root === null) return null;
	for (const [key, value] of Object.entries(root)) {
		const found = pointerOf(value, wanted, `${at}/${key.replaceAll("~", "~0").replaceAll("/", "~1")}`);
		if (found !== null) return found;
	}
	return null;
}

/** A change, and where the entry it is about ended up. */
export interface Changed {
	definition: Definition;
	at: string | null;
}

function changed(definition: Definition, how: (copy: Definition) => unknown): Changed {
	let entry: unknown;
	const next = change(definition, (copy) => {
		entry = how(copy);
		tidy(copy.steps);
	});
	return { definition: next, at: isRecord(entry) ? pointerOf(next, entry) : null };
}

export const insert = (definition: Definition, place: Place, entry: Written): Changed =>
	changed(definition, (copy) => {
		const made = structuredClone(entry);
		listAt(copy, place.list).splice(place.index, 0, made);
		return made;
	});

export const remove = (definition: Definition, at: string): Definition =>
	changed(definition, (copy) => {
		const [list, index] = cutLast(entryOf(at));
		(get(copy, list) as List).splice(Number(index), 1);
	}).definition;

export const move = (definition: Definition, at: string, place: Place): Changed =>
	changed(definition, (copy) => {
		const [from, index] = cutLast(entryOf(at));
		const source = get(copy, from) as List;
		const entry = source[Number(index)] as Written;
		// Into itself is nowhere.
		if (`${place.list}/`.startsWith(`${entryOf(at)}/`)) return entry;
		const target = listAt(copy, place.list);
		const hole: Written = {};
		source[Number(index)] = hole;
		target.splice(place.index, 0, entry);
		source.splice(source.indexOf(hole), 1);
		return entry;
	});

/** The copy goes after it, under a name of its own. */
export const copyAfter = (definition: Definition, at: string): Changed => {
	const entry = structuredClone(entryAt(definition, entryOf(at)));
	return insertCopy(definition, beside(at, "after"), entry);
};

/** Puts blocks that came from somewhere else, with names nobody has here. */
export const insertCopy = (definition: Definition, place: Place, entry: Written): Changed => {
	const names = namesOf(definition);
	const made = structuredClone(entry);
	walk([made], (one) => {
		if (typeof one.name !== "string") return;
		const base = one.name.replace(/\d+$/, "") || one.name;
		let name = one.name;
		for (let count = 2; names.has(name); count++) name = `${base}${count}`;
		names.add(name);
		one.name = name;
	});
	return insert(definition, place, made);
};

/** Writes a field of an entry, or of the workflow with `at` empty. `undefined` takes it out. */
export const write = (definition: Definition, at: string, path: string[], value: unknown): Definition =>
	change(definition, (copy) => {
		let target = get(copy, at) as Written;
		const last = path.at(-1);
		if (!isRecord(target) || last === undefined) return;
		for (const key of path.slice(0, -1)) {
			if (!isRecord(target[key]) && !Array.isArray(target[key])) target[key] = {};
			target = target[key] as Written;
		}
		if (value === undefined) delete target[last];
		else target[last] = value;
	});

const NAME_READ = (name: string) => new RegExp(`(\\$\\{\\s*)${name.replace(/[.*+?^$()|[\]\\{}]/g, "\\$&")}(?=[\\s.[}])`, "g");

/** Gives an entry another name, and tells who reads it. */
export const rename = (definition: Definition, at: string, name: string): Definition =>
	change(definition, (copy) => {
		const entry = get(copy, at) as Written;
		const old = entry.name;
		entry.name = name;
		if (typeof old !== "string" || !old || old === name) return;
		const read = NAME_READ(old);
		const all = (value: unknown): unknown => {
			if (typeof value === "string") return value.replace(read, `$1${name}`);
			if (Array.isArray(value)) return value.map(all);
			if (isRecord(value)) return Object.fromEntries(Object.entries(value).map(([key, one]) => [key, all(one)]));
			return value;
		};
		Object.assign(copy, all(copy));
	});

/** Puts a step in a transaction of its own. */
export const wrap = (definition: Definition, at: string): Changed =>
	changed(definition, (copy) => {
		const [list, index] = cutLast(at);
		const entries = get(copy, list) as List;
		const entry = entries[Number(index)] as Written;
		entries[Number(index)] = { transaction: typeof entry.name === "string" ? entry.name : t("tudo"), steps: [entry] };
		return entry;
	});

/** Takes the transaction from around its steps. */
export const unwrap = (definition: Definition, at: string): Definition =>
	change(definition, (copy) => {
		const [list, index] = cutLast(at);
		const entries = get(copy, list) as List;
		entries.splice(Number(index), 1, ...((entries[Number(index)]?.steps as List | undefined) ?? []));
	});

export const kindOf = (entry: Written) => HOLDERS.find((key) => key in entry) ?? ("wait" in entry ? "wait" : "fail" in entry ? "fail" : "step");

/** The entries that ran before one, for the data it may read. */
export function before(definition: Definition, at: string): Written[] {
	const wanted = get(definition, entryOf(at));
	// The other ways out of a rule did not run, and what runs beside it has not ended.
	const apart = new Set<Written>();
	for (const { 0: way, 1: own, index } of at.matchAll(/\/(?:conditions|parallel)\/(\d+)/g)) {
		const list = get(definition, at.slice(0, index) + way.slice(0, way.lastIndexOf("/"))) as List;
		const others = list.filter((_, other) => other !== Number(own));
		walk(way.startsWith("/conditions") ? [{ conditions: others }] : others, (entry) => apart.add(entry));
	}
	const seen: Written[] = [];
	let found = false;
	walk(definition.steps, (entry) => {
		if (entry === wanted) found = true;
		if (!found && !apart.has(entry) && typeof entry.name === "string") seen.push(entry);
	});
	return seen;
}

export interface Difference {
	/** Its place now, or null when it left. */
	at: string | null;
	name: string;
	how: "new" | "changed" | "gone";
	/** What changed: `prazo 15m, agora 30m`. */
	from?: string;
	to?: string;
}

/** What a person changed, block by block. A block is known by its name. */
export function differences(old: Definition, now: Definition): Difference[] {
	const list = (definition: Definition) => {
		const all = new Map<string, Written>();
		walk(definition.steps, (entry) => {
			const kind = kindOf(entry);
			const name = typeof entry.name === "string" ? entry.name : typeof entry.transaction === "string" ? entry.transaction : kind === "fail" ? String(entry.fail) : kind;
			let key = name;
			for (let count = 2; all.has(key); count++) key = `${name} ${count}`;
			all.set(key, entry);
		});
		return all;
	};
	const [before, after] = [list(old), list(now)];
	/** Its own fields: a block inside it is told apart. */
	const own = (entry: Written) => {
		const { steps: _, parallel: __, conditions, ...rest } = entry;
		return { ...rest, ...(Array.isArray(conditions) ? { regra: (conditions as List).map((branch) => branch.if ?? t("senão")) } : {}) };
	};
	const found: Difference[] = [];
	const { steps: _, ...head } = now;
	const { steps: __, ...oldHead } = old;
	if (JSON.stringify(head) !== JSON.stringify(oldHead)) found.push({ at: "start:0", name: t("início"), how: "changed", ...firstChange(oldHead, head) });
	for (const [name, entry] of after) {
		const was = before.get(name);
		const at = pointerOf(now, entry);
		if (!was) found.push({ at, name, how: "new" });
		else if (JSON.stringify(own(was)) !== JSON.stringify(own(entry))) found.push({ at, name, how: "changed", ...firstChange(own(was), own(entry)) });
	}
	for (const name of before.keys()) if (!after.has(name)) found.push({ at: null, name, how: "gone" });
	return found;
}

function firstChange(old: unknown, now: unknown): { from?: string; to?: string } {
	const say = (value: unknown) => (value === undefined ? t("nada") : typeof value === "string" ? value : JSON.stringify(value));
	if (isRecord(old) && isRecord(now)) {
		const keys = [...new Set([...Object.keys(old), ...Object.keys(now)])].filter((key) => JSON.stringify(old[key]) !== JSON.stringify(now[key]));
		const [key] = keys;
		if (keys.length === 1 && key) return firstChange(old[key], now[key]);
		return {};
	}
	return { from: say(old), to: say(now) };
}

/** The name of a step that got another node: the new node's, where the old one was only its node's and nobody reads it. */
export function nameAfter(definition: Definition, old: Written, now: Written): unknown {
	const { name } = old;
	const given = String(old.node).split("/").pop()?.split("@")[0] ?? "";
	const plain = typeof name === "string" && (name === given || (name.startsWith(`${given}-`) && /^\d+$/.test(name.slice(given.length + 1))));
	const read = JSON.stringify(definition).match(/\$\{[^}]*\}/g)?.some((one) => one.split(/[^\w-]+/).includes(String(name)));
	return plain && !read ? now.name : name;
}
