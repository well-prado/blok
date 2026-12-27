import { describe, expect, it } from "vitest";
import type { Definition } from "@/api/types";
import { addField, bringFields, fieldsIn, needField, optionsField, removeField, renameField, typeField, whereOf } from "./fields";

const start = (http: Record<string, unknown>): Definition =>
	({
		name: "pedidos/pagar",
		tags: { cliente: "${request.body.cliente}" },
		trigger: { http: { method: "POST", path: "/pedidos", ...http } },
		steps: [{ name: "um", node: "a@1", inputs: { id: "${ request.body.cliente.id }", other: "${request.body.clientes}", mail: "${request.query.cliente}" } }],
	}) as unknown as Definition;
const at = { kind: "http", where: "body" as const, path: [] as string[] };
const bodyOf = (definition: Definition) => (definition.trigger.http as { body?: unknown }).body;

describe("the fields of a request", () => {
	it("are written one by one, and leave no empty schema behind", () => {
		let now = addField(start({}), at);
		expect(bodyOf(now)).toEqual({ type: "object", properties: { campo: { type: "string" } } });
		now = needField(typeField(renameField(now, at, "campo", "total"), at, "total", "number"), at, "total", true);
		expect(bodyOf(now)).toEqual({ type: "object", properties: { total: { type: "number" } }, required: ["total"] });
		expect(bodyOf(removeField(now, at, "total"))).toBeUndefined();
	});

	it("tell the blocks that read them their new name", () => {
		const old = start({ body: { type: "object", required: ["cliente"], properties: { cliente: { type: "object", properties: {} }, total: {} } } });
		const now = renameField(old, at, "cliente", "quem");
		expect(bodyOf(now)).toEqual({ type: "object", required: ["quem"], properties: { quem: { type: "object", properties: {} }, total: {} } });
		expect((now as unknown as { tags: unknown }).tags).toEqual({ cliente: "${request.body.quem}" });
		expect((now.steps[0] as { inputs: unknown }).inputs).toEqual({ id: "${ request.body.quem.id }", other: "${request.body.clientes}", mail: "${request.query.cliente}" });
		expect(renameField(old, at, "cliente", "total")).toEqual(old);
	});

	it("keep what the schema says beside them", () => {
		const old = start({ body: { type: "object", additionalProperties: false, properties: { estado: { type: "string", title: "Estado", minLength: 2 } } } });
		const now = optionsField(typeField(old, at, "estado", "option"), at, "estado", "novo, pago,");
		expect(bodyOf(now)).toEqual({ type: "object", additionalProperties: false, properties: { estado: { type: "string", enum: ["novo", "pago"], title: "Estado" } } });
		expect(bodyOf(removeField(now, at, "estado"))).toEqual({ type: "object", additionalProperties: false, properties: {} });
	});

	it("come from the last call, beside the ones that are there", () => {
		const old = start({ body: { type: "object", properties: { total: { type: "number" } } } });
		const now = bringFields(old, at, { total: 3, email: "bia@exemplo.com", dia: "2026-12-27", nota: null, itens: [{ sku: "a", preco: 1.5 }] });
		const fields = fieldsIn(bodyOf(now));
		expect(fields?.map(({ name, type, needed }) => [name, type, needed])).toEqual([
			["total", "number", false],
			["email", "email", true],
			["dia", "date", true],
			["nota", "", false],
			["itens", "list", true],
		]);
	});

	it("are in the address of a GET, and elsewhere in the body", () => {
		expect(whereOf("http", { method: "GET" })).toBe("query");
		expect(whereOf("http", { method: "DELETE", body: {} })).toBe("body");
		expect(whereOf("mcp", {})).toBe("body");
		expect(fieldsIn({ $ref: "schemas/pedido.json" })).toBeNull();
	});
});
