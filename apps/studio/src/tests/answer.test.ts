import { describe, expect, it } from "vitest";
import type { Definition, RunDetail } from "@/api/types";
import { answerOf, expectOf, sameOf } from "./answer";

const ran = (value: unknown, status = "completed") => ({ run: { status, output: { kept: true, value } } }) as unknown as RunDetail;
const flow = (more: Record<string, unknown> = {}) => ({ name: "a", trigger: { http: { status: 201 } }, steps: [], ...more }) as Definition;

describe("the answer a test holds a route to", () => {
	it("leaves out what is new each time", () => {
		const { status, said } = answerOf(ran({ estado: "esperando", valor: 24890, id: "7", criado: "2026-12-27T10:00:00Z", cliente: { clienteId: 4, nome: "Bia" }, segredo: "[REDACTED]" }), flow());
		expect(status).toBe(201);
		expect(said.filter((one) => one.same === undefined).map((one) => one.name)).toEqual(["id", "criado", "segredo"]);
		const held = said.filter((one) => one.same !== undefined);
		expect(expectOf(status, held)).toEqual({ status: 201, body: { estado: "esperando", valor: 24890, cliente: { nome: "Bia" } } });
		expect(expectOf(undefined, [])).toEqual({});
	});

	it("knows a list only when each of its items stays", () => {
		expect(sameOf([{ id: 1, nome: "a" }])).toEqual([{ nome: "a" }]);
		expect(sameOf(["709c3191-e29a-44e2-80ca-39773911a12a"])).toBeUndefined();
		expect(sameOf([])).toEqual([]);
	});

	it("is the one the route sends, not what the run returned", () => {
		expect(answerOf(ran({ $http: { status: 404, body: { error: "nada" } } }), flow())).toEqual({ status: 404, said: [{ name: "error", value: "nada", same: "nada" }] });
		expect(answerOf(ran({ $http: { status: 204 } }), flow())).toEqual({ status: 204, said: [] });
		expect(answerOf(ran({ a: 1 }), flow({ response: { redirect: "/" } }))).toEqual({ status: undefined, said: [] });
		expect(answerOf(ran({ a: 1 }), flow({ response: { page: "Home" } })).said).toEqual([]);
		expect(answerOf(ran(null, "failed"), flow())).toEqual({ said: [] });
		expect(expectOf(200, answerOf(ran([1, 2]), flow()).said)).toEqual({ status: 200, body: [1, 2] });
	});
});
