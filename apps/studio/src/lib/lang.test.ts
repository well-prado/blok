import { readdirSync, readFileSync } from "node:fs";
import { join, relative } from "node:path";
import { parseSync } from "vite";
import { describe, expect, it } from "vitest";
import { EN } from "./en";
import { say, spoken } from "./lang";

/** The same in both languages. */
const NAMES = /^(App|BLOK|Canvas|English|K|Logs|Português|PromQL|Studio|Workflows?|ana|apiKey|blok_studio_…|blokctl .*|h|s|\d+[mh])$/;
/** Where a component takes a text that people read. */
const READ = new Set(["aria-label", "label", "line", "note", "placeholder", "title"]);

const SRC = join(import.meta.dirname, "..");
const files = readdirSync(SRC, { recursive: true, encoding: "utf8" })
	.filter((file) => /\.tsx?$/.test(file) && !/\.test\.|^test[\\/]|^lib[\\/](en|lang)\.ts$/.test(file))
	.map((file) => join(SRC, file));

type Node = { type?: string; start: number; [key: string]: unknown };
const isNode = (value: unknown): value is Node => typeof value === "object" && value !== null;

/** What a person could read in the code: its texts, and whether `t` takes each one. */
function texts(file: string) {
	const code = readFileSync(file, "utf8");
	const found: { text: string; said: boolean; read: boolean; where: string }[] = [];
	const walk = (node: unknown, said: boolean, read = false) => {
		if (Array.isArray(node)) return node.forEach((one) => walk(one, said));
		if (!isNode(node)) return;
		const add = (text: string, isSaid = said) => found.push({ text, said: isSaid, read: read || node.type === "JSXText", where: `${relative(SRC, file)}:${code.slice(0, node.start).split("\n").length}` });
		if (/^(Import|TS(?!As|NonNull|Satisfies))/.test(node.type ?? "")) return;
		if (node.type === "JSXText" || (node.type === "Literal" && typeof node.value === "string")) return void add(String(node.value).trim() || String(node.value));
		if (node.type === "JSXAttribute") return walk(node.value, false, READ.has(String((node.name as Node).name)) || (String((node.name as Node).name) === "name" && /^[A-ZÀ-Ý]/.test(String((node.value as Node | null)?.value ?? ""))));
		if (node.type === "TemplateElement") return void add((node.value as { cooked: string }).cooked, false);
		if (node.type === "CallExpression" && isNode(node.callee) && node.callee.name === "t") {
			const [text, ...values] = node.arguments as Node[];
			walk(text, true);
			return walk(values, false);
		}
		for (const [key, value] of Object.entries(node)) if (key !== "type") walk(value, false);
	};
	walk(parseSync(file, code).program, false);
	return found;
}

const all = files.flatMap(texts);

describe("the two languages", () => {
	it("follows the first one of the browser that Studio speaks", () => {
		expect([["pt-BR", "en"], ["en-GB", "pt"], ["es", "pt-PT"], ["fr"], []].map(spoken)).toEqual(["pt", "en", "pt", "en", "en"]);
	});

	it("puts the values in, and hides what tells two uses apart", () => {
		expect([say("pt", "{passed} de {size}", { passed: 2, size: 3 }), say("en", "{passed} de {size}", { passed: 2, size: 3 })]).toEqual(["2 de 3", "2 of 3"]);
		expect([say("pt", "Sair|session"), say("en", "Sair|session")]).toEqual(["Sair", "Sign out"]);
	});

	it("has the same values in both", () => {
		const values = (text: string) => [...new Set(text.match(/\{\w+\}/g))].sort();
		expect(Object.entries(EN).filter(([pt, en]) => values(pt).join() !== values(en).join())).toEqual([]);
	});

	it("says each text through t", () => {
		const known = new Set(Object.keys(EN).filter((text) => /^[A-ZÀ-Ý]|\s/.test(text)));
		const alone = all.filter(({ text, said, read }) => !said && !NAMES.test(text) && ((read && /\p{L}/u.test(text)) || /[À-ÖØ-öø-ÿ]/.test(text) || known.has(text)));
		expect(alone.map(({ text, where }) => `${where} ${text}`)).toEqual([]);
	});

	it("leaves no word that only the Portuguese has", () => {
		const words = (text: string) => text.toLowerCase().match(/\p{L}{2,}/gu) ?? [];
		const portuguese = new Set(Object.keys(EN).flatMap(words));
		for (const word of Object.values(EN).flatMap(words)) portuguese.delete(word);
		// The keys of people's data, the dates of the browser, and what the code calls things.
		const kept = new Set(["nome", "titulo", "de", "retention.age", "POST /session", "DELETE /session", "/session", "phone-logo", "ar"]);
		const left = all.filter(({ text, said }) => !said && !kept.has(text) && words(text).some((word) => portuguese.has(word)));
		expect(left.map(({ text, where }) => `${where} ${text}`)).toEqual([]);
	});

	it("keeps no text that nothing says", () => {
		const said = new Set(all.filter((one) => one.said).map((one) => one.text));
		expect(Object.keys(EN).filter((text) => !said.has(text) && !said.has(text.trim()))).toEqual([]);
	});
});
