import { describe, expect, it } from "vitest";
import type { Schema } from "@/api/types";
import { diffLines, groups, left } from "@/plans/files";
import { firstCode, idOf, portsText, readErrors, readPorts, sample, writable } from "./write";

const schema = { type: "object", required: ["cliente"], properties: { cliente: { type: "string", minLength: 3 }, vezes: { type: "integer" } }, additionalProperties: false } as Schema;

describe("the fields of a block, as text", () => {
	it("are written and read back the same", () => {
		expect(portsText(schema)).toBe("cliente: texto\nvezes?: inteiro");
		expect(readPorts(portsText(schema), schema)).toEqual({ schema });
	});
	it("keep what a type says until it is changed", () => {
		const read = readPorts("cliente?: texto\nvezes: número", schema);
		expect(read).toMatchObject({ schema: { required: ["vezes"], properties: { cliente: { minLength: 3 }, vezes: { type: "number" } } } });
	});
	it("say what cannot be read", () => {
		expect(readPorts("cliente: gente", undefined)).toEqual({ error: "“gente” não é um tipo" });
		expect(readPorts("dois nomes: texto", undefined)).toEqual({ error: "“dois nomes: texto” não é um campo" });
		expect(readPorts("a, a", undefined)).toEqual({ error: "a está duas vezes" });
	});
	it("do not mind accents", () => expect(readPorts("n: numero", undefined)).toMatchObject({ schema: { properties: { n: { type: "number" } } } }));
	it("take the errors with or without commas", () => expect(readErrors("a, b  a\nc")).toEqual(["a", "b", "c"]));
});

describe("the first code", () => {
	const output = { type: "object", required: ["ok", "nome"], properties: { ok: { type: "boolean" }, nome: { type: "string" }, extra: { type: "number" } } } as Schema;
	it("answers what the output takes", () => {
		expect(sample(output)).toEqual({ ok: true, nome: "texto" });
		expect(firstCode("a.mjs", "execute(input, _ctx) {\n  return { ok: true, echo: input };\n}", output)).toBe('execute(input, ctx) {\n  return { ok: true, nome: "texto" };\n}');
		expect(firstCode("a.py", '    return {"ok": True, "echo": input}\n', output)).toBe('    return {"ok": True, "nome": "texto"}\n');
		expect(firstCode("a.go", "whatever", output)).toBe("whatever");
	});
	it("answers nothing when nothing comes out", () => expect(firstCode("a.mjs", "return { ok: true };", { type: "object" })).toBe("return {};"));
});

it("makes a node's id out of what a person calls it", () => {
	expect([idOf("Cobrança com Pix", "Minha Loja"), idOf("pix/cobrar@2", "loja"), idOf("  ", "loja")]).toEqual(["minha-loja/cobranca-com-pix@1", "pix/cobrar@2", ""]);
});

it("offers the languages there are, and how to install the others", () => {
	const one = (runtimeId: string, ready: boolean) => ({ runtimeId, displayName: "", ready, enabled: false, requirements: [{ binary: "x", installInstruction: "install x", outcome: { status: ready ? "installed" : "missing" } }] });
	expect(writable([one("native", true), one("runtime.go", false), one("runtime.nodejs", true)])).toEqual([
		{ value: "nodejs", text: "JavaScript", ready: true, install: undefined },
		{ value: "go", text: "Go", ready: false, install: "install x" },
	]);
});

describe("a plan", () => {
	const file = (name: string, change: "added" | "changed" = "added") => ({ file: name, change, conflict: false, lines: { added: 1, removed: 0 } });
	it("counts a block once and a test never", () => {
		const all = groups([file("nodes/v1/a/a.contract.json"), file("nodes/v1/a/a.mjs"), file("workflows/v1/b/b.json"), file("workflows/v1/b/b.test.json"), file("blok.json", "changed")]);
		expect(all.map(([kind, files]) => [kind, files.length])).toEqual([
			["workflows", 1],
			["nodes", 1],
			["changed", 1],
			["other", 2],
		]);
	});
	it("shows a diff without its head", () => {
		expect(diffLines("--- a\n+++ b\n@@ -1 +1 @@\n a\n-b\n+c\n")).toEqual([{ text: "a" }, { text: "b", change: "-" }, { text: "c", change: "+" }]);
	});
	it("tells what is left to do", () => {
		expect(left('Added x\nConnection "slack": blokctl connection add slack --name slack\nNext: blokctl connection add slack --name slack\nNext: Do that')).toEqual({ connect: ["slack"], steps: ["Do that"] });
	});
});
