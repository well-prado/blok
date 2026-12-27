import { describe, expect, it } from "vitest";
import type { NodeRow } from "@/api/types";
import { readBlocksSearch } from "./BlocksPage";
import { drawnOf, findRecipes, titleOf } from "./TemplatesPage";
import { connectorName, connectors, find, ports, typeWord } from "./words";

const node = (id: string, more: Partial<NodeRow> = {}) => ({ id, title: id.split("/")[1]?.split("@")[0] ?? id, family: id.split("/")[0], description: "", uses: 0, source: { kind: "catalog", name: id.split("/")[0] }, ...more }) as NodeRow;

describe("a field's type", () => {
	it("is a word a person knows", () => {
		expect(
			[
				typeWord({ type: "integer" }),
				typeWord({ type: ["string", "null"] }),
				typeWord({ type: "string", format: "date-time" }),
				typeWord({ type: "array", items: { type: "string" } }),
				typeWord({ enum: ["a", "b"] }),
				typeWord({ anyOf: [{ type: "null" }, { type: "boolean" }] }),
				typeWord({}),
			],
		).toEqual(["número", "texto", "data e hora", "lista de textos", "2 opções", "sim ou não", "qualquer valor"]);
	});
	it("puts first the fields that must be there", () => {
		expect(ports({ type: "object", required: ["b"], properties: { a: { type: "string" }, b: { type: "number" } } }).map((port) => port.name)).toEqual(["b", "a"]);
	});
});

describe("the search", () => {
	const nodes = [node("resend/send-email@1", { description: "Send a message" }), node("slack/send-message@1"), node("asaas/create-charge@1", { description: "Cobrança com Pix" })];
	it("needs every word, and puts names before descriptions", () => {
		expect(find(nodes, "message").map((one) => one.id)).toEqual(["slack/send-message@1", "resend/send-email@1"]);
		expect(find(nodes, "slack email")).toEqual([]);
	});
	it("does not mind accents or case", () => {
		expect(find(nodes, "COBRANCA").map((one) => one.id)).toEqual(["asaas/create-charge@1"]);
	});
	it("shows all with no words", () => expect(find(nodes, " ")).toHaveLength(3));
});

describe("the catalog", () => {
	it("goes by service, BLOK's own first", () => {
		const own = node("auth/login@1", { source: { kind: "block", name: "@blok/auth" } } as Partial<NodeRow>);
		expect(connectors([node("slack/a@1"), node("asaas/a@1"), node("slack/b@1"), own]).map((one) => [one.title, one.nodes.length])).toEqual([
			["Auth", 1],
			["Asaas", 1],
			["Slack", 2],
		]);
		expect([connectorName("google-sheets"), connectorName("openai")]).toEqual(["Google Sheets", "OpenAI"]);
	});
	it("is the only tab with a connector in the address", () => {
		expect(readBlocksSearch({ from: "builtin", of: "slack" })).toEqual({ from: "builtin" });
		expect(readBlocksSearch({ from: "catalog", of: "slack", q: "a" })).toEqual({ from: "catalog", of: "slack", q: "a" });
	});
});

describe("a ready workflow", () => {
	const recipe = (more: object) => ({ name: "pix-checkout", title: null, description: "", version: "1.0.0", has: null, blocks: [], connectors: [], ...more });
	it("goes by its title in Portuguese, then by the catalog's, then by its name", () => {
		expect([titleOf(recipe({ title: "Charge with Pix", titles: { "pt-BR": "Cobrar com Pix" } })), titleOf(recipe({ title: "Charge with Pix", titles: {} })), titleOf(recipe({}))]).toEqual(["Cobrar com Pix", "Charge with Pix", connectorName("pix-checkout")]);
		expect(findRecipes([recipe({ titles: { "pt-BR": "Cobrança que repete" } })], "cobranca")).toHaveLength(1);
	});
	it("draws its two longest workflows, and none where the app does not say", () => {
		const workflow = (name: string, kind: string, shape: string) => ({ id: name, name, description: null, version: null, triggers: [{ kind, of: "" }], shape });
		const drawn = drawnOf(recipe({ workflows: [workflow("a", "http", "b"), workflow("b", "cron", "bdbw"), workflow("c", "queue", "bb")] }));
		expect(drawn).toEqual([{ name: "b", shape: "cbdbw" }, { name: "c", shape: "qbb" }]);
		expect(drawnOf(recipe({}))).toEqual([]);
	});
});
