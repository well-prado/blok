import { describe, expect, it } from "vitest";
import { ApiError } from "@/api/client";
import { type Connection, askedOf, servicesOf } from "./api";
import { askOf, exampleOf, freeName, iconOf, labelOf, serviceName, stateOf, subOf, troubleOf } from "./words";

const connection = (over: Partial<Connection>): Connection => ({
	name: "slack",
	kind: "fields",
	source: "env",
	state: "ok",
	stateSinceAtMs: null,
	provider: "slack",
	asks: [],
	usedBy: [],
	refused: null,
	budget: null,
	canTest: false,
	...over,
});

describe("a connection's card", () => {
	it("says the trouble first, then whose account it is, then how much it is used", () => {
		expect(subOf(connection({ state: "refused", usedBy: ["a"] }))).toBe("chave recusada");
		expect(subOf(connection({ account: "ana@example.com", usedBy: ["a"] }))).toBe("ana@example.com");
		expect(subOf(connection({ usedBy: ["a", "b"] }))).toBe("2 workflows");
		expect(subOf(connection({}))).toBe("sem uso");
	});
	it("still shows a state it does not know", () => expect(stateOf("asleep").word).toBe("asleep"));
	it("takes its icon from the first word that says something", () => {
		expect(iconOf("cobranca", "asaas")).toBe("coin");
		expect(iconOf("google-sheets", "google")).toBe("sheet");
		expect(iconOf("nada", null)).toBe("plug");
	});
});

describe("what a service asks for", () => {
	const [key, base] = askedOf({
		apiKey: "The account's API key, $aact_... (secret). Sent in the access_token header.",
		apiBase: "Optional. Default https://api.asaas.com/v3 (production); https://api-sandbox.asaas.com/v3 for a sandbox key.",
	});
	it("reads the connector's words", () => {
		expect(key).toMatchObject({ optional: false, secret: true });
		expect(base).toMatchObject({ optional: true, secret: false });
	});
	it("finds an example in them", () => {
		expect(key && exampleOf(key)).toBe("$aact_...");
		expect(base && exampleOf(base)).toBe("https://api.asaas.com/v3");
		expect(exampleOf({ name: "x", about: "Default https://api.stripe.com.", optional: true, secret: false, given: false })).toBe("https://api.stripe.com");
		expect(exampleOf({ name: "x", about: null, optional: true, secret: true, given: true })).toBeUndefined();
	});
	it("names a field it does not know as it is", () => expect([labelOf("apiKey"), labelOf("realmId")]).toEqual(["Chave", "realmId"]));
});

describe("choosing a service", () => {
	const node = (id: string, kind: string, name: string | undefined, provider?: string) => ({ id, source: { kind, name }, connections: provider ? [{ provider }] : [] });
	it("lists each one once, and none for a node that signs in to nothing", () => {
		const found = servicesOf([node("a/one@1", "catalog", "google-sheets", "google"), node("a/two@1", "catalog", "google-sheets", "google"), node("b/x@1", "catalog", "b"), node("mine@1", "project", undefined, "erp")]);
		expect(found.map((one) => [one.name, one.provider, one.node])).toEqual([
			["google-sheets", "google", "a/one@1"],
			["erp", "erp", "mine@1"],
		]);
	});
	it("proposes a name nobody uses", () => {
		expect(freeName("slack", [])).toBe("slack");
		expect(freeName("slack", ["Slack", "slack-2"])).toBe("slack-3");
	});
	it("writes names as people do", () => expect([serviceName("google-sheets"), serviceName("openai")]).toEqual(["Google Sheets", "OpenAI"]));
});

describe("a refusal", () => {
	it("may ask for more", () => {
		expect(askOf(new ApiError(422, "needs_inputs", "", { ask: ["spreadsheetId"] }))).toEqual({ ask: ["spreadsheetId"] });
		expect(askOf(new ApiError(409, "needs_confirmation", "", { cost: "One cent." }))).toEqual({ cost: "One cent." });
		expect(askOf(new ApiError(409, "no_test", ""))).toBeNull();
	});
	it("is said in our words when they exist", () => {
		expect(troubleOf({ code: "unauthorized", message: "bad key" })).toBe("O serviço recusou a chave");
		expect(troubleOf({ code: "odd", message: "Something odd." })).toBe("Something odd.");
	});
});
