import { t } from "@/lib/lang";

/** Only one `${..}`, with nothing around it. */
const ONLY = /^\$\{([^}]*)\}$/;

export const isData = (value: unknown) => typeof value === "string" && ONLY.test(value.trim());
export const readsAny = (value: unknown) => typeof value === "string" && value.includes("${");

/** What a field shows of a value: data by its path, a text as it is, the rest as JSON. */
export function shown(value: unknown): string {
	if (value === undefined) return "";
	return typeof value === "string" ? value : JSON.stringify(value);
}

/** The value of what a person wrote, by the type its node takes. */
export function parsed(text: string, type?: unknown): unknown {
	if (text === "") return undefined;
	const types = Array.isArray(type) ? type : type === undefined ? [] : [type];
	const takesText = types.includes("string") || (types.length === 0 && !/^\s*[[{]/.test(text) && !/^(true|false|null|-?\d+(\.\d+)?)$/.test(text.trim()));
	if (takesText || readsOnlyText(text)) return text;
	try {
		return JSON.parse(text);
	} catch {
		// The check says what is wrong with it: a person in the middle of a number is not refused.
		return text;
	}
}

const readsOnlyText = (text: string) => isData(text) || (readsAny(text) && !/^\s*[[{]/.test(text));

export interface Rule {
	left: string;
	how: string;
	right: string;
}

export const HOWS = [
	{ value: "==", text: t("igual a") },
	{ value: "!=", text: t("diferente de") },
	{ value: "<", text: t("menor que") },
	{ value: "<=", text: t("até") },
	{ value: ">", text: t("maior que") },
	{ value: ">=", text: t("a partir de") },
];

const RULE = /^\s*(\$\{[^}]*\})\s*(==|!=|<=|>=|<|>)\s*([^&|]+?)\s*$/;

/** `${risco.score} < 70` in its three parts; a longer rule stays whole. */
export function ruleOf(text: unknown): Rule | null {
	const parts = typeof text === "string" ? RULE.exec(text) : null;
	if (!parts) return null;
	const [, left = "", how = "", right = ""] = parts;
	return { left, how, right: right.replace(/^(["'])(.*)\1$/, "$2") };
}

export function ruleText({ left, how, right }: Rule): string {
	const plain = /^(true|false|null|-?\d+(\.\d+)?)$/.test(right) || readsAny(right);
	return `${left} ${how} ${plain ? right : `"${right.replaceAll('"', '\\"')}"`}`;
}

export interface Datum {
	/** What goes in the field: `pedido.rows.0.id`. */
	path: string;
	/** What the last run had there. */
	sample: unknown;
}

const MOST_IN_ONE = 40;

/** The values inside a value, by path, down to what a field takes. */
export function pathsIn(value: unknown, start: string, depth = 5): Datum[] {
	const found: Datum[] = [];
	const go = (one: unknown, path: string, left: number) => {
		if (found.length >= MOST_IN_ONE) return;
		if (typeof one !== "object" || one === null || left === 0) {
			found.push({ path, sample: one });
			return;
		}
		if (Array.isArray(one)) {
			found.push({ path, sample: one });
			if (one.length && typeof one[0] === "object") go(one[0], `${path}.0`, left - 1);
			return;
		}
		for (const [key, inside] of Object.entries(one)) go(inside, /^[\w-]+$/.test(key) ? `${path}.${key}` : `${path}['${key}']`, left - 1);
	};
	go(value, start, depth);
	return found;
}

interface Schema {
	type?: unknown;
	properties?: Record<string, Schema>;
	items?: Schema;
	example?: unknown;
}

/** An empty value of a schema's shape: the fields a step has before it ever ran. */
export function shapeOf(schema: unknown, depth = 4): unknown {
	const one = (schema ?? {}) as Schema;
	if (one.properties && depth > 0) return Object.fromEntries(Object.entries(one.properties).map(([key, inside]) => [key, shapeOf(inside, depth - 1)]));
	if (one.items && depth > 0) return [shapeOf(one.items, depth - 1)];
	return undefined;
}
