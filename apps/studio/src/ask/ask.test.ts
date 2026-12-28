import { describe, expect, test } from "vitest";
import type { Definition } from "@/api/types";
import { entriesOf, infoOf } from "@/canvas/entries";
import { buildGraph } from "@/canvas/graph";
import { compare, settle, signsOf } from "./compare";
import { settled } from "./api";
import { wordsAt } from "./door";
import { why, wrongAccount } from "./words";

const old = {
	name: "orders/tell",
	trigger: { http: { method: "POST", path: "/orders/tell", auth: { mode: "public" } } },
	steps: [{ name: "seen", node: "data/map@1", inputs: { who: "ana", note: "Olá" } }],
	result: { who: "${seen.who}" },
} as Definition;

/** As the app answers: every object with its fields from a to z. */
const sorted = (value: unknown): unknown =>
	Array.isArray(value)
		? value.map(sorted)
		: value && typeof value === "object"
			? Object.fromEntries(
					Object.entries(value)
						.sort(([a], [b]) => (a < b ? -1 : 1))
						.map(([key, one]) => [key, sorted(one)]),
				)
			: value;
const came = (definition: unknown) => settle(old, sorted(definition) as Definition);
const graph = (definition: Definition) => buildGraph({ workflow: infoOf(definition.name, definition), definition, entries: entriesOf(definition) });

describe("what a proposal changes", () => {
	test("nothing, when only the order of the fields came another way", () => {
		expect(JSON.stringify(came(old))).toBe(JSON.stringify(old));
		expect(compare(old, came(old)).all).toEqual([]);
	});

	test("a new block is a ghost and is counted, with its fields as a person writes them", () => {
		const now = came({ ...old, steps: [{ name: "number", node: "id/uuid@1", if: "${request.body.ok}", inputs: {} }, ...old.steps] });
		expect(Object.keys(now.steps[0] as object)).toEqual(["name", "node", "if", "inputs"]);
		const compared = compare(old, now);
		expect(compared.adds).toBe(1);
		const drawn = graph(now);
		const at = [...drawn.blocks.values()].find((block) => block.name === "number")?.id ?? "";
		expect(signsOf(drawn, compared, []).get(at)?.color).toBe("ghost");
		expect(signsOf(drawn, compared, [{ severity: "error", code: "missing-field", message: "x", at, field: "inputs.to" } as never]).get(at)?.color).toBe("red");
	});

	test("a changed and a removed block are told, and then there is no count", () => {
		const changed = came({ ...old, steps: [{ ...(old.steps[0] as object), inputs: { who: "bia", note: "Olá" } }] });
		const compared = compare(old, changed);
		expect(compared).toMatchObject({ adds: null, gone: [] });
		expect([...signsOf(graph(changed), compared, []).values()].some((sign) => sign.color === "data")).toBe(true);
		const swapped = compare(old, came({ ...old, steps: [{ name: "number", node: "id/uuid@1" }] }));
		expect(swapped).toMatchObject({ adds: null, gone: ["seen"] });
	});

	test("the status of a new block's error counts as part of it", () => {
		const http = { ...(old.trigger.http as object), errors: { random_unavailable: 503 } };
		const more = { ...old, trigger: { http }, steps: [...old.steps, { name: "number", node: "id/uuid@1" }] };
		const compared = compare(old, came(more));
		expect(compared.adds).toBe(1);
		expect(signsOf(graph(more as Definition), compared, []).get("start:0")?.text).toBe("muda");
	});

	test("on an empty workflow what starts it comes with the blocks", () => {
		const empty = { name: old.name, trigger: {}, steps: [] } as unknown as Definition;
		expect(compare(empty, settle(empty, sorted(old) as Definition)).adds).toBe(1);
	});
});

test("an error says what to do, and the model's own words stay", () => {
	expect(why({ code: "ai_key_refused", message: "bad key" })).toBe("A IA não aceitou a chave");
	expect(why({ code: "nothing_proposed", message: "Isto não é um workflow." })).toBe("Isto não é um workflow.");
	expect(wrongAccount("The key has a space or a sign no key has.")).toBe("A chave não pode ter espaço");
	expect(wrongAccount("The address starts with https:// and is on the internet: this Studio is on a server.")).toBe("O endereço precisa ser da internet, com https://");
});

test("an answer that started before it failed is an error", () => {
	const failed = { error: "ai_unavailable", message: "It is away." };
	expect(() => settled(failed)).toThrow(expect.objectContaining({ code: "ai_unavailable", message: "It is away." }));
	expect(settled({ needs: 1 })).toEqual({ needs: 1 });
});

describe("asking where a block was being chosen", () => {
	const two = { ...old, steps: [...old.steps, { conditions: [{ if: "", steps: [{ name: "inside", node: "data/map@1" }] }] }] } as Definition;
	const say = (picking: Parameters<typeof wordsAt>[1]) => wordsAt(two, picking, "avise");
	test("the words say the place, which the AI does not see", () => {
		expect(say({ place: { list: "/steps", index: 1 } })).toBe("Depois de seen: avise");
		expect(say({ place: { list: "/steps", index: 0 } })).toBe("Antes de seen: avise");
		expect(say({ place: { list: "/steps/0/+beside", index: 1 } })).toBe("Junto com seen: avise");
		expect(say({ place: { list: "/steps/1/conditions/0/steps", index: 1 } })).toBe("Depois de inside: avise");
		expect(say({ swap: "/steps/0" })).toBe("No lugar de seen: avise");
		expect(say({ undoOf: "/steps/0" })).toBe("Para desfazer seen: avise");
	});
	test("a place nothing names is left out", () => {
		expect(say({ place: { list: "/steps", index: 2 } })).toBe("avise");
		expect(say({ swap: "/steps/1" })).toBe("avise");
	});
});
