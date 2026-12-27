import type { Definition } from "@/api/types";
import type { TableColumn } from "@/tables/api";
import { type Written, change, entryAt } from "./change";

/** The nodes that run a query of the project (`queries/<name>.sql`). */
const QUERY_NODES = ["db/query@1", "db/write@1", "db/touch@1"];

/** The query a block runs. Undefined: it runs none, or a run chooses which. */
export function queryOf(entry: Written): string | undefined {
	if (!QUERY_NODES.includes(String(entry.node))) return undefined;
	const name = (entry.inputs as Written | undefined)?.query ?? "";
	return typeof name === "string" && !name.includes("${") ? name : undefined;
}

export const writes = (entry: Written) => entry.node !== "db/query@1";
/** It runs in another database, whose tables the Studio does not know. */
export const elsewhere = (entry: Written) => !!(entry.connect as Written | undefined)?.db;

export type Word = { text: string; as?: "key" | "param" | "text" | "note" };

const WORDS = /(--[^\n]*|\/\*[\s\S]*?(?:\*\/|$))|('(?:[^']|'')*(?:'|$))|("(?:[^"]|"")*(?:"|$))|(::)|:([a-z_]\w*)|([a-z_]\w*)/gi;
const KEYS = new Set(
	"select from where and or not in is null as on join left right inner outer full cross group order by having limit offset distinct union all insert into values update set delete returning with case when then else end exists between like ilike asc desc true false conflict do nothing using cast coalesce filter over partition for skip locked interval".split(" "),
);

/** The text of a query in words, to color them. */
export function wordsOf(text: string): Word[] {
	const words: Word[] = [];
	const put = (piece: string, as?: Word["as"]) => {
		const last = words.at(-1);
		if (!piece) return;
		if (last && last.as === as) last.text += piece;
		else words.push({ text: piece, as });
	};
	let at = 0;
	for (const found of text.matchAll(WORDS)) {
		const [whole, note, quoted, , , param, word] = found;
		put(text.slice(at, found.index));
		put(whole, note ? "note" : quoted ? "text" : param ? "param" : word && KEYS.has(word.toLowerCase()) ? "key" : undefined);
		at = found.index + whole.length;
	}
	put(text.slice(at));
	return words;
}

/** The same, line by line: a comment may go over many. */
export function linesOfWords(text: string): Word[][] {
	const lines: Word[][] = [[]];
	for (const word of wordsOf(text)) {
		word.text.split("\n").forEach((piece, index) => {
			if (index) lines.push([]);
			if (piece) lines.at(-1)?.push({ text: piece, as: word.as });
		});
	}
	return lines;
}

/** The `:name` a query takes, each once, as `blokctl` reads them. */
export function paramsOf(text: string): string[] {
	const names = [...text.matchAll(WORDS)].flatMap((found) => found[5] ?? []);
	return [...new Set(names)];
}

/** What a block gives its query, once the query takes `now`: one that only changed its name keeps its value. */
export function paramsFor(old: Written, was: string[], now: string[]): Written {
	const [gone, come] = [was.filter((one) => !now.includes(one)), now.filter((one) => !was.includes(one))];
	const renamed = gone.length === 1 && come.length === 1 ? { [come[0] as string]: old[gone[0] as string] } : {};
	const all: Written = { ...old, ...renamed };
	return Object.fromEntries(now.filter((name) => all[name] !== undefined).map((name) => [name, all[name]]));
}

const quoted = (name: string) => (/^[a-z_][a-z0-9_]*$/.test(name) && !KEYS.has(name) ? name : `"${name}"`);
const MOST = 8;

/** A first query on a table: a row by its key, or a new row. */
export function starter(table: string, columns: TableColumn[], write: boolean): string {
	const open = columns.filter((column) => !column.hidden);
	const key = open.find((column) => column.key);
	const param = (column: TableColumn) => `:${column.name.replace(/\W/g, "_")}`;
	if (!write) {
		const names = open.slice(0, MOST).map((column) => quoted(column.name));
		return `select ${names.join(", ") || "*"}\nfrom ${quoted(table)}\n${key ? `where ${quoted(key.name)} = ${param(key)}` : "limit 50"}\n`;
	}
	const rest = columns.filter((column) => !column.key);
	const needed = rest.filter((column) => !column.nullable);
	const into = needed.length ? needed : rest;
	const back = key ? `\nreturning ${quoted(key.name)}` : "";
	return `insert into ${quoted(table)} (${into.map((column) => quoted(column.name)).join(", ")})\nvalues (${into.map(param).join(", ")})${back}\n`;
}

/** A name nobody has: `pedidos/cliente`, then `pedidos/cliente-2`. */
export function freeQuery(wanted: string, taken: (name: string) => boolean): string {
	for (let next = 1; ; next++) {
		const name = next === 1 ? wanted : `${wanted}-${next}`;
		if (!taken(name)) return name;
	}
}

export const goodName = (name: string) => name.split("/").every((part) => /^[\w-]+$/.test(part));

/** One word of a line in the place of another. */
export function mended(text: string, line: number | null, from: string, to: string): string {
	const word = new RegExp(`(?<![\\w$])${from.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}(?![\\w$])`, "gi");
	return text
		.split("\n")
		.map((one, index) => (line === null || index === line - 1 ? one.replace(word, () => to) : one))
		.join("\n");
}

/** The block with another query, or other values for it. */
export function withQuery(definition: Definition, at: string, query: string, params: Written): Definition {
	return change(definition, (copy) => {
		const entry = entryAt(copy, at);
		const { params: _, ...inputs } = (entry.inputs ?? {}) as Written;
		entry.inputs = { ...inputs, query, ...(Object.keys(params).length ? { params } : {}) };
	});
}

/** Where each query is run, as pointers to the blocks. */
export function usesOf(definition: Definition): { at: string; query: string; entry: Written }[] {
	const found: { at: string; query: string; entry: Written }[] = [];
	const see = (value: unknown, at: string) => {
		if (Array.isArray(value)) return value.forEach((one, index) => see(one, `${at}/${index}`));
		if (typeof value !== "object" || !value) return;
		const entry = value as Written;
		const query = queryOf(entry);
		if (query) found.push({ at, query, entry });
		for (const key of ["conditions", "steps", "else", "parallel", "transaction", "undo", "onError"]) if (key in entry) see(entry[key], `${at}/${key}`);
	};
	see(definition.steps, "/steps");
	return found;
}
