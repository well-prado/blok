import { describe, expect, it } from "vitest";
import { actOf, canOf } from "./acts";

describe("the record", () => {
	it("says what was done and to what", () => {
		expect(actOf({ action: "POST /__blok/api/runs/:id/cancel", target: "/__blok/api/runs/run_1/cancel" })).toEqual({ text: "Parou", about: "run_1", run: "run_1" });
		expect(actOf({ action: "PUT /__blok/api/v1/pauses/*workflow", target: "/__blok/api/v1/pauses/workflows/pedidos/pagar@1" })).toEqual({ text: "Pausou", about: "workflows/pedidos/pagar@1" });
		expect(actOf({ action: "POST /__blok/api/v1/streams/:stream/groups/:group/move", target: "/__blok/api/v1/streams/cliques/groups/a%20b/move" }).about).toBe("cliques · a b");
	});
	it("leaves out names nobody knows, and shows a route it has no words for", () => {
		expect(actOf({ action: "POST /__blok/api/v1/plans/:id/apply", target: "/__blok/api/v1/plans/p179/apply" }).about).toBe("");
		expect(actOf({ action: "POST /__blok/webhooks", target: "/__blok/webhooks" }).text).toBe("POST /webhooks");
	});
	it("says what a key may do", () => {
		expect(canOf(["see", "seeValues", "operate", "edit"])).toBe("Tudo");
		expect(canOf(["operate", "see"])).toBe("Ver, operar");
	});
});
