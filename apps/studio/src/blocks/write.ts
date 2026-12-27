import type { Language } from "@/api/plans";
import type { NodeContract, Schema } from "@/api/types";
import { t } from "@/lib/lang";
import { typeWord } from "./words";

/** A type as a person writes it, and its schema. */
const WRITTEN: Record<string, Schema> = {
	[t("texto")]: { type: "string" },
	[t("número")]: { type: "number" },
	[t("inteiro")]: { type: "integer" },
	[t("sim ou não")]: { type: "boolean" },
	[t("data|day")]: { type: "string", format: "date" },
	[t("data e hora")]: { type: "string", format: "date-time" },
	[t("e-mail")]: { type: "string", format: "email" },
	[t("endereço")]: { type: "string", format: "uri" },
	id: { type: "string", format: "uuid" },
	[t("objeto")]: { type: "object" },
	[t("lista")]: { type: "array" },
	[t("lista de textos")]: { type: "array", items: { type: "string" } },
	[t("lista de números")]: { type: "array", items: { type: "number" } },
	[t("lista de objetos")]: { type: "array", items: { type: "object" } },
	[t("qualquer valor")]: {},
};

const flat = (text: string) => text.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase().trim();
const BY_WORD = new Map(Object.entries(WRITTEN).map(([word, schema]) => [flat(word), schema]));

/** As the lists say it, but a whole number is told from any other. */
const wordOf = (schema: Schema) => (schema.type === "integer" && !schema.enum && schema.const === undefined ? t("inteiro") : typeWord(schema));

/** The fields of a schema, one in each line: `cliente: texto`, and `nota?: número` for one that may be left out. */
export function portsText(schema: Schema | undefined): string {
	const required = new Set(schema?.required);
	return Object.entries(schema?.properties ?? {})
		.map(([name, of]) => `${name}${required.has(name) ? "" : "?"}: ${wordOf(of)}`)
		.join("\n");
}

/** What a person wrote, as a schema. A field whose type was not touched keeps all its schema says. */
export function readPorts(text: string, before: Schema | undefined): { schema: Schema } | { error: string } {
	const properties: Record<string, Schema> = {};
	const required: string[] = [];
	for (const line of text.split(/[\n,]/)) {
		if (!line.trim()) continue;
		const [, name, optional, word = t("texto")] = /^\s*([\w$-]+)(\?)?\s*(?::\s*(.*?)\s*)?$/.exec(line) ?? [];
		if (!name) return { error: t("“{line}” não é um campo", { line: line.trim() }) };
		if (name in properties) return { error: t("{name} está duas vezes", { name }) };
		const old = before?.properties?.[name];
		const schema = old && flat(wordOf(old)) === flat(word) ? old : BY_WORD.get(flat(word));
		if (!schema) return { error: t("“{word}” não é um tipo", { word }) };
		properties[name] = schema;
		if (!optional) required.push(name);
	}
	const { required: _, properties: __, ...rest } = before ?? {};
	return { schema: { ...rest, type: "object", properties, ...(required.length ? { required } : null) } };
}

export const readErrors = (text: string) => [...new Set(text.split(/[\s,]+/).filter(Boolean))];

/** A value that fits a schema, to start a test or a handler with. */
export function sample(schema: Schema | undefined): unknown {
	if (!schema) return null;
	if (schema.const !== undefined) return schema.const;
	if (schema.enum) return schema.enum[0];
	const some = (schema.anyOf ?? schema.oneOf)?.[0];
	if (some) return sample(some);
	const type = Array.isArray(schema.type) ? schema.type[0] : schema.type;
	switch (type) {
		case "string":
			return { date: "2026-01-01", "date-time": "2026-01-01T00:00:00Z", email: "ana@example.com", uri: "https://example.com", uuid: "00000000-0000-4000-8000-000000000000" }[schema.format ?? ""] ?? t("texto");
		case "number":
		case "integer":
			return (schema as { minimum?: number }).minimum ?? 1;
		case "boolean":
			return true;
		case "array":
			return [];
		case "object": {
			const needed = new Set(schema.required);
			return Object.fromEntries(Object.entries(schema.properties ?? {}).flatMap(([name, of]) => (needed.has(name) ? [[name, sample(of)]] : [])));
		}
		default:
			return null;
	}
}

const PYTHON = (value: unknown): string => {
	if (value === null) return "None";
	if (typeof value === "boolean") return value ? "True" : "False";
	if (Array.isArray(value)) return `[${value.map(PYTHON).join(", ")}]`;
	if (typeof value === "object") return `{${Object.entries(value as object).map(([name, one]) => `${JSON.stringify(name)}: ${PYTHON(one)}`).join(", ")}}`;
	return JSON.stringify(value);
};

const SCRIPT = (value: unknown) => `{ ${Object.entries(value as object).map(([name, one]) => `${/^[A-Za-z_$][\w$]*$/.test(name) ? name : JSON.stringify(name)}: ${JSON.stringify(one)}`).join(", ")} }`.replace("{  }", "{}");

/** The first code of a node, answering something its output takes. A language not known here keeps the terminal's. */
export function firstCode(file: string, scaffold: string, output: Schema): string {
	const value = sample(output) as object;
	if (/\.(mjs|js|ts)$/.test(file)) return scaffold.replace(/return \{.*\};/, `return ${SCRIPT(value)};`).replace(/_ctx/, "ctx");
	if (file.endsWith(".py")) return scaffold.replace(/return \{.*\}/, `return ${PYTHON(value)}`);
	return scaffold;
}

export interface Case {
	name: string;
	input: unknown;
	expect: { output?: unknown; error?: string } & Record<string, unknown>;
}

export interface TestFile {
	node: string;
	cases: Case[];
}

/** `Cobrar Pix` as the name of a node: `loja/cobrar-pix@1`. */
export function idOf(name: string, app: string): string {
	const [path = "", version = "1"] = name.trim().split("@");
	const parts = path
		.split("/")
		.map((part) => flat(part).replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, ""))
		.filter(Boolean);
	if (parts.length === 1) parts.unshift(flat(app).replace(/[^a-z0-9]+/g, "-") || "app");
	return parts.length < 2 ? "" : `${parts.join("/")}@${version || "1"}`;
}

/** The languages a node may be written in here, by what `blokctl new node --runtime` calls them. */
const NAMES: Record<string, string> = {
	bun: "TypeScript",
	nodejs: "JavaScript",
	python3: "Python",
	go: "Go",
	rust: "Rust",
	ruby: "Ruby",
	php: "PHP",
	java: "Java",
	kotlin: "Kotlin",
	elixir: "Elixir",
	csharp: "C#",
	dart: "Dart",
	swift: "Swift",
};

export function writable(languages: Language[]): { value: string; text: string; ready: boolean; install?: string }[] {
	const by = new Map(languages.map((one) => [one.runtimeId.replace("runtime.", ""), one]));
	return Object.entries(NAMES).flatMap(([value, text]) => {
		const one = by.get(value);
		if (!one) return [];
		return [{ value, text, ready: one.ready, install: one.requirements.find((need) => need.outcome.status !== "installed")?.installInstruction }];
	});
}

/** JSON as the project writes it. */
export const pretty = (value: unknown, like = "") => `${JSON.stringify(value, null, /^\t/m.test(like) ? "\t" : 2)}\n`;

export function readJson<T>(text: string | undefined): T | undefined {
	try {
		return text === undefined ? undefined : (JSON.parse(text) as T);
	} catch {
		return undefined;
	}
}

/** The contract with the closed output every node must have. */
export const closed = (contract: NodeContract): NodeContract => ({ ...contract, output: { ...contract.output, additionalProperties: false } as Schema });
