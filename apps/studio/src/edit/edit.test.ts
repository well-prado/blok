import { describe, expect, it } from "vitest";
import type { Definition, RunDetail, WorkflowInfo } from "@/api/types";
import { entriesOf, infoOf } from "@/canvas/entries";
import { buildGraph } from "@/canvas/graph";
import { tree } from "@/lib/names";
import { fileOf, idOf, rulesOf } from "./api";
import { before, beside, copyAfter, differences, insert, move, nameAfter, remove, rename, unwrap, wrap } from "./change";
import { requestOf } from "./data";
import { diff, linesOf } from "./lines";
import { blank, drafted, freeId, idFor, slug } from "./names";
import { runOn } from "./runOn";
import { readText, textOf, wrongLine } from "./useDraft";
import { parsed, pathsIn, ruleOf, ruleText } from "./values";
import { besideOf } from "./DataInput";
import { linesOfWords, mended, paramsFor, paramsOf, starter, usesOf, withQuery } from "./sql";
import { fixOf, say } from "./words";

const step = (name: string, inputs: Record<string, unknown> = {}) => ({ name, node: "id/uuid@1", inputs });
const flow = (...steps: unknown[]): Definition => ({ name: "pedidos/pagar", trigger: { http: { method: "POST", path: "/p" } }, steps });
const names = (definition: Definition) => definition.steps.map((one) => (one as { name?: string }).name);

describe("changing the blocks", () => {
	it("puts a block in its place and says where it is", () => {
		const made = insert(flow(step("a"), step("b")), beside("/steps/0", "after"), step("c"));
		expect(names(made.definition)).toEqual(["a", "c", "b"]);
		expect(made.at).toBe("/steps/1");
	});

	it("moves a block forward and back", () => {
		const three = flow(step("a"), step("b"), step("c"));
		expect(names(move(three, "/steps/0", { list: "/steps", index: 3 }).definition)).toEqual(["b", "c", "a"]);
		expect(names(move(three, "/steps/2", { list: "/steps", index: 0 }).definition)).toEqual(["c", "a", "b"]);
		expect(names(three)).toEqual(["a", "b", "c"]);
	});

	it("runs another block beside one, and tidies it when one is left", () => {
		const both = insert(flow(step("a")), { list: "/steps/0/+beside", index: 1 }, step("b")).definition;
		expect(both.steps).toEqual([{ parallel: [step("a"), step("b")] }]);
		expect(remove(both, "/steps/0/parallel/1").steps).toEqual([step("a")]);
	});

	it("puts a step in a transaction and takes it out", () => {
		const held = wrap(flow(step("a"), step("b")), "/steps/1");
		expect(held.definition.steps[1]).toMatchObject({ transaction: expect.anything(), steps: [step("b")] });
		expect(unwrap(held.definition, "/steps/1").steps).toEqual([step("a"), step("b")]);
	});

	it("renames a step where others read it, and only it", () => {
		const read = flow(step("a"), step("b", { x: "${a.id} de ${ab.id}", y: "${a}" }));
		const now = rename(read, "/steps/0", "novo");
		expect(now.steps[1]).toMatchObject({ inputs: { x: "${novo.id} de ${ab.id}", y: "${novo}" } });
	});

	it("gives a copy a name of its own", () => {
		expect(names(copyAfter(flow(step("a")), "/steps/0").definition)).toEqual(["a", "a2"]);
	});

	it("knows what ran before a block, on its own branch only", () => {
		const branches = flow(step("a"), { conditions: [{ if: "${a.id} == 1", steps: [step("sim")] }, { else: [step("nao"), step("fim")] }] });
		expect(before(branches, "/steps/1/conditions/1/else/1").map((one) => one.name)).toEqual(["a", "nao"]);
	});

	it("says what changed, block by block", () => {
		const said = differences(flow(step("a", { x: 1 }), step("b")), flow(step("a", { x: 2 }), step("c")));
		expect(said.map((one) => [one.how, one.name.split(".")[0]?.split(" ")[0]])).toEqual(expect.arrayContaining([["gone", "b"], ["new", "c"]]));
		expect(said.some((one) => one.how === "changed" && one.name.startsWith("a"))).toBe(true);
	});
});

describe("what a field holds", () => {
	it("reads a number, a text and data as what they are", () => {
		expect(parsed("12", ["integer"])).toBe(12);
		expect(parsed("12", ["string"])).toBe("12");
		expect(parsed("${a.id}", ["integer"])).toBe("${a.id}");
		expect(parsed("", ["string"])).toBeUndefined();
	});

	it("reads a rule and writes the same one", () => {
		const rule = ruleOf("${risco.score} < 70");
		expect(rule).toMatchObject({ how: "<", right: "70" });
		expect(rule && ruleText(rule)).toBe("${risco.score} < 70");
		expect(ruleOf("${a} == 1 && ${b} == 2")).toBeNull();
	});

	it("lists the data of a value, with samples", () => {
		expect(pathsIn({ rows: [{ id: 7 }] }, "a").find((one) => one.path === "a.rows.0.id")?.sample).toBe(7);
	});

	it("mends an error that has no answer", () => {
		const problem = { code: "missing-status", severity: "error" as const, workflow: "", at: null, step: null, field: null, suggestion: null, message: 'step can fail with "sem_caixa", and the trigger gives that no status' };
		expect((fixOf(problem, flow())?.definition.trigger.http as { errors: unknown }).errors).toMatchObject({ sem_caixa: expect.any(Number) });
	});
});

describe("files", () => {
	it("turns what was typed into a name", () => {
		expect(slug(" Pagar com Pix! ")).toBe("pagar-com-pix");
		expect(slug("Pedidos / Ação")).toBe("pedidos/acao");
		expect(slug("../../etc")).toBe("etc");
		expect(idFor("pedidos", "Novo")).toBe("workflows/pedidos/novo@1");
	});

	it("goes from an id to its file and back", () => {
		for (const id of ["workflows/pedidos/pagar@1", "workflows/oi@2"]) expect(idOf(fileOf(id))).toBe(id);
		expect(fileOf("workflows/a/b@1")).toBe("workflows/v1/a/b/b.json");
		expect(blank("workflows/a/b@1").$schema).toBe("../../../../.blok/project-workflow.schema.json");
	});

	it("finds a free name", () => {
		expect(freeId("workflows/a-copia@1", new Set(["workflows/a-copia@1"]))).toBe("workflows/a-copia-2@1");
	});

	it("lists what is only a draft, and not the drafts of files there are", () => {
		const draft = (file: string, isNew: boolean) => ({ file, hash: "", fileChanged: false, new: isNew, savedAtMs: 0 });
		const found = drafted([draft("workflows/v1/a/b/b.json", true), draft("workflows/v1/c/c.json", false), draft("workflows/v1/d/d.test.json", true)], []);
		expect(found.map((one) => one.id)).toEqual(["workflows/a/b@1"]);
	});

	it("shows a folder that holds nothing yet", () => {
		const root = tree([{ id: "workflows/a/b@1" } as WorkflowInfo], ["novo", "a"]);
		expect(root.folders.map((one) => [one.path, one.total])).toEqual([["a", 1], ["novo", 0]]);
		expect(root.total).toBe(1);
	});

	it("does not take a broken text for a workflow", () => {
		expect(readText("{ nope")).toBeNull();
		expect(readText(textOf(flow(step("a"))))).toEqual(flow(step("a")));
	});
});

describe("the text", () => {
	it("says the line where it stops being JSON", () => {
		expect(wrongLine('{\n  "a": 1,\n  oops\n}')).toBe(3);
		expect(wrongLine('{\n  "a": 1\n')).toBe(2);
		expect(wrongLine("{}")).toBeUndefined();
	});

	it("knows the lines of each block", () => {
		const definition = flow(step("a"), step("b"));
		const at = linesOf(definition).get("/steps/1");
		const lines = JSON.stringify(definition, null, 2).split("\n").slice((at?.first ?? 0) - 1, at?.last);
		expect(JSON.parse(lines.join("\n"))).toEqual(step("b"));
	});

	it("shows only what changed, with what is around", () => {
		const lines = diff("a\nb\nc\nd\ne\nf\ng", "a\nb\nc\nX\ne\nf\ng", 1);
		expect(lines.map((one) => `${one.change ?? " "}${one.text}`)).toEqual([" c", "-d", "+X", " e"]);
		expect(diff("a", "a")).toEqual([]);
	});
});

it("puts a run on blocks that moved since", () => {
	const moved = flow(step("novo"), { conditions: [{ if: "${novo.id} == 1", steps: [step("pix")] }] });
	const graph = buildGraph({ workflow: infoOf("workflows/a@1", moved), definition: moved, entries: entriesOf(moved) });
	const own = [...graph.blocks.values()].find((block) => block.name === "pix")?.path;
	const run = { run: {}, steps: [{ path: "pix", kind: "step" }, { path: "saiu", kind: "step" }] } as unknown as RunDetail;
	expect(runOn(run, graph).steps.map((one) => one.path)).toEqual([own]);
});

describe("what the first walk through the Studio found", () => {
	const http = (definition: Definition) => (definition.trigger as { http: { errors?: Record<string, number> } }).http;
	const problem = (code: string) => ({ code: "missing-status", severity: "warning", message: `step "a" can end with "${code}" and the trigger gives it no status` }) as never;

	it("answers each common error with the status that says whose fault it is", () => {
		expect(http(fixOf(problem("invalid_input"), flow(step("a")))!.definition).errors).toEqual({ invalid_input: 400 });
		expect(fixOf(problem("rate_limited"), flow(step("a")))!.text).toBe("Responder 429");
		expect(fixOf(problem("provider_rejected"), flow(step("a")))!.text).toBe("Responder 502");
	});

	it("says each problem in Portuguese, the one of a query by its name", () => {
		const said = (code: string, message: string) => say({ code, message, severity: "error" } as never);
		expect(said("bad-query", 'workflows/a@1: step "g": there is no queries/pedidos/novo.sql.')).toBe("a consulta pedidos/novo não existe");
		expect(said("bad-query", 'step "g": queries/g.sql takes ["id", "de"]; missing ["id"], unknown [].')).toBe("falta id");
		expect(said("bad-query", 'step "g": queries/g.sql takes []; missing [], unknown ["x"].')).toBe("a consulta não usa x");
		expect(said("unreadable-file", "workflows/v1/a/a.json: trigger.http: missing field `path` at line 3")).toBe("falta path");
		expect(said("a-code-of-tomorrow", "Something in English.")).toBe("algo aqui não está certo");
	});

	it("offers the fields the start asks for when the run lost its request", () => {
		const body = { type: "object", properties: { titulo: { type: "string" } } };
		expect(requestOf("[REDACTED]", body)).toEqual({ body: { titulo: undefined } });
		expect(requestOf({ method: "POST", body: "[REDACTED]", params: { id: "1" } }, body)).toEqual({ body: { titulo: undefined }, params: { id: "1" } });
		expect(requestOf({ method: "POST", body: { titulo: "Oi" }, query: {} }, body)).toEqual({ body: { titulo: "Oi" } });
	});

	it("opens the data beside the field, or under it, never over it", () => {
		const field = { left: 400, right: 640, top: 300, bottom: 332 };
		expect(besideOf(field, { w: 1400, h: 900 })).toEqual({ left: 648, top: 240 });
		expect(besideOf(field, { w: 900, h: 900 })).toEqual({ left: 92, top: 240 });
		expect(besideOf({ ...field, left: 200, right: 440 }, { w: 700, h: 900 })).toEqual({ left: 200, top: 338 });
	});

	it("gives a swapped block its new name, but keeps one a person chose or another block reads", () => {
		const now = { name: "slug", node: "text/slug@1" };
		expect(nameAfter(flow(step("uuid")), step("uuid"), now)).toBe("slug");
		expect(nameAfter(flow(step("uuid-2")), step("uuid-2"), now)).toBe("slug");
		expect(nameAfter(flow(step("pedido")), step("pedido"), now)).toBe("pedido");
		expect(nameAfter(flow(step("uuid"), step("b", { text: "${uuid.id}" })), step("uuid"), now)).toBe("uuid");
	});

	it("reads the access rules of the app, and which check nobody", () => {
		const blok = { name: "loja", access: { equipe: { node: "teams/access@1" }, livre: { open: "Lê só o que é público." } } };
		expect(rulesOf(JSON.stringify(blok))).toEqual([{ name: "equipe", open: undefined }, { name: "livre", open: "Lê só o que é público." }]);
		expect(rulesOf("{}")).toEqual([]);
	});
});

describe("a query written inside its block", () => {
	const column = (name: string, more: object = {}) => ({ name, type: "text", kind: "text" as const, nullable: true, key: false, pointsTo: null, hidden: false, ...more });

	it("reads its parameters as blokctl does", () => {
		const text = "SELECT id, total::text, ':skip' AS s, \"a:b\" -- :nope\nFROM sales /* :no */ WHERE m = :merchant AND (:status IS NULL OR s = :status) AND n = :merchant";
		expect(paramsOf(text)).toEqual(["merchant", "status"]);
		expect(paramsOf("select 'it''s :x'")).toEqual([]);
	});

	it("draws every letter that was written, line by line", () => {
		const text = "select id, /* a\nb */ 'x\ny'\n\nfrom t where id = :id\n";
		const lines = linesOfWords(text);
		expect(lines.map((line) => line.map((word) => word.text).join("")).join("\n")).toBe(text);
		expect(lines[0]?.[0]).toEqual({ text: "select", as: "key" });
		expect(lines[4]?.at(-1)).toEqual({ text: ":id", as: "param" });
	});

	it("keeps the value of a parameter that only changed its name", () => {
		expect(paramsFor({ id: "${a}", x: 1 }, ["id", "x"], ["client", "x"])).toEqual({ client: "${a}", x: 1 });
		expect(paramsFor({ id: "${a}" }, ["id"], [])).toEqual({});
		expect(paramsFor({ id: "${a}" }, ["id"], ["id", "more"])).toEqual({ id: "${a}" });
	});

	it("starts from a table and never names a hidden column", () => {
		const columns = [column("id", { key: true, nullable: false }), column("nome", { nullable: false }), column("order"), column("senha", { hidden: true })];
		expect(starter("clientes", columns, false)).toBe('select id, nome, "order"\nfrom clientes\nwhere id = :id\n');
		expect(starter("clientes", columns, true)).toBe("insert into clientes (nome)\nvalues (:nome)\nreturning id\n");
	});

	it("puts the right name in the place of the wrong one, on its line alone", () => {
		expect(mended("select emial, emials\nfrom emial", 1, "emial", "email")).toBe("select email, emials\nfrom emial");
	});

	it("finds the blocks that run each query, and changes one", () => {
		const read = () => ({ name: "a", node: "db/query@1", inputs: { query: "x", params: { id: 1 }, expect: 1 } });
		const made = flow({ transaction: "t", steps: [read()] }, { conditions: [{ if: "", steps: [read()] }, { else: [step("b")] }] });
		expect(usesOf(made).map((use) => use.at)).toEqual(["/steps/0/steps/0", "/steps/1/conditions/0/steps/0"]);
		const other = withQuery(made, "/steps/0/steps/0", "y", {});
		expect(usesOf(other).map((use) => use.query)).toEqual(["y", "x"]);
		expect((other.steps[0] as { steps: unknown[] }).steps[0]).toEqual({ ...read(), inputs: { query: "y", expect: 1 } });
	});
});
