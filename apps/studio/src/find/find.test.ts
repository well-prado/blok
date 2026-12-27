import { describe, expect, it } from "vitest";
import type { WorkflowInfo } from "@/api/types";
import type { Found } from "./api";
import { askRow, rowsOf } from "./rows";

const pay = { id: "workflows/pedidos/pagar@1", name: "pedidos/pagar", triggers: [] } as unknown as WorkflowInfo;
const found: Found = {
	workflows: { hits: [{ id: pay.id }], total: 1 },
	blocks: { hits: [{ workflow: pay.id, at: "/steps/2/conditions/0/steps/1", name: "pix", node: "pix/cobrar@1" }], total: 1 },
	connections: { hits: [{ name: "asaas", provider: "asaas" }], total: 1 },
};

describe("the search box", () => {
	it("offers what can be done before anybody types, and nothing found", () => {
		const rows = rowsOf("  ", found, [pay], ["runs.failed"]);
		expect(rows.every((row) => row.group === "go")).toBe(true);
		expect(rows.map((row) => row.text)).toContain("Execuções que falharam");
	});
	it("leaves out what this server does not let the person do", () => {
		expect(rowsOf("conectar", undefined, [], []).map((row) => row.text)).not.toContain("Conectar um serviço");
		expect(rowsOf("conectar", undefined, [], ["connection.new"]).map((row) => row.text)).toContain("Conectar um serviço");
	});
	it("says the folder of a workflow, for the names that repeat", () => {
		expect(rowsOf("pagar", found, [pay], []).find((row) => row.text === "pagar")?.note).toBe("pedidos");
	});
	it("opens a block where it is in its workflow", () => {
		expect(rowsOf("pix", found, [pay], []).find((row) => row.text === "pix")?.link).toEqual({
			to: "/w/$",
			params: { _splat: pay.id },
			search: { block: "/steps/2/conditions/0/steps/1" },
		});
	});
	it("opens a node of the project or of BLOK", () => {
		const row = rowsOf("email", { nodes: { hits: [{ id: "email/send@1", title: "Send" }], total: 1 } }, [], [])[0];
		expect(row).toMatchObject({ note: "email/send@1", link: { to: "/blocks/node/$", params: { _splat: "email/send@1" } } });
	});
	it("offers to ask with the words as they were typed, and says of which workflow", () => {
		expect(askRow("  Avise no Slack ", pay.id)).toMatchObject({ text: "Pedir em palavras: “Avise no Slack”", note: "pagar" });
		expect(askRow("", undefined)).toMatchObject({ text: "Pedir em palavras", note: undefined });
	});
	it("finds a place typed without its accent", () => {
		expect(rowsOf("execucoes", undefined, [], []).map((row) => row.text)).toContain("Execuções");
	});
});
