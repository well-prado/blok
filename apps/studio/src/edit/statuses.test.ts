import { describe, expect, it } from "vitest";
import type { Definition } from "@/api/types";
import { requestFor, partsOf } from "./request";
import { statusOf, withStatuses } from "./statuses";
import { fixOf } from "./words";

const route = (http: Record<string, unknown> = {}, ...steps: unknown[]): Definition => ({ name: "cidades/ver", trigger: { http: { method: "POST", path: "/cidades", ...http } }, steps });
const errors = (definition: Definition) => (definition.trigger.http as { errors?: unknown }).errors;
const outside = { errors: ["invalid_input", "unauthorized", "not_found", "rate_limited", "upstream_unavailable", "city_closed"], retryable: ["upstream_unavailable"], connections: { api: { provider: "open-meteo", optional: true } } };

describe("the errors of a block that comes in", () => {
	it("have a status, and a refused credential is never the caller's", () => {
		const made = withStatuses(route(), { node: "open-meteo/search-place@1" }, outside);
		expect(errors(made)).toEqual({ invalid_input: 400, unauthorized: 502, not_found: 404, rate_limited: 503, upstream_unavailable: 503, city_closed: 422 });
	});

	it("keep the status somebody chose", () => {
		expect(errors(withStatuses(route({ errors: { not_found: 410 } }), {}, outside))).toMatchObject({ not_found: 410, invalid_input: 400 });
	});

	it("wait for the input that raises them", () => {
		const contract = { errors: ["unknown_timezone"], errorInputs: { unknown_timezone: ["timezone"] } };
		expect(errors(withStatuses(route(), { inputs: {} }, contract))).toBeUndefined();
		expect(errors(withStatuses(route(), { inputs: { timezone: "UTC" } }, contract))).toEqual({ unknown_timezone: 422 });
	});

	it("touch nothing but a route", () => {
		const cron: Definition = { name: "a", trigger: { cron: { schedule: "* * * * *" } }, steps: [] };
		expect(withStatuses(cron, {}, outside)).toBe(cron);
		expect(errors(withStatuses(route(), { fail: "recusado" }))).toEqual({ recusado: 409 });
	});

	it("are the app's own on a node with no connection", () => {
		expect(statusOf("unauthorized", { errors: ["unauthorized"] })).toBe(401);
		expect(statusOf("rate_limited", { errors: ["rate_limited"] })).toBe(429);
	});

	it("are mended by what the contract says", () => {
		const problem = { code: "missing-status", severity: "error", step: "lugar", message: 'step "lugar" can fail with "unauthorized", and the trigger gives that no status' } as never;
		const flow = route({}, { name: "lugar", node: "open-meteo/search-place@1" });
		expect(errors(fixOf(problem, flow, () => outside)!.definition)).toEqual({ unauthorized: 502 });
	});
});

describe("the request a try starts with", () => {
	it("has the fields the blocks read", () => {
		const flow = route({}, { name: "a", inputs: { title: "${request.body.title}", city: "de ${request.body.address.city}", first: "${request.body.items.0.sku}", odd: "${request.body['page size']}", all: "${request.body}", ip: "${request.ip}" } });
		expect(requestFor(flow, "body")).toEqual({ title: "", address: { city: "" }, items: [{ sku: "" }], "page size": "" });
	});

	it("has the fields the start asks for, of their type", () => {
		const body = { type: "object", properties: { total: { type: "integer" }, plan: { enum: ["free", "pro"] }, tags: { type: "array" }, address: { type: "object", properties: { zip: { type: "string" } } }, ok: { type: ["boolean", "null"] }, note: { type: "string" } } };
		expect(requestFor(route({ body }, { name: "a", if: "${request.body.total} > 10" }), "body")).toEqual({ total: 0, plan: "free", tags: [], address: { zip: "" }, ok: false, note: "" });
	});

	it("asks a GET for its address, and never for a body", () => {
		const flow = route({ method: "GET", path: "/cidades/:id" }, { name: "a", inputs: { id: "${request.params.id}", q: "${request.query['page[size]']}" } });
		expect(partsOf(flow)).toEqual(["params", "query"]);
		expect(requestFor(flow, "params")).toEqual({ id: "" });
		expect(requestFor(flow, "query")).toEqual({ "page[size]": "" });
	});

	it("is empty when nothing is read", () => {
		expect(requestFor(route({ body: { $ref: "schemas/pedido.json" } }), "body")).toEqual({});
	});
});
