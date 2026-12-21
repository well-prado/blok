import { describe, expect, it } from "vitest";
import { type RunSpan, buildSpanTree, countSpans } from "./spanTree";

const span = (id: string, path?: string, within?: string): RunSpan => ({ id, ms: 1, ok: true, path, within });

const shape = (nodes: ReturnType<typeof buildSpanTree>): unknown =>
	nodes.map((n) => (n.children.length ? { [n.label]: shape(n.children) } : n.label));

describe("buildSpanTree", () => {
	it("puts each call of the same sub-workflow under its own step", () => {
		const tree = buildSpanTree([
			span("workflows/checkout@1"),
			span("workflows/charge@1", "pay1"),
			span("ledger/reserve@1", "pay1:reserve", "pay1"),
			span("workflows/charge@1", "pay2"),
			span("ledger/reserve@1", "pay2:reserve", "pay2"),
		]);
		expect(shape(tree)).toEqual(["workflows/checkout@1", { pay1: ["reserve"] }, { pay2: ["reserve"] }]);
		expect(countSpans(tree)).toBe(5);
	});

	it("nests two levels and shows each item of an each", () => {
		const tree = buildSpanTree([
			span("workflows/order@1", "pay"),
			span("workflows/charge@1", "pay:charge", "pay"),
			span("psp/capture@1", "pay:charge:capture", "pay:charge"),
			span("mail/send@1", "fan[0]"),
			span("mail/send@1", "fan[1]"),
		]);
		expect(shape(tree)).toEqual([{ pay: [{ charge: ["capture"] }] }, "fan[0]", "fan[1]"]);
	});

	it("keeps old spans and orphans at the top", () => {
		const tree = buildSpanTree([span("a@1"), span("b@1", undefined, "gone"), span("c@1", "c", "c")]);
		expect(shape(tree)).toEqual(["a@1", "b@1", "c"]);
	});
});
