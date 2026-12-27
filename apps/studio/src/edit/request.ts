import type { Definition } from "@/api/types";
import { type Written, isRecord } from "./change";
import { whereOf } from "./fields";

export type Part = "body" | "query" | "params";

/** What a try has to say of the request: the body, or what the address holds. */
export function partsOf(definition: Definition): Part[] {
	const http = definition.trigger?.http;
	if (!isRecord(http)) return ["body"];
	const hasParams = /\/[:*]\w/.test(String(http.path ?? ""));
	return [...(hasParams ? (["params"] as const) : []), whereOf("http", http)];
}

function valueOf(schema: unknown): unknown {
	if (!isRecord(schema)) return "";
	if (schema.default !== undefined) return schema.default;
	if (Array.isArray(schema.enum) && schema.enum.length) return schema.enum[0];
	const type = Array.isArray(schema.type) ? schema.type.find((one) => one !== "null") : schema.type;
	if (type === "object" || schema.properties) return Object.fromEntries(Object.entries(isRecord(schema.properties) ? schema.properties : {}).map(([name, one]) => [name, valueOf(one)]));
	if (type === "array") return [];
	if (type === "number" || type === "integer") return 0;
	return type === "boolean" ? false : "";
}

/** `['page[size]']`, `.title` or `.0` at the start of what is left of a path. */
const KEY = /^(?:\.([\w-]+)|\[(?:'([^']*)'|"([^"]*)")\])/;

/** The paths under `request.<part>` that a workflow reads, each as its keys. */
function readsOf(definition: Definition, part: Part): string[][] {
	const found: string[][] = [];
	for (const [, inside = ""] of JSON.stringify(definition).replaceAll('\\"', '"').matchAll(/\$\{([^}]*)\}/g))
		for (const one of inside.matchAll(new RegExp(`\\brequest\\.${part}(?![\\w-])`, "g"))) {
			const keys: string[] = [];
			let rest = inside.slice(one.index + one[0].length);
			for (let key = KEY.exec(rest); key; key = KEY.exec(rest)) {
				keys.push(key[1] ?? key[2] ?? key[3] ?? "");
				rest = rest.slice(key[0].length);
			}
			if (keys.length) found.push(keys);
		}
	return found;
}

function put(group: Written, [key = "", ...rest]: string[]) {
	if (!rest.length) {
		if (!Object.hasOwn(group, key)) group[key] = "";
		return;
	}
	const next = rest[0] ?? "";
	// `items.0.id` reads a list, and `items.length` how long one is.
	const isList = /^\d+$/.test(next) || next === "length";
	if (!Object.hasOwn(group, key) || group[key] === "") group[key] = isList ? [] : {};
	const inside = group[key];
	if (isList && Array.isArray(inside)) {
		if (rest.length > 1 && !inside.length) inside.push({});
		if (rest.length > 1 && isRecord(inside[0])) put(inside[0], rest.slice(1));
		return;
	}
	if (isRecord(inside)) put(inside, rest);
}

/** What a request could be: the fields the start asks for, then the ones the blocks read, all empty. */
export function requestFor(definition: Definition, part: Part): Written {
	const http = definition.trigger?.http;
	const schema = part === "params" ? undefined : isRecord(http) ? http[part] : definition.input;
	const asked = isRecord(schema) && !("$ref" in schema) ? valueOf({ type: "object", ...schema }) : {};
	const made: Written = isRecord(asked) ? structuredClone(asked) : {};
	if (part === "params" && isRecord(http)) for (const [, name = ""] of String(http.path ?? "").matchAll(/\/[:*](\w+)/g)) made[name] = "";
	for (const keys of readsOf(definition, part)) put(made, keys);
	return made;
}
